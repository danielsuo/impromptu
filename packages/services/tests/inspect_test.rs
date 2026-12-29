//! Behavioral tests for `impromptu_services::inspect` runtime introspection, layered config
//! provenance + secret redaction, hook priority matching, and side-effect-free RPC/tool dry-runs.

#[path = "support/spec.rs"]
mod test_spec;

use impromptu_core::plugin::PluginSpec;

fn load_spec_from_path(
    path: &std::path::Path,
    cfg_path: Option<&std::path::Path>,
) -> Result<PluginSpec, String> {
    test_spec::load_spec_with_grant(path, cfg_path, false)
}
use impromptu_services::plugin_host::{PluginRunState, PluginRuntimeStatus};
use impromptu_core::rpc::MethodSpec;
use impromptu_core::tool::DoorClass;
use impromptu_services::{
    build_config_provenance, build_runtime_inspection, check_tool_policy, dry_run_rpc,
    dry_run_tool, load_manifest_models, match_hooks_for_event, try_load_manifest_models,
    ConfigLayerInput, PluginInspectInput, ToolPolicy,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct SampleReq {
    query: String,
    #[serde(default)]
    limit: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
struct SampleResp {
    items: Vec<String>,
}

fn write_spec(base: &Path, cfg_path: &Path, name: &str, toml_src: &str) -> PluginSpec {
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).expect("mkdir plugin");
    let path = dir.join("plugin.toml");
    std::fs::write(&path, toml_src).expect("write plugin.toml");
    load_spec_from_path(&path, Some(cfg_path)).expect("load PluginSpec")
}

#[test]
fn config_provenance_tracks_layered_overrides_restart_keys_and_redacts_secrets() {
    let layers = vec![
        ConfigLayerInput {
            id: "defaults".into(),
            kind: "default".into(),
            label: "builtin defaults".into(),
            path: None,
            loaded: true,
            values: json!({
                "model": "default-model",
                "max_tokens": 4096,
                "store": { "path": "/default/store.db", "role": "worker" },
                "auth": { "api_key": "default-secret-value" },
            }),
        },
        ConfigLayerInput {
            id: "config".into(),
            kind: "config".into(),
            label: "config.toml".into(),
            path: Some("fixture/impromptu/config.toml".into()),
            loaded: true,
            values: json!({
                "model": "config-model",
                "store": { "path": "/custom/store.db" },
                "auth": { "api_key": "sk-live-super-secret-123", "bearer_token": "tok-xyz" },
            }),
        },
        ConfigLayerInput {
            id: "role:worker".into(),
            kind: "role".into(),
            label: "[roles.worker]".into(),
            path: Some("fixture/impromptu/config.toml".into()),
            loaded: true,
            values: json!({ "model": "role-model" }),
        },
        ConfigLayerInput {
            id: "env".into(),
            kind: "env".into(),
            label: "IMP_*".into(),
            path: None,
            loaded: false,
            values: json!({ "model": "unloaded-env-must-be-ignored" }),
        },
        ConfigLayerInput {
            id: "cli".into(),
            kind: "cli".into(),
            label: "CLI flags".into(),
            path: None,
            loaded: true,
            values: json!({ "model": "cli-model" }),
        },
    ];

    let prov = build_config_provenance(
        Some("fixture/impromptu/config.toml".into()),
        true,
        layers,
        &["store.path"],
    );

    assert!(prov.exists);
    assert_eq!(prov.effective["model"], json!("cli-model"));
    assert_eq!(prov.effective["max_tokens"], json!(4096));
    assert_eq!(prov.effective["store"]["path"], json!("/custom/store.db"));

    let by_key: BTreeMap<&str, _> = prov.entries.iter().map(|e| (e.key.as_str(), e)).collect();

    let model = by_key["model"];
    assert_eq!(model.source_id, "cli");
    assert_eq!(model.source_kind, "cli");
    assert!(model.is_override);
    assert!(!model.restart_required);
    let chain: Vec<(&str, &Value)> =
        model.overridden.iter().map(|o| (o.layer_id.as_str(), &o.value)).collect();
    assert_eq!(
        chain,
        vec![
            ("defaults", &json!("default-model")),
            ("config", &json!("config-model")),
            ("role:worker", &json!("role-model")),
        ]
    );

    let max_tok = by_key["max_tokens"];
    assert_eq!(max_tok.source_id, "defaults");
    assert!(!max_tok.is_override);
    assert!(!max_tok.redacted, "max_tokens is numeric config, not a secret");

    let store_path = by_key["store.path"];
    assert_eq!(store_path.source_id, "config");
    assert!(store_path.restart_required);
    assert_eq!(
        store_path.source_path.as_deref(),
        Some("fixture/impromptu/config.toml")
    );

    assert!(by_key["auth.api_key"].redacted);
    let dumped = serde_json::to_string(&prov).expect("serialize provenance");
    assert!(!dumped.contains("sk-live-super-secret-123"));
    assert!(!dumped.contains("default-secret-value"));
    assert!(!dumped.contains("tok-xyz"));
}

#[test]
fn runtime_inspection_orders_hooks_tracks_tables_doors_policies_and_dry_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.alpha]
enabled = true
grant_manifest = true

[plugins.beta]
enabled = true
grant_manifest = true
read_tables = ["alpha_items"]
"#,
    )
    .expect("write config.toml");

    let alpha = write_spec(
        tmp.path(),
        &cfg_path,
        "alpha",
        r#"
name = "alpha"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-alpha"]
emits = ["alpha.*"]

[capabilities]
allow = ["tools", "events.blocking", "events.observe", "events.emit", "tables"]
emit_allow = ["alpha.*"]
read_tables = ["alpha_items"]
write_tables = ["alpha_items"]

[[callbacks]]
pattern = "turn.*"
mode = "blocking"
priority = 20
state = "own"

[[callbacks]]
pattern = "*"
mode = "async"
priority = 90
state = "none"
delivery = "reliable"

[[tools]]
name = "alpha_read"
description = "Read alpha item"
door = "two_way"

[tools.parameters]
type = "object"
required = ["id"]
additionalProperties = false

[tools.parameters.properties.id]
type = "string"
minLength = 1

[tools.parameters.properties.count]
type = "integer"
minimum = 1
maximum = 50

[[tools]]
name = "alpha_nuke"
description = "Irreversible alpha delete"
door = "one_way"

[tools.parameters]
type = "object"
required = ["id"]

[tools.parameters.properties.id]
type = "string"

[[tables]]
name = "alpha_items"
primary_key = "id"

[[tables.columns]]
name = "id"
type = "text"

[[tables.columns]]
name = "title"
type = "text"
indexed = true
"#,
    );

    let beta = write_spec(
        tmp.path(),
        &cfg_path,
        "beta",
        r#"
name = "beta"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-beta"]

[capabilities]
allow = ["events.blocking", "tables"]

[[tables]]
name = "alpha_items"
access = "read"

[[callbacks]]
pattern = "turn.start"
mode = "blocking"
priority = 5
state = "none"

[[tools]]
name = "beta_ungranted"
description = "Tool declared without tools capability"
door = "two_way"

[tools.parameters]
type = "object"
"#,
    );

    let mut policy = ToolPolicy::default()
        .with_max_door(DoorClass::TwoWay)
        .with_one_way_confirmation(true);
    policy.deny.push("denied_tool".into());
    assert!(!check_tool_policy(&policy, "denied_tool", DoorClass::TwoWay).0);
    assert!(!check_tool_policy(&policy, "alpha_nuke", DoorClass::OneWay).0);
    assert!(check_tool_policy(&policy, "alpha_read", DoorClass::TwoWay).0);

    let custom_spec = MethodSpec::rpc::<SampleReq, SampleResp>("alpha/search");
    let cfg = build_config_provenance(None, false, Vec::new(), &[]);
    let snap = build_runtime_inspection(
        &[
            PluginInspectInput {
                spec: alpha,
                enabled: true,
                source: "builtin".into(),
                models: Vec::new(),
                runtime: Some(PluginRuntimeStatus {
                    name: "alpha".into(),
                    state: PluginRunState::Running,
                    pid: Some(4242),
                    pgid: None,
                    started_at_ms: Some(1_000),
                    last_heartbeat_ms: Some(2_000),
                    restarts: 0,
                    last_error: None,
                    spec_hash: 0,
                    lock_held: true,
                }),
                live_tools: None,
                live_methods: None,
                parse_error: None,
            },
            PluginInspectInput {
                spec: beta,
                enabled: true,
                source: "builtin".into(),
                models: Vec::new(),
                runtime: None,
                live_tools: None,
                live_methods: None,
                parse_error: None,
            },
        ],
        Vec::new(),
        &[(custom_spec, "plugin", "alpha")],
        cfg,
        true,
        true,
    );

    assert_eq!(snap.summary.plugins_total, 2);
    assert_eq!(snap.summary.plugins_running, 1);

    // Hooks fire strictly in priority order: beta(5) -> alpha(20) -> alpha(90).
    let matched = match_hooks_for_event(&snap.hooks, "turn.start");
    let order: Vec<(&str, &str, i32)> =
        matched.iter().map(|h| (h.plugin.as_str(), h.pattern.as_str(), h.priority)).collect();
    assert_eq!(order, vec![("beta", "turn.start", 5), ("alpha", "turn.*", 20), ("alpha", "*", 90)]);

    // Store table ownership + cross-plugin reader tracking.
    let tbl = snap.tables.iter().find(|t| t.name == "alpha_items").expect("alpha_items table");
    assert_eq!(tbl.owner.as_deref(), Some("alpha"));
    assert_eq!(tbl.primary_key.as_deref(), Some("id"));
    assert!(tbl.readers.iter().any(|r| r == "beta"));

    // Side-effect-free tool dry-runs: valid two-way, invalid schema, one-way door,
    // ungranted capability, and unknown tool.
    let ok_tool = dry_run_tool(&snap.tools, "alpha_read", json!({"id": "abc", "count": 5}));
    assert!(ok_tool.dry_run && !ok_tool.persisted && ok_tool.valid && ok_tool.permitted);
    assert_eq!(ok_tool.door, Some(DoorClass::TwoWay));

    let bad_tool = dry_run_tool(
        &snap.tools,
        "alpha_read",
        json!({"id": "", "count": 99, "extra": 1}),
    );
    assert!(!bad_tool.valid);
    assert!(!bad_tool.errors.is_empty(), "errors: {:?}", bad_tool.errors);

    let one_way = dry_run_tool(&snap.tools, "alpha_nuke", json!({"id": "abc"}));
    assert_eq!(one_way.door, Some(DoorClass::OneWay));
    assert!(one_way.dry_run && !one_way.persisted);
    assert!(
        !check_tool_policy(&policy, &one_way.tool, one_way.door.unwrap()).0,
        "unapproved one_way tool must be blocked by confirm_one_way policy"
    );

    let ungranted = dry_run_tool(&snap.tools, "beta_ungranted", json!({}));
    assert!(!ungranted.permitted && !ungranted.valid);

    let missing = dry_run_tool(&snap.tools, "no_such_tool", json!({}));
    assert!(!missing.valid && !missing.errors.is_empty());

    // Side-effect-free JSON-RPC 2.0 MethodSpec dry-runs.
    let ok_rpc =
        dry_run_rpc(&snap.methods, "alpha/search", json!({"query": "hooks", "limit": 3}));
    assert!(ok_rpc.dry_run && !ok_rpc.persisted && ok_rpc.valid, "errors: {:?}", ok_rpc.errors);
    assert_eq!(ok_rpc.mode.as_deref(), Some("rpc"));

    let bad_rpc = dry_run_rpc(&snap.methods, "alpha/search", json!({"limit": "wrong"}));
    assert!(!bad_rpc.valid);
    assert!(!bad_rpc.errors.is_empty(), "errors: {:?}", bad_rpc.errors);

    let unknown_rpc = dry_run_rpc(&snap.methods, "alpha/does_not_exist", json!({}));
    assert!(!unknown_rpc.valid && unknown_rpc.mode.is_none());
}

#[test]
fn load_manifest_models_preserves_missing_default_and_errors_on_malformed_toml() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("missing");
    std::fs::create_dir_all(&missing).unwrap();
    assert!(try_load_manifest_models(&missing).unwrap().is_empty());
    assert!(load_manifest_models(&missing).is_empty());

    let valid = tmp.path().join("valid");
    std::fs::create_dir_all(&valid).unwrap();
    std::fs::write(
        valid.join("plugin.toml"),
        "name = \"demo\"\n[[models]]\nname = \"demo-model\"\n",
    )
    .unwrap();
    let models = try_load_manifest_models(&valid).unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].name, "demo-model");
    assert_eq!(load_manifest_models(&valid).len(), 1);

    let bad_toml = tmp.path().join("bad_toml");
    std::fs::create_dir_all(&bad_toml).unwrap();
    std::fs::write(bad_toml.join("plugin.toml"), "name = \"broken\"\n[models\n").unwrap();
    let err = try_load_manifest_models(&bad_toml).unwrap_err();
    assert!(err.contains("failed to parse"), "unexpected error: {err}");
    assert!(load_manifest_models(&bad_toml).is_empty());

    let bad_utf8 = tmp.path().join("bad_utf8");
    std::fs::create_dir_all(&bad_utf8).unwrap();
    std::fs::write(bad_utf8.join("plugin.toml"), [0xff, 0xfe]).unwrap();
    let read_err = try_load_manifest_models(&bad_utf8).unwrap_err();
    assert!(read_err.contains("failed to read"), "unexpected error: {read_err}");
}

#[test]
fn runtime_inspection_inherits_ui_renderer_across_builtin_and_oop_tools() {
    use impromptu_core::{Func, Output};
    use impromptu_core::plugin::ToolDecl;
    use impromptu_core::tool::FuncToolExt;
    use impromptu_services::tool_inspect_from_func;

    let safe_fn = Func::tool(
        json!({"name": "safe_bash", "description": "safe", "parameters": {"type": "object"}}),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_ui_renderer("bash");
    assert_eq!(
        tool_inspect_from_func(&safe_fn, "inline", "inline")
            .unwrap()
            .ui_renderer
            .as_deref(),
        Some("bash")
    );
    let prod_fn = Func::tool(
        json!({"name": "prod_bash", "description": "prod", "parameters": {"type": "object"}}),
        |_| async { Ok(Output::text("ok")) },
    )
    .with_ui_renderer("safe_bash");
    let builtin_inspects = vec![
        tool_inspect_from_func(&safe_fn, "inline", "inline").unwrap(),
        tool_inspect_from_func(&prod_fn, "inline", "inline").unwrap(),
    ];
    let mut alias_spec = ToolDecl {
        name: "shell_dry_run".into(),
        description: "alias".into(),
        parameters: json!({"type": "object"}),
        ..Default::default()
    };
    alias_spec.ui_renderer = Some("safe_bash".into());
    let oop_spec = PluginSpec {
        name: "ext_tools".into(),
        tools: vec![
            alias_spec,
            ToolDecl {
                name: "mcp__github__read_file".into(),
                description: "mcp".into(),
                parameters: json!({"type": "object"}),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let runtime_insp = build_runtime_inspection(
        &[PluginInspectInput {
            spec: oop_spec,
            enabled: true,
            source: "test".into(),
            parse_error: None,
            runtime: None,
            live_tools: None,
            live_methods: None,
            models: vec![],
        }],
        builtin_inspects,
        &[],
        Default::default(),
        false,
        false,
    );
    assert_eq!(
        runtime_insp.tools.iter().find(|t| t.name == "prod_bash").unwrap().ui_renderer.as_deref(),
        Some("bash")
    );
    assert_eq!(
        runtime_insp
            .tools
            .iter()
            .find(|t| t.name == "shell_dry_run")
            .unwrap()
            .ui_renderer
            .as_deref(),
        Some("bash")
    );
    assert_eq!(
        runtime_insp
            .tools
            .iter()
            .find(|t| t.name == "mcp__github__read_file")
            .unwrap()
            .ui_renderer
            .as_deref(),
        Some("read_file")
    );
}



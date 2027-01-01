//! Schema-default parity test across core (`host`/`ui`/`imp`) and all 18 built-in `plugins/*/plugin.toml`
//! manifests + `[[groups]]` (`specs/workbench.md` §3.2, §4.1, §6.1 `W0`/`W1`).
//!
//! Proves mechanically that every declared setting's `defaultValue` in the rolled-up
//! `SettingsCatalog` matches the actual Rust `Default` / `serde` default of the owning config
//! struct, so sparse default omission in `patch_user_config_toml()` is always exact.

use impromptu_acp::AcpRuntimeConfig;
use impromptu_agents::AgentsCoordinatorConfig;
use impromptu_claude::ClaudeRuntimeConfig;
use impromptu_codemode::CodeModeConfig;
use impromptu_codex::CodexRuntimeConfig;
use impromptu_compaction::CompactionConfig;
use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str};
use impromptu_core::plugin::PluginSpec;
use impromptu_core::rpc::validate_json_schema;
use impromptu_feedback::FeedbackConfig;
use impromptu_flywheel::FlywheelConfig;
use impromptu_fs::{FsWatchConfig, SafeFs};
use impromptu_github::GithubPluginConfig;
use impromptu_slack::SlackConfig;
use impromptu_knowledge::KnowledgeConfig;
use impromptu_mcp::{McpConfig, McpReconnectConfig};
use impromptu_gemini::{GeminiConfig, GeminiGroupConfig};
use impromptu_grok::{GrokConfig, GrokGroupConfig};
use impromptu_models::QuotaGuard;
use impromptu_net::{NetPluginConfig, SafeNet};
use impromptu_services::elevations::ElevationsConfig;
use impromptu_services::policy::{AutoModeConfig, ToolPolicyConfig};
use impromptu_services::rbac::RbacConfig;
use impromptu_services::settings::{
    build_config_provenance, build_settings_snapshot, is_secret_setting_key, ProvenanceLayerKind,
    ReloadMode, SettingControlKind, SettingDoor, SettingsCatalog, SettingsLayerInput,
    SnapshotBuildParams,
};
use impromptu_services::settings_patch::{
    patch_user_config_toml, sha256_hex, PatchOptions, SettingsPatchOp, SettingsPatchRequest,
    EMPTY_CONFIG_SHA256,
};
use impromptu_shell::contract::ShellPluginConfig;
use impromptu_insights::Lightbulb;
use impromptu_shell::loop_breaker::LoopBreaker;
use impromptu_shell::policy::SafeShell;
use impromptu_skills::{SkillGuards, SkillsPluginConfig};
use impromptu_store::{StoreConfig, StoreWatchFilter};
use impromptu_swarm::spawn::SpawnFileConfig;
use impromptu_tape::{stdio_plugin::TapeHelloConfig, TapeRetentionConfig};
use impromptu_tasks::{TaskFreshnessConfig, TasksConfig};
use impromptu_telemetry::contract::TelemetryPluginConfig;
use impromptu_turn::{TurnConfig, TurnRetry};
use impromptu_workbench::WorkbenchConfig;
use impromptu_workspace::WorkspaceConfig;
use serde::de::DeserializeOwned;
use serde::Serialize;

fn build_plugin_settings_catalog(specs: &[PluginSpec]) -> SettingsCatalog {
    let mut catalog = SettingsCatalog::new();
    for spec in specs {
        catalog.add_plugin_spec(spec);
    }
    catalog
}
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

const ALL_18_BUILTIN_PLUGIN_DIRS: &[&str] = &[
    "acp",
    "automations",
    "claude",
    "codemode",
    "codex",
    "compaction",
    "computer",
    "diff",
    "feedback",
    "flywheel",
    "fs",
    "gemini",
    "git",
    "github",
    "grok",
    "knowledge",
    "mcp",
    "models",
    "net",
    "permissions",
    "services",
    "shell",
    "skills",
    "slack",
    "speech2text",
    "swarm",
    "tape",
    "tasks",
    "telemetry",
    "turn",
    "views",
    "workbench",
    "workspace",
];

const ALL_BUILTIN_STATE_DIRS: &[&str] = &["http", "postgres", "store"];

fn find_plugins_runfile_dir(dir: &std::path::Path, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let candidate = dir.join("packages");
    if candidate.is_dir() && dir.join("state/store/plugin.toml").is_file() {
        return Some(candidate);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_plugins_runfile_dir(&path, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn workspace_plugins_dir() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let direct = manifest_dir.join("../packages");
    if direct.is_dir() && manifest_dir.join("../state/store/plugin.toml").is_file() {
        return direct;
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let base = PathBuf::from(srcdir);
        let root = std::env::var("TEST_WORKSPACE")
            .ok()
            .map(|ws| base.join(ws))
            .filter(|p| p.is_dir())
            .unwrap_or(base);
        if let Some(found) = find_plugins_runfile_dir(&root, 6) {
            return found;
        }
    }
    panic!("cannot locate workspace plugins/ dir from {}", manifest_dir.display());
}

fn load_all_builtin_specs() -> Vec<PluginSpec> {
    let root = workspace_plugins_dir();
    let mut dirs: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(&root).expect("read plugins/") {
        let entry = entry.expect("dir entry");
        let p = entry.path();
        if p.is_dir() && p.join("plugin.toml").is_file() {
            dirs.push(p);
        }
    }
    dirs.sort();
    let discovered_names: Vec<String> =
        dirs.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    let expected_names: Vec<String> =
        ALL_18_BUILTIN_PLUGIN_DIRS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        discovered_names, expected_names,
        "built-in plugins/ directory set changed; keep schema parity test exhaustive"
    );

    let tmp = tempfile::tempdir().expect("tempdir for hermetic absent config");
    let absent_cfg = tmp.path().join("absent.toml");
    let load_hermetic_specs = |paths: &[PathBuf], label: &str| -> Vec<PluginSpec> {
        let report = impromptu_services::discover_config_and_root_plugins_with_contracts(
            Some(&absent_cfg),
            paths,
        );
        assert!(report.issues.is_empty(), "{label}: {:?}", report.issues);
        report.plugins.into_iter().map(|(s, _, _)| s).collect()
    };
    let state_root = root.parent().unwrap().join("state");
    let mut state_dirs: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(&state_root).expect("read state/") {
        let entry = entry.expect("dir entry");
        let p = entry.path();
        if p.is_dir() && p.join("plugin.toml").is_file() {
            state_dirs.push(p);
        }
    }
    state_dirs.sort();
    let discovered_state: Vec<String> = state_dirs
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let expected_state: Vec<String> =
        ALL_BUILTIN_STATE_DIRS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(
        discovered_state, expected_state,
        "built-in state/ directory set changed; keep schema parity test exhaustive"
    );
    dirs.extend(state_dirs);
    let agent_dir = root.parent().unwrap().join("agent");
    assert!(
        agent_dir.join("plugin.toml").is_file(),
        "missing agent/plugin.toml at {}",
        agent_dir.display()
    );
    dirs.push(agent_dir);
    let mut specs = load_hermetic_specs(&dirs, "parse all builtin plugin.toml");
    assert_eq!(specs.len(), ALL_18_BUILTIN_PLUGIN_DIRS.len() + ALL_BUILTIN_STATE_DIRS.len() + 1);
    // Also include extracted v2 `packages/*` agent-slot manifests so group schemas (such as
    // `packages/insights/agent/insights/plugin.toml` -> `lightbulb` + `skill_prune_audit`) stay
    // continuously parity-checked against their Rust defaults.
    let insights_dir = root.parent().unwrap().join("packages/insights/agent/insights");
    assert!(
        insights_dir.join("plugin.toml").is_file(),
        "missing packages/insights/agent/insights/plugin.toml at {}",
        insights_dir.display()
    );
    specs.extend(load_hermetic_specs(&[insights_dir], "parse packages/insights plugin.toml"));
    specs
}

fn try_load_config_section<T: serde::de::DeserializeOwned + Default>(
    path: &std::path::Path,
    key: &str,
) -> Result<T, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let root = parse_config_str(Some("toml"), &raw)?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

fn check_default(errs: &mut Vec<String>, catalog: &SettingsCatalog, path: &str, expected: Value) {
    match catalog.field(path) {
        Some(field) => {
            if field.default_value != expected {
                errs.push(format!(
                    "drift '{path}': schema={} vs rust={expected}",
                    field.default_value
                ));
            }
        }
        None => errs.push(format!("missing '{path}' (rust={expected})")),
    }
}

/// Checks that every key produced by `serde_json::from_str::<T>("{}")` (and `rust_default` for
/// symmetry, excluding `skip` keys) exists under `section_prefix.<key>` in `catalog` and has the
/// exact same `defaultValue` (`specs/workbench.md` §3.2).
fn check_serde_and_struct_defaults<T: Serialize + DeserializeOwned>(
    errs: &mut Vec<String>,
    catalog: &SettingsCatalog,
    section_prefix: &str,
    rust_default: &T,
    skip: &[&str],
) {
    let serde_def: T = match serde_json::from_str("{}") {
        Ok(v) => v,
        Err(e) => {
            errs.push(format!(
                "{section_prefix}: serde_json::from_str::<{}>(\"{{}}\") failed: {e}",
                std::any::type_name::<T>()
            ));
            return;
        }
    };
    let serde_val = serde_json::to_value(&serde_def).expect("serialize serde default");
    let rust_val = serde_json::to_value(rust_default).expect("serialize Rust Default");
    let serde_obj = serde_val.as_object().expect("config struct must serialize to JSON object");
    let rust_obj = rust_val.as_object().expect("config struct must serialize to JSON object");
    for (k, sv) in serde_obj {
        if skip.contains(&k.as_str()) {
            continue;
        }
        if let Some(rv) = rust_obj.get(k) {
            if rv != sv {
                errs.push(format!(
                    "{section_prefix}.{k}: serde `{{}}` default ({sv}) != Default::default() ({rv})"
                ));
            }
        }
        check_default(errs, catalog, &format!("{section_prefix}.{k}"), sv.clone());
    }
}

fn check_struct_defaults<T: Serialize + DeserializeOwned>(
    errs: &mut Vec<String>,
    catalog: &SettingsCatalog,
    section_prefix: &str,
    rust_default: &T,
    skip: &[&str],
) {
    check_serde_and_struct_defaults(errs, catalog, section_prefix, rust_default, skip);
}

#[test]
fn all_19_builtin_plugins_and_groups_export_valid_self_describing_config_schema() {
    let specs = load_all_builtin_specs();

    // Every single built-in plugin manifest must export either top-level `[config_schema]` or
    // per-group `[groups.config_schema]` covering its configurable surface.
    for spec in &specs {
        let has_top = spec.config_schema.is_some();
        let has_group = spec.groups.iter().any(|g| g.config_schema.is_some());
        assert!(
            has_top || has_group,
            "builtin plugin '{}' exports neither [config_schema] nor [groups.config_schema]",
            spec.name
        );
    }

    let catalog = build_plugin_settings_catalog(&specs);
    let mut seen_sections = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    let mut total_fields = 0usize;

    for sec in catalog.sections() {
        assert!(
            seen_sections.insert(sec.id.clone()),
            "duplicate section id '{}' in SettingsCatalog",
            sec.id
        );
        assert!(!sec.title.trim().is_empty(), "section '{}' has empty title", sec.id);

        if let Some(ref toggle) = sec.enabled_field {
            assert!(
                seen_paths.insert(toggle.path.clone()),
                "duplicate toggle path '{}'",
                toggle.path
            );
            assert_eq!(toggle.control, SettingControlKind::Boolean);
            assert!(toggle.default_value.is_boolean());
            total_fields += 1;
        }

        for field in &sec.fields {
            assert!(
                seen_paths.insert(field.path.clone()),
                "duplicate field path '{}' in section '{}'",
                field.path,
                sec.id
            );
            assert!(!field.title.trim().is_empty(), "field '{}' has empty title", field.path);
            assert!(
                !field.description.trim().is_empty(),
                "field '{}' has empty description",
                field.path
            );
            assert!(matches!(field.reload, ReloadMode::Hot | ReloadMode::Restart));
            assert!(matches!(field.door, SettingDoor::TwoWay | SettingDoor::OneWay));

            // Every secret field (and every sensitive key name) must use `Secret` control and null
            // default (never a hardcoded secret).
            if field.control == SettingControlKind::Secret || is_secret_setting_key(&field.key) {
                assert_eq!(
                    field.control,
                    SettingControlKind::Secret,
                    "sensitive/secret field '{}' must use Secret control",
                    field.path
                );
                assert!(
                    field.default_value.is_null(),
                    "secret field '{}' must never declare a non-null default",
                    field.path
                );
            }

            // Every non-null `defaultValue` must validate against its own field JSON Schema!
            if !field.default_value.is_null() {
                if let Err(err) = validate_json_schema(&field.schema, &field.default_value) {
                    panic!(
                        "field '{}' defaultValue {} violates its own JSON Schema {}: {err}",
                        field.path, field.default_value, field.schema
                    );
                }
            }
            total_fields += 1;
        }
    }

    assert!(
        total_fields >= 120,
        "expected comprehensive core + 20-plugin catalog (>= 120 fields), got {total_fields}"
    );
}

#[test]
fn core_and_all_20_builtin_plugin_schema_defaults_match_rust_defaults() {
    let specs = load_all_builtin_specs();
    let catalog = build_plugin_settings_catalog(&specs);
    let mut errs: Vec<String> = Vec::new();

    // ── 0. `agents` coordinator + `{acp, claude, codex}` `[contracts] agent_runtime = 1` ──
    check_default(&mut errs, &catalog, "plugins.agents.enabled", json!(true));
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.agents",
        &AgentsCoordinatorConfig::default(),
        &[],
    );
    let default_prov = build_config_provenance(vec![SettingsLayerInput::new(
        ProvenanceLayerKind::Default,
        catalog.default_values_object(),
    )]);
    let empty_user = json!({});
    let catalog_view = build_settings_snapshot(SnapshotBuildParams {
        user_config_path: std::path::Path::new("config.toml"),
        exists: false,
        writable: true,
        base_hash: EMPTY_CONFIG_SHA256.to_string(),
        raw_user_config: &empty_user,
        allow_restart: true,
        catalog: &catalog,
        provenance: &default_prov,
        boot: None,
    });
    let view_sec = |id: &str| {
        catalog_view
            .sections
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("missing {id} section view"))
    };
    assert_eq!(
        view_sec("plugins.agents").contract_group.as_deref(),
        None,
        "plugins.agents is the coordinator, not an agent_runtime provider"
    );
    for rt_plugin in ["acp", "claude", "codex"] {
        let sec_id = format!("plugins.{rt_plugin}");
        check_default(&mut errs, &catalog, &format!("{sec_id}.enabled"), json!(false));
        let sec = view_sec(&sec_id);
        assert_eq!(
            sec.contract_group.as_deref(),
            Some("agent_runtimes"),
            "{sec_id} must auto-group under Agent Runtimes via [contracts] agent_runtime = 1"
        );
        assert_eq!(sec.contract_group_title.as_deref(), Some("Agent Runtimes"));
    }
    check_struct_defaults(&mut errs, &catalog, "plugins.acp", &AcpRuntimeConfig::default(), &[]);
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.claude",
        &ClaudeRuntimeConfig::default(),
        &[],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.codex",
        &CodexRuntimeConfig::default(),
        &[],
    );

    // ── 1. `codemode` ──
    check_struct_defaults(&mut errs, &catalog, "plugins.codemode", &CodeModeConfig::default(), &[]);

    // ── 2. `compaction` ──
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.compaction",
        &CompactionConfig::default(),
        &[],
    );

    // ── 2b. `plugins.computer` + `computer_policy` (`distribution = "external-only"`) ──
    check_default(&mut errs, &catalog, "plugins.computer.enabled", json!(false));
    check_default(&mut errs, &catalog, "plugins.computer_policy.enabled", json!(false));
    let computer_defaults = [
        ("action_timeout_ms", json!(15_000)),
        ("allow_without_policy", json!(false)),
        ("browser_bin", Value::Null),
        ("browser_no_sandbox", json!(false)),
        ("busctl_bin", Value::Null),
        ("desktop_atspi", json!(true)),
        ("desktop_driver", json!("x11")),
        ("desktop_network_namespace", json!(true)),
        ("desktop_wm_bin", Value::Null),
        ("device_scale_factor", json!(1.0)),
        ("draw_cursor", json!(true)),
        ("grim_bin", Value::Null),
        ("headless", json!(true)),
        ("idle_ttl_secs", json!(600)),
        ("image_format", json!("png")),
        ("max_capture_height", json!(800)),
        ("max_capture_width", json!(1280)),
        ("max_inline_image_bytes", json!(2_097_152)),
        ("max_sessions", json!(4)),
        ("max_snapshot_bytes", json!(32_768)),
        ("max_snapshot_nodes", json!(400)),
        ("navigation_timeout_ms", json!(30_000)),
        ("settle_ms", json!(200)),
        ("state_dir", Value::Null),
        ("viewport_height", json!(800)),
        ("viewport_width", json!(1280)),
        ("wayland_compositor_bin", Value::Null),
        ("wtype_bin", Value::Null),
        ("xvfb_bin", Value::Null),
    ];
    let computer_policy_defaults = [
        ("allow_attach", json!(false)),
        ("allow_attach_hosts", json!(["127.0.0.1", "::1", "localhost"])),
        ("allow_attach_socket_dirs", json!([])),
        ("allow_clipboard", json!(false)),
        ("allow_credential_fields", json!(false)),
        ("allow_desktop_apps", json!([])),
        ("allow_downloads", json!(false)),
        ("allow_file_uploads", json!(false)),
        ("allow_hosts", json!([])),
        ("allow_http", json!(true)),
        ("allow_net_grants", json!(true)),
        ("allow_persistent_profiles", json!(true)),
        ("deny_hosts", json!([])),
        ("deny_metadata", json!(true)),
        ("deny_private_cidrs", json!(true)),
        ("dns_timeout_ms", json!(3_000)),
        ("keep_last_screenshots", json!(3)),
    ];
    for (sec_id, expected, rust_ty) in [
        ("plugins.computer", computer_defaults.as_slice(), "ComputerConfig"),
        ("plugins.computer_policy", computer_policy_defaults.as_slice(), "ComputerPolicyConfig"),
    ] {
        for (key, val) in expected {
            check_default(&mut errs, &catalog, &format!("{sec_id}.{key}"), val.clone());
        }
        let sec = catalog.section(sec_id).unwrap_or_else(|| panic!("{sec_id} section"));
        let keys: BTreeSet<&str> = sec.fields.iter().map(|f| f.key.as_str()).collect();
        let want: BTreeSet<&str> = expected.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, want, "{sec_id} field set must stay in exact parity with {rust_ty}");
        for field in &sec.fields {
            assert_eq!(
                field.reload,
                ReloadMode::Hot,
                "{sec_id}.{} must stay hot-reloadable (matches on_config_reload)",
                field.key
            );
        }
    }

    // ── 3. `automations` (preserves `[[groups]] name = "cron"` toggle) ──
    check_default(&mut errs, &catalog, "plugins.cron.enabled", json!(true));

    // ── 3a. `permissions` (in-process L1 substrate + `protocol:permissions@1`) ──
    check_default(&mut errs, &catalog, "plugins.permissions.enabled", json!(true));

    // ── 3b. `plugins.diff` (`distribution = "external-only"`) ──
    check_default(&mut errs, &catalog, "plugins.diff.enabled", json!(true));
    check_default(&mut errs, &catalog, "plugins.diff.default_tab", json!("auto"));
    check_default(&mut errs, &catalog, "plugins.diff.provider_priority", json!([]));
    check_default(&mut errs, &catalog, "plugins.diff.store_id", Value::Null);
    check_default(&mut errs, &catalog, "plugins.diff.repo_root", Value::Null);
    check_default(&mut errs, &catalog, "plugins.diff.jj_bin", Value::Null);
    check_default(&mut errs, &catalog, "plugins.diff.command_timeout_ms", json!(15_000));
    check_default(&mut errs, &catalog, "plugins.diff.allow_agent_self_task_spawn", json!(false));
    let diff_sec = catalog.section("plugins.diff").expect("plugins.diff section");
    let diff_keys: BTreeSet<&str> = diff_sec.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        diff_keys,
        BTreeSet::from([
            "allow_agent_self_task_spawn",
            "command_timeout_ms",
            "default_tab",
            "jj_bin",
            "provider_priority",
            "repo_root",
            "store_id",
        ]),
        "plugins.diff field set must stay in exact parity with DiffConfig"
    );
    for field in &diff_sec.fields {
        assert_eq!(
            field.reload,
            ReloadMode::Hot,
            "plugins.diff.{} must stay hot-reloadable (matches on_config_reload)",
            field.key
        );
    }

    // ── 4. `feedback` ──
    check_struct_defaults(&mut errs, &catalog, "plugins.feedback", &FeedbackConfig::default(), &[]);

    // ── 4b. `plugins.flywheel` ──
    let fw_def = FlywheelConfig::default();
    check_default(&mut errs, &catalog, "plugins.flywheel.enabled", json!(false));
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel",
        &fw_def,
        &[
            "enabled",
            "workspace",
            "verify",
            "landing",
            "promotion",
            "cleanup",
            "media",
            "health",
            "shift_left",
            "ecosystem_audit",
        ],
    );
    check_struct_defaults(&mut errs, &catalog, "plugins.flywheel.workspace", &fw_def.workspace, &[]);
    check_struct_defaults(&mut errs, &catalog, "plugins.flywheel.verify", &fw_def.verify, &[]);
    check_struct_defaults(&mut errs, &catalog, "plugins.flywheel.landing", &fw_def.landing, &[]);
    check_struct_defaults(&mut errs, &catalog, "plugins.flywheel.promotion", &fw_def.promotion, &[]);
    check_struct_defaults(&mut errs, &catalog, "plugins.flywheel.cleanup", &fw_def.cleanup, &[]);
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.health",
        &fw_def.health,
        &["suites"],
    );
    check_default(&mut errs, &catalog, "plugins.flywheel.health.suites", json!([]));
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.shift_left",
        &fw_def.shift_left,
        &[],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.ecosystem_audit",
        &fw_def.ecosystem_audit,
        &["sources"],
    );
    check_default(
        &mut errs,
        &catalog,
        "plugins.flywheel.ecosystem_audit.sources",
        json!([]),
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.media",
        &fw_def.media,
        &["brief", "audio", "budget"],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.media.brief",
        &fw_def.media.brief,
        &[],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.media.audio",
        &fw_def.media.audio,
        &[],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.flywheel.media.budget",
        &fw_def.media.budget,
        &[],
    );

    // ── 5. `fs` + `safe_fs` ──
    let fs_def: FsWatchConfig = serde_json::from_str("{}").unwrap();
    let safe_fs_def: SafeFs = serde_json::from_str("{}").unwrap();
    check_default(&mut errs, &catalog, "fs.hot_reload", json!(false));
    check_default(&mut errs, &catalog, "fs.debounce_ms", json!(fs_def.debounce_ms));
    check_default(&mut errs, &catalog, "plugins.safe_fs.enabled", json!(true));
    check_struct_defaults(&mut errs, &catalog, "plugins.safe_fs", &safe_fs_def, &["search_scope"]);

    // ── 5b. `github` ──
    let gh_def = GithubPluginConfig::default();
    check_default(&mut errs, &catalog, "plugins.github.enabled", json!(false));
    check_struct_defaults(&mut errs, &catalog, "plugins.github", &gh_def, &["enabled"]);
    check_default(&mut errs, &catalog, "github.repos", json!(gh_def.repos));

    // ── 5c. `slack` ──
    let slack_def = SlackConfig::default();
    check_default(&mut errs, &catalog, "plugins.slack.enabled", json!(false));
    check_struct_defaults(&mut errs, &catalog, "plugins.slack", &slack_def, &["enabled"]);

    // ── 6. `gemini` (capability group inside `packages/models`) ──
    let gem_def = GeminiConfig::default();
    let gem_plug_def: GeminiGroupConfig = serde_json::from_str("{}").unwrap();
    check_struct_defaults(
        &mut errs,
        &catalog,
        "gemini",
        &gem_plug_def,
        &["allow_unauthenticated", "api_key"],
    );
    check_default(
        &mut errs,
        &catalog,
        "gemini.allow_unauthenticated",
        json!(gem_def.allow_unauthenticated),
    );
    check_default(&mut errs, &catalog, "gemini.api_key", Value::Null);
    assert_eq!(catalog.field("gemini.api_key").unwrap().control, SettingControlKind::Secret);
    check_default(&mut errs, &catalog, "gemini.google_search", json!(gem_plug_def.google_search));
    check_default(&mut errs, &catalog, "gemini.url_context", json!(gem_plug_def.url_context));

    // ── 6a. `grok` (peer `packages/grok`) ──
    let grok_def = GrokConfig::default();
    let grok_plug_def: GrokGroupConfig = serde_json::from_str("{}").unwrap();
    check_struct_defaults(
        &mut errs,
        &catalog,
        "grok",
        &grok_plug_def,
        &["allow_unauthenticated", "api_key"],
    );
    check_default(
        &mut errs,
        &catalog,
        "grok.allow_unauthenticated",
        json!(grok_def.allow_unauthenticated),
    );
    check_default(&mut errs, &catalog, "grok.api_key", Value::Null);
    assert_eq!(catalog.field("grok.api_key").unwrap().control, SettingControlKind::Secret);

    // ── 6b. `tasks` + `task_freshness` ──
    let tasks_def = TasksConfig::default();
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.tasks",
        &tasks_def,
        &["enabled", "badge", "organize"],
    );
    check_default(
        &mut errs,
        &catalog,
        "plugins.tasks.enabled",
        json!(serde_json::from_str::<TasksConfig>("{}").unwrap().enabled),
    );
    check_struct_defaults(&mut errs, &catalog, "plugins.tasks.badge", &tasks_def.badge, &["tags"]);
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.tasks.badge.tags",
        &tasks_def.badge.tags,
        &[],
    );
    check_struct_defaults(&mut errs, &catalog, "plugins.tasks.organize", &tasks_def.organize, &[]);
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.task_freshness",
        &TaskFreshnessConfig::default(),
        &["enabled"],
    );
    check_default(
        &mut errs,
        &catalog,
        "plugins.task_freshness.enabled",
        json!(serde_json::from_str::<TaskFreshnessConfig>("{}").unwrap().enabled),
    );

    // ── 7. `knowledge` ──
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.knowledge",
        &KnowledgeConfig::default(),
        &[],
    );

    // ── 8. `mcp` + `mcp.reconnect` ──
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.mcp",
        &McpConfig::default(),
        &["reconnect"],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.mcp.reconnect",
        &McpReconnectConfig::default(),
        &[],
    );

    // ── 9. `models` + `quota_guard` ──
    let qg_def: QuotaGuard = serde_json::from_str("{}").unwrap();
    check_default(&mut errs, &catalog, "models.default", Value::Null);
    check_default(&mut errs, &catalog, "models.fallbacks", json!([]));
    check_default(&mut errs, &catalog, "models.cmd", Value::Null);
    check_default(&mut errs, &catalog, "models.timeout_secs", Value::Null);
    check_default(&mut errs, &catalog, "models.stream", Value::Null);
    check_default(&mut errs, &catalog, "models.quota_dial", Value::Null);
    check_default(&mut errs, &catalog, "models.policy.allowed_providers", json!([]));
    check_default(&mut errs, &catalog, "models.policy.blocked_providers", json!([]));
    check_default(&mut errs, &catalog, "models.policy.require_https", json!(false));
    check_default(&mut errs, &catalog, "models.retry.max_retries_per_target", json!(0));
    check_default(&mut errs, &catalog, "models.retry.retry_backoff_ms", json!(50));
    check_default(&mut errs, &catalog, "models.retry.failover_on_429", json!(true));
    check_default(&mut errs, &catalog, "models.retry.failover_on_5xx", json!(true));
    check_default(&mut errs, &catalog, "models.retry.failover_on_4xx", json!(false));
    check_default(&mut errs, &catalog, "models.retry.failover_on_transport_error", json!(true));
    check_default(&mut errs, &catalog, "plugins.quota_guard.enabled", json!(true));
    check_struct_defaults(&mut errs, &catalog, "plugins.quota_guard", &qg_def, &["enabled"]);

    // ── 10. `net` + `safe_net` + `listener` ──
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.net",
        &NetPluginConfig::default(),
        &["outbound_bearer_token"],
    );
    check_default(&mut errs, &catalog, "plugins.net.outbound_bearer_token", Value::Null);
    assert_eq!(
        catalog.field("plugins.net.outbound_bearer_token").unwrap().control,
        SettingControlKind::Secret
    );
    check_default(&mut errs, &catalog, "plugins.safe_net.enabled", json!(true));
    check_struct_defaults(&mut errs, &catalog, "plugins.safe_net", &SafeNet::default(), &[]);

    // ── 11. `services` (`tools`, `plugins.tool_policy`, `auto_mode`, `rbac`, `elevations`) ──
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.tool_policy",
        &ToolPolicyConfig::default(),
        &["auto_mode"],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.tool_policy.auto_mode",
        &AutoModeConfig::default(),
        &[],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.rbac",
        &RbacConfig::default(),
        &["enabled"],
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.elevations",
        &ElevationsConfig::default(),
        &["enabled"],
    );

    // ── 12. `shell` + `safe_shell` + `loop_breaker` ──
    check_struct_defaults(&mut errs, &catalog, "plugins.shell", &ShellPluginConfig::default(), &[]);
    let ss_def: SafeShell = serde_json::from_str("{}").unwrap();
    check_default(&mut errs, &catalog, "plugins.safe_shell.enabled", json!(true));
    check_default(
        &mut errs,
        &catalog,
        "plugins.safe_shell.workspace_jail",
        json!(ss_def.workspace_jail),
    );
    check_default(&mut errs, &catalog, "plugins.safe_shell.kill_guard", json!(ss_def.kill_guard));
    check_default(
        &mut errs,
        &catalog,
        "plugins.safe_shell.deny_credentials",
        json!(ss_def.deny_credentials),
    );
    let lb_def = LoopBreaker::default();
    check_default(&mut errs, &catalog, "plugins.loop_breaker.max_streak", json!(lb_def.max_streak));

    // ── 13. `skills` + `skill_guards` ──
    check_struct_defaults(&mut errs, &catalog, "skills", &SkillsPluginConfig::default(), &[]);
    check_default(
        &mut errs,
        &catalog,
        "plugins.skill_guards.enabled",
        json!(serde_json::from_str::<SkillGuards>("{}").unwrap().enabled),
    );
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.skill_guards",
        &SkillGuards::default(),
        &["enabled"],
    );

    // ── 14. `store` + `store_client` (pinned) ──
    let st_def: StoreConfig = serde_json::from_str("{}").unwrap();
    let wf_def: StoreWatchFilter = serde_json::from_str("{}").unwrap();
    check_default(&mut errs, &catalog, "plugins.store.enabled", json!(true));
    assert!(catalog.field("plugins.store.enabled").unwrap().owner.is_pinned());
    check_default(&mut errs, &catalog, "plugins.store_client.enabled", json!(true));
    assert!(catalog.field("plugins.store_client.enabled").unwrap().owner.is_pinned());
    check_default(&mut errs, &catalog, "store.path", json!(st_def.path));
    check_default(&mut errs, &catalog, "store.watch", json!(false));
    check_default(&mut errs, &catalog, "store.watch_targets", json!(wf_def.targets));
    check_default(&mut errs, &catalog, "store.watch_kinds", json!(wf_def.kinds));
    check_default(&mut errs, &catalog, "store.watch_mentions", json!(wf_def.mentions));
    check_default(&mut errs, &catalog, "store.exclude_self", json!(true));

    // ── 15. `swarm` + `spawn` (`[spawn]`) + decoupled policy groups ──
    let spawn_def = SpawnFileConfig::default();
    check_struct_defaults(&mut errs, &catalog, "spawn", &spawn_def, &["inproc"]);
    check_struct_defaults(&mut errs, &catalog, "spawn.inproc", &spawn_def.inproc, &[]);
    assert!(
        catalog.section("plugins.spawn").is_none(),
        "spawn config lives at top-level [spawn], not [plugins.spawn]"
    );
    check_default(&mut errs, &catalog, "swarm.count", json!(3));
    check_default(&mut errs, &catalog, "plugins.actor_liveness.ttl_ms", json!(300_000));
    let tasks_def = TasksConfig::default();
    check_default(&mut errs, &catalog, "plugins.tasks.default_tab", json!(tasks_def.default_tab));
    check_default(&mut errs, &catalog, "plugins.tasks.expose_task_crud", json!(true));
    check_default(&mut errs, &catalog, "plugins.tasks.badge.preset", json!(tasks_def.badge.preset));
    check_default(
        &mut errs,
        &catalog,
        "plugins.tasks.organize.mode",
        json!(tasks_def.organize.mode),
    );
    check_default(&mut errs, &catalog, "plugins.path_locks.default_ttl_ms", json!(900_000));
    check_default(&mut errs, &catalog, "plugins.review_gate.block_self_approve", json!(true));
    check_default(
        &mut errs,
        &catalog,
        "plugins.wake_router.default_agent_mentions_only",
        json!(true),
    );
    check_default(
        &mut errs,
        &catalog,
        "plugins.wake_router.default_human_mentions_only",
        json!(false),
    );

    // ── 16. `tape` + `lightbulb` ──
    check_struct_defaults(&mut errs, &catalog, "tape", &TapeRetentionConfig::default(), &[]);
    check_struct_defaults(
        &mut errs,
        &catalog,
        "plugins.lightbulb",
        &Lightbulb::default(),
        &["enabled"],
    );
    check_default(
        &mut errs,
        &catalog,
        "plugins.lightbulb.enabled",
        json!(serde_json::from_str::<Lightbulb>("{}").unwrap().enabled),
    );

    // ── 17. `telemetry` ──
    check_struct_defaults(&mut errs, &catalog, "telemetry", &TelemetryPluginConfig::default(), &[]);
    check_default(&mut errs, &catalog, "plugins.telemetry.enabled", json!(true));

    // ── 18. `turn` (pinned) + `turn_retry` ──
    check_default(&mut errs, &catalog, "plugins.turn.enabled", json!(true));
    assert!(catalog.field("plugins.turn.enabled").unwrap().owner.is_pinned());
    check_struct_defaults(&mut errs, &catalog, "plugins.turn", &TurnConfig::default(), &[]);
    check_struct_defaults(&mut errs, &catalog, "plugins.turn_retry", &TurnRetry::default(), &[]);

    // ── 18b. `plugins.views` + `views_lifecycle` (`distribution = "external-only"`) ──
    check_default(&mut errs, &catalog, "plugins.views.enabled", json!(true));
    check_default(&mut errs, &catalog, "plugins.views_lifecycle.enabled", json!(true));
    check_default(&mut errs, &catalog, "plugins.views.store_id", Value::Null);
    check_default(&mut errs, &catalog, "plugins.views.ui_dir", Value::Null);
    check_default(&mut errs, &catalog, "plugins.views.trash_ttl_ms", json!(604_800_000));
    check_default(&mut errs, &catalog, "plugins.views.soft_close_ttl_ms", json!(30_000));
    check_default(&mut errs, &catalog, "plugins.views.mirror_user_specs", json!(true));
    let views_sec = catalog.section("plugins.views").expect("plugins.views section");
    let views_keys: BTreeSet<&str> = views_sec.fields.iter().map(|f| f.key.as_str()).collect();
    assert_eq!(
        views_keys,
        BTreeSet::from([
            "mirror_user_specs",
            "soft_close_ttl_ms",
            "store_id",
            "trash_ttl_ms",
            "ui_dir",
        ]),
        "plugins.views field set must stay in exact parity with ViewsConfig"
    );
    for field in &views_sec.fields {
        assert_eq!(
            field.reload,
            ReloadMode::Hot,
            "plugins.views.{} must stay hot-reloadable (matches on_config_reload)",
            field.key
        );
    }
    let views_lifecycle_sec =
        catalog.section("plugins.views_lifecycle").expect("plugins.views_lifecycle section");
    assert!(
        views_lifecycle_sec.fields.is_empty(),
        "plugins.views_lifecycle declares only an enabled toggle, got {:?}",
        views_lifecycle_sec.fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>()
    );

    // ── 19. `workbench` ──
    let wb_def: WorkbenchConfig = serde_json::from_str("{}").unwrap();
    check_default(&mut errs, &catalog, "plugins.workbench.enabled", json!(true));
    check_struct_defaults(&mut errs, &catalog, "plugins.workbench", &wb_def, &[]);

    // ── 20. `speech2text` (unbundled standalone plugin; verify manifest parity via defaults) ──
    check_default(&mut errs, &catalog, "plugins.speech2text.enabled", json!(true));
    check_default(&mut errs, &catalog, "plugins.speech2text.provider", json!("auto"));
    check_default(&mut errs, &catalog, "plugins.speech2text.language", json!(""));
    check_default(&mut errs, &catalog, "plugins.speech2text.model", Value::Null);
    check_default(&mut errs, &catalog, "plugins.speech2text.endpoint", Value::Null);
    check_default(&mut errs, &catalog, "plugins.speech2text.api_key_env", Value::Null);
    check_default(&mut errs, &catalog, "plugins.speech2text.api_key", Value::Null);
    check_default(&mut errs, &catalog, "plugins.speech2text.continuous", json!(true));
    check_default(&mut errs, &catalog, "plugins.speech2text.interim_results", json!(true));
    check_default(&mut errs, &catalog, "plugins.speech2text.max_duration_secs", json!(60));

    // ── 21. `workspace` ──
    let ws_def: WorkspaceConfig = serde_json::from_str("{}").unwrap();
    check_default(&mut errs, &catalog, "plugins.workspace.root_dir", Value::Null);
    check_default(
        &mut errs,
        &catalog,
        "plugins.workspace.command_timeout_ms",
        json!(ws_def.command_timeout_ms),
    );
    check_default(
        &mut errs,
        &catalog,
        "plugins.workspace.max_copy_bytes",
        json!(ws_def.max_copy_bytes),
    );

    for restart_path in [
        "gemini.default_model",
        "plugins.mcp.connect_timeout_ms",
        "plugins.mcp.reconnect.max_retries",
        "telemetry.verbose",
    ] {
        assert_eq!(
            catalog.field(restart_path).unwrap().reload,
            ReloadMode::Restart,
            "{restart_path} belongs to a plugin without on_config_reload and must report ReloadMode::Restart"
        );
    }

    assert!(
        errs.is_empty(),
        "found {} schema-default parity mismatches:\n  - {}",
        errs.len(),
        errs.join("\n  - ")
    );
}

#[test]
fn runtime_round_trip_tool_policy_spawn_tape_retention_deny_unknown_fields_and_custom_store_backend(
) {
    let specs = load_all_builtin_specs();
    let catalog = build_plugin_settings_catalog(&specs);
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("config.toml");

    let prov = build_config_provenance(vec![SettingsLayerInput::new(
        ProvenanceLayerKind::Default,
        catalog.default_values_object(),
    )]);

    // Patch `[plugins.tool_policy]`, `[spawn]`, `[tape]` retention keys, and custom `store.backend`
    // in one atomic batch, then load each directly via its real runtime `deny_unknown_fields` reader!
    let outcome = patch_user_config_toml(
        &cfg,
        &catalog,
        &prov,
        &SettingsPatchRequest {
            base_hash: EMPTY_CONFIG_SHA256.to_string(),
            client_op_id: None,
            validate_only: false,
            ops: vec![
                SettingsPatchOp::Set {
                    path: "plugins.tool_policy.max_door".into(),
                    value: json!("two_way"),
                },
                SettingsPatchOp::Set {
                    path: "plugins.tool_policy.allow".into(),
                    value: json!(["read_file", "run_shell_command"]),
                },
                SettingsPatchOp::Set {
                    path: "plugins.tool_policy.deny".into(),
                    value: json!(["edit_file"]),
                },
                SettingsPatchOp::Set { path: "spawn.allow_custom_cmd".into(), value: json!(true) },
                SettingsPatchOp::Set { path: "tape.max_age_secs".into(), value: json!(86_400) },
                SettingsPatchOp::Set {
                    path: "tape.max_trajectories_bytes".into(),
                    value: json!(1_048_576),
                },
                SettingsPatchOp::Set {
                    path: "tape.max_blobs_bytes".into(),
                    value: json!(2_097_152),
                },
                SettingsPatchOp::Set { path: "tape.prune_on_start".into(), value: json!(false) },
                SettingsPatchOp::Set {
                    path: "store.backend".into(),
                    value: json!("spanner_custom"),
                },
            ],
        },
        &PatchOptions::human_default(),
    )
    .expect("patch tool_policy + spawn + tape + store.backend");
    assert!(outcome.wrote);

    // 1. `ToolPolicyConfig` reads `[plugins.tool_policy]` (`deny_unknown_fields`).
    let tp: ToolPolicyConfig =
        try_load_config_section(&cfg, "plugins.tool_policy").expect("load [plugins.tool_policy]");
    assert_eq!(tp.allow, vec!["read_file", "run_shell_command"]);
    assert_eq!(tp.deny, vec!["edit_file"]);
    assert!(tp.max_door.is_some());

    // 2. `SpawnFileConfig` reads top-level `[spawn]` (`deny_unknown_fields`).
    let sp: SpawnFileConfig = try_load_config_section(&cfg, "spawn").expect("load [spawn]");
    assert!(sp.allow_custom_cmd);

    // 3. Both `TapeRetentionConfig` AND `TapeHelloConfig` (`deny_unknown_fields`) deserialize `[tape]`!
    let ret: TapeRetentionConfig =
        try_load_config_section(&cfg, "tape").expect("load [tape] retention");
    assert_eq!(ret.max_age_secs, 86_400);
    assert_eq!(ret.max_trajectories_bytes, 1_048_576);
    assert_eq!(ret.max_blobs_bytes, 2_097_152);
    assert!(!ret.prune_on_start);
    let hello_cfg: TapeHelloConfig =
        try_load_config_section(&cfg, "tape").expect("load [tape] into TapeHelloConfig");
    assert_eq!(hello_cfg.max_age_secs, Some(86_400));
    assert_eq!(hello_cfg.prune_on_start, Some(false));

    // 4. `StoreConfig` accepts custom plugin backend names (`StoreBackendKind::Plugin`).
    let sc: StoreConfig = try_load_config_section(&cfg, "store").expect("load [store]");
    assert_eq!(serde_json::to_value(&sc.backend).unwrap(), json!("spanner_custom"));

    // 5. Strict `deny_unknown_fields` sections (`gemini`, `plugins.computer`,
    //    `plugins.computer_policy`, `plugins.diff`, `plugins.tool_policy`, `plugins.rbac`,
    //    `plugins.views`) must reject unknown sub-keys in `patch_user_config_toml`.
    let raw = fs::read_to_string(&cfg).unwrap();
    let base = sha256_hex(raw.as_bytes());
    for bogus in [
        "gemini.bogus_field",
        "plugins.computer.bogus_field",
        "plugins.computer_policy.bogus_field",
        "plugins.diff.bogus_field",
        "plugins.tool_policy.bogus_field",
        "plugins.rbac.bogus_field",
        "plugins.views.bogus_field",
    ] {
        let err = patch_user_config_toml(
            &cfg,
            &catalog,
            &prov,
            &SettingsPatchRequest {
                base_hash: base.clone(),
                client_op_id: None,
                validate_only: false,
                ops: vec![SettingsPatchOp::Set { path: bogus.into(), value: json!(123) }],
            },
            &PatchOptions::human_default(),
        )
        .expect_err(&format!("{bogus} must be rejected"));
        assert_eq!(err.code.as_str(), "E_SETTING_UNKNOWN", "failed on {bogus}");
    }
}

#[test]
fn role_agent_bundles_and_store_swarm_recipe_enforce_axiom_5_contract() {
    use impromptu_swarm::agent_bundle::strip_yaml_frontmatter;

    let bundles = [
        ("lead", include_str!("../../agent/profiles/lead/AGENT.md")),
        ("worker", include_str!("../../agent/profiles/worker/AGENT.md")),
        ("reviewer", include_str!("../../agent/profiles/reviewer/AGENT.md")),
        ("pm", include_str!("../../agent/profiles/pm/AGENT.md")),
    ];
    let mut total_tokens = 0usize;
    for (role, raw) in bundles {
        let raw_tokens = raw.len().div_ceil(4);
        assert!(
            raw_tokens <= 550,
            "agent/profiles/{role}/AGENT.md uses ~{raw_tokens} tokens ({} B, max 550)",
            raw.len()
        );
        total_tokens += raw_tokens;

        let body = strip_yaml_frontmatter(raw);
        assert!(!body.trim().is_empty() && body.len() < raw.len(), "{role} must strip frontmatter");
        assert!(body.contains("PromoteTrain"), "agent/profiles/{role}/AGENT.md must name PromoteTrain");
        for forbidden in [
            "TaskDispatcher",
            "claim_if_unassigned",
            "channel_subscribe",
            "channel_unsubscribe",
            "worker1",
            "final-response",
        ] {
            assert!(
                !raw.contains(forbidden),
                "agent/profiles/{role}/AGENT.md contains stale/mode-bleed token {forbidden:?}"
            );
        }
    }
    assert!(
        total_tokens <= 2200,
        "agent/profiles/{{lead,worker,reviewer,pm}}/AGENT.md total ~{total_tokens} tokens (max 2200)"
    );

    let recipe = include_str!("../recipes/store_swarm.toml");
    let _parsed: toml::Value = toml::from_str(recipe).expect("valid store_swarm.toml");
    let agents_cfg = impromptu_agents::AgentsConfigSet::from_toml_str(recipe)
        .expect("store_swarm.toml native [agents.*] entries must parse cleanly");
    assert!(
        agents_cfg.agents.is_empty(),
        "store_swarm.toml declares only native swarm agents, got {:?}",
        agents_cfg.agents.keys().collect::<Vec<_>>()
    );
    assert!(
        !recipe.contains("final-response"),
        "eval-only final-response prose must stay in tools/eval/, not imp/recipes/store_swarm.toml"
    );
}

#[test]
fn all_harness_provider_plugins_are_default_off_with_fresh_complete_onboarding() {
    use impromptu_core::plugin::{SetupAuthDecl, SetupBinaryDecl};
    use impromptu_services::inbox::INBOX_NODE_KIND;
    use impromptu_services::plugin_setup::{
        audit_provider_onboarding, is_harness_provider, manifest_default_enabled,
        run_doctor_setup_checks, sync_plugin_setup_inbox, AuthProbeOutcome, BinaryProbeOutcome,
        SetupProbe, ONBOARDING_FRESHNESS_MAX_AGE_DAYS,
    };
    use impromptu_services::secrets::SecretStore;
    use impromptu_store::{epoch_now_ms, in_memory_store, Caller, NodeQuery};

    struct OfflineMissingProbe;
    impl SetupProbe for OfflineMissingProbe {
        fn has_binary(&self, _: &str) -> bool { false }
        fn probe_binary(&self, _: &SetupBinaryDecl, _: Option<&str>) -> BinaryProbeOutcome {
            BinaryProbeOutcome::Missing
        }
        fn probe_auth(&self, _: &str, _: &SetupAuthDecl) -> AuthProbeOutcome {
            AuthProbeOutcome::Unauthenticated { detail: None }
        }
    }

    let specs = load_all_builtin_specs();
    let now_ms = epoch_now_ms();
    let mut providers = BTreeSet::new();
    let mut audit_errs = Vec::new();
    let mut default_entries = Vec::new();
    for spec in &specs {
        if is_harness_provider(spec) {
            providers.insert(spec.name.clone());
            assert_eq!(spec.default_enabled, Some(false), "{} must be default-OFF", spec.name);
            assert!(!manifest_default_enabled(spec), "{} effective default must be OFF", spec.name);
            audit_errs.extend(audit_provider_onboarding(spec, now_ms));
            let future_ms = now_ms + (ONBOARDING_FRESHNESS_MAX_AGE_DAYS + 2) * 86_400_000;
            assert!(
                audit_provider_onboarding(spec, future_ms).iter().any(|e| e.contains("stale")),
                "{} must be flagged stale past {}d",
                spec.name,
                ONBOARDING_FRESHNESS_MAX_AGE_DAYS
            );
        }
        default_entries.push((spec.clone(), manifest_default_enabled(spec)));
    }
    assert_eq!(
        providers,
        BTreeSet::from(["acp".into(), "claude".into(), "codex".into(), "gemini".into(), "grok".into()]),
        "unexpected OSS harness provider plugin set"
    );
    assert!(audit_errs.is_empty(), "provider onboarding audit failures:\n{}", audit_errs.join("\n"));

    // L1 coordinators remain distinct from harness providers and enabled by default.
    for coord in ["agents", "models"] {
        let s = specs.iter().find(|s| s.name == coord).unwrap_or_else(|| panic!("missing {coord}"));
        assert!(!is_harness_provider(s), "coordinator {coord} must not be classified as provider");
        assert!(manifest_default_enabled(s), "coordinator {coord} must remain default-ON");
    }

    // Fresh default-config start: zero doctor issues and zero setup_required Inbox cards.
    let tmp = tempfile::tempdir().unwrap();
    let secrets = SecretStore::vault_only(tmp.path().join("state")).with_env_fallback(false);
    let doc = run_doctor_setup_checks(&default_entries, &secrets, &OfflineMissingProbe);
    assert!(
        doc.ok && doc.issues.is_empty() && doc.unready_enabled.is_empty(),
        "default config must produce zero setup issues: {doc:?}"
    );
    let store = in_memory_store();
    let caller = Caller::new("parity");
    for rep in &doc.plugins {
        sync_plugin_setup_inbox(&store, rep, &caller).unwrap();
    }
    let cards = store
        .node_query(NodeQuery { tags: vec![INBOX_NODE_KIND.into()], ..Default::default() })
        .unwrap();
    assert!(cards.is_empty(), "default config must emit zero Inbox cards: {cards:?}");
}

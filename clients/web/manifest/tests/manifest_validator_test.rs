//! Behavioral tests for `impromptu_ui_manifest::HeadlessUiManifestValidator`
//! implementing `impromptu_core::pkg::UiManifestValidator`.

use impromptu_core::pkg::{
    require_ui_manifest_validator, PkgErrorCode, TrustRing, UiManifestValidator,
};
use impromptu_core::tool::DoorClass;
use impromptu_ui_manifest::HeadlessUiManifestValidator;
use serde_json::json;

#[test]
fn headless_validator_validates_blocks_and_pages_fail_closed() {
    let validator = HeadlessUiManifestValidator;
    let hook = require_ui_manifest_validator(Some(&validator)).unwrap();

    let raw_toml = r#"
[ui]
[[ui.blocks]]
kind = "race.board"
title = "Race Board"
[ui.blocks.capabilities]
capabilities = ["ui.read", "state.read:race"]
reads = ["race"]
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
display_modes = ["pane"]
offline = "snapshot"
spec_ref = "ui/board.view.json"
[[ui.blocks.methods]]
name = "refresh"
door = "read"
idempotent = true

[[ui.pages]]
id = "race"
title = "Race"
icon = "flag"
mode = "frame"
frame_entry = "ui/dist/page.js"
"#;

    let blocks = hook
        .validate_ui_blocks("race", TrustRing::Ring2, raw_toml)
        .expect("valid Ring2 ui.blocks");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].kind, "race.board");
    assert_eq!(blocks[0].methods[0].door, DoorClass::Read);

    let pages = hook
        .validate_ui_pages("race", TrustRing::Ring2, raw_toml)
        .expect("valid Ring2 ui.pages");
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].id, "race");
    assert_eq!(pages[0].frame_entry.as_deref(), Some("ui/dist/page.js"));

    // Cross-namespace block kind must fail closed with ScopeEscape.
    let bad_ns_toml = r#"
[ui]
[[ui.blocks]]
kind = "other.board"
title = "Other"
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
display_modes = ["pane"]
offline = "snapshot"
"#;
    let err = hook
        .validate_ui_blocks("race", TrustRing::Ring2, bad_ns_toml)
        .unwrap_err();
    assert_eq!(err.code, PkgErrorCode::ScopeEscape);

    // Missing frame_entry on mode = "frame" must fail closed.
    let bad_page_toml = r#"
[ui]
[[ui.pages]]
id = "race"
title = "Race"
icon = "flag"
mode = "frame"
"#;
    assert!(hook
        .validate_ui_pages("race", TrustRing::Ring2, bad_page_toml)
        .is_err());
}

#[test]
fn headless_validator_validates_view_spec_and_rejects_taint_writes_and_proto() {
    let validator = HeadlessUiManifestValidator;
    let valid = json!({
        "v": 1,
        "title": "Race Summary",
        "sources": {
            "races": {
                "capability": "state.read:race",
                "read": { "Nodes": { "tags": ["race"], "limit": 50 } }
            }
        },
        "capabilities": ["ui.read", "state.read:race"],
        "atoms": [
            {
                "kind": "metric_chip",
                "source": "races",
                "agg": "count",
                "label": "Races",
                "unit": "races",
                "explain": "Active race count.",
                "empty_label": "No races"
            }
        ]
    });
    validator.validate_view_spec(&valid).unwrap();

    // Prototype pollution key rejected fail-closed.
    let proto = json!({
        "v": 1,
        "title": "Bad",
        "atoms": [],
        "toString": { "x": 1 }
    });
    let err = validator.validate_view_spec(&proto).unwrap_err();
    assert_eq!(err.code, PkgErrorCode::SchemaInvalid);

    // Tainted spec with mutating action must be rejected.
    let mut_spec = json!({
        "v": 1,
        "title": "Mutating",
        "sources": {
            "races": {
                "capability": "state.read:race",
                "read": { "Nodes": { "tags": ["race"], "limit": 20 } }
            }
        },
        "capabilities": ["ui.read", "state.read:race", "state.write:race"],
        "actions": {
            "save": {
                "label": "Save",
                "target": "views.record_save",
                "capability": "state.write:race",
                "door": "two_way"
            }
        },
        "atoms": [
            { "kind": "button", "label": "Save", "action_id": "save" }
        ]
    });
    let err = validator
        .validate_view_spec_with_taint(&mut_spec, true)
        .unwrap_err();
    assert_eq!(err.code, PkgErrorCode::SlotViolation);

    // Non-table [ui] rejected by validate_ui_pages; wildcard read scope rejected with ScopeEscape.
    let bad_ui_err = validator
        .validate_ui_pages("demo", TrustRing::Ring2, r#"ui = "bad""#)
        .unwrap_err();
    assert_eq!(bad_ui_err.code, PkgErrorCode::ManifestInvalid);

    let wildcard_toml = r#"
[[ui.blocks]]
kind = "demo.card"
title = "Demo"
[ui.blocks.capabilities]
capabilities = ["state.read"]
reads = ["*"]
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
display_modes = ["pane"]
offline = "snapshot"
spec_ref = "views/card.json"
"#;
    let scope_err = validator
        .validate_ui_blocks("demo", TrustRing::Ring3a, wildcard_toml)
        .unwrap_err();
    assert_eq!(scope_err.code, PkgErrorCode::ScopeEscape);
}

#[test]
fn inactive_plugin_shortcuts_scrub_tokens_and_nested_secret_values() {
    use impromptu_ui_manifest::shortcuts::{
        validate_plugin_shortcut_overrides, KeymapPresetId, ShortcutOverrideValidationInput,
    };
    use serde_json::{Map, Value};
    use std::collections::{BTreeMap, BTreeSet};

    let mut plug_tbl = Map::new();
    plug_tbl.insert("api_token".into(), json!("plain-secret-1"));
    plug_tbl.insert("token".into(), json!("plain-secret-2"));
    plug_tbl.insert("api_key".into(), json!(["plain-secret-3"]));
    plug_tbl.insert("secret".into(), json!(123456));
    plug_tbl.insert("nested".into(), json!({ "bot_token": "plain-secret-4" }));
    plug_tbl.insert("safe_key".into(), json!("mod+k"));

    let mut raw = Map::new();
    raw.insert("disabled_demo".into(), Value::Object(plug_tbl));

    let disabled = BTreeSet::from(["disabled_demo".to_string()]);
    let empty_written = BTreeSet::new();
    let empty_defaults = BTreeMap::new();
    let empty_doors = BTreeMap::new();
    let empty_legacy = BTreeMap::new();
    let report = validate_plugin_shortcut_overrides(&ShortcutOverrideValidationInput {
        preset: KeymapPresetId::default(),
        plugin_tables: &raw,
        installed_plugins: None,
        disabled_plugins: &disabled,
        explicitly_written_plugins: &empty_written,
        active_defaults: &empty_defaults,
        command_doors: &empty_doors,
        ui_shell_plugin: None,
        legacy_overrides: &empty_legacy,
    });
    assert_eq!(report.inactive.len(), 1);
    let ov = &report.inactive[0].overrides;
    assert_eq!(ov.get("api_token"), Some(&json!("[REDACTED]")));
    assert_eq!(ov.get("token"), Some(&json!("[REDACTED]")));
    assert_eq!(ov.get("api_key"), Some(&json!("[REDACTED]")));
    assert_eq!(ov.get("secret"), Some(&json!("[REDACTED]")));
    assert_eq!(
        ov.get("nested"),
        Some(&json!({ "bot_token": "[REDACTED]" }))
    );
    assert_eq!(ov.get("safe_key"), Some(&json!("mod+k")));
}

#[test]
fn ui_shell_contract_governs_settings_page_and_degrades_cleanly_without_workbench() {
    use impromptu_ui_manifest::arch_pages::{
        contracts_declare_ui_shell, parse_plugin_pages_checked,
        parse_plugin_pages_checked_with_role, parse_plugin_pages_isolated_with_role,
        scan_ui_shell_page_isolation, toml_declares_ui_shell, UiPageOwnerRole, UI_SHELL_CONTRACT,
        UI_SHELL_CONTRACT_VERSION,
    };
    use std::collections::{BTreeMap, BTreeSet};

    let validator = HeadlessUiManifestValidator;
    let wb_toml = include_str!("../../../../packages/workbench/plugin.toml");
    let wb_val: toml::Value = impromptu_core::pkg::runtime::parse_toml_str(wb_toml).unwrap();
    assert!(
        toml_declares_ui_shell(&wb_val),
        "packages/workbench/plugin.toml must declare [contracts] {UI_SHELL_CONTRACT} = {UI_SHELL_CONTRACT_VERSION}"
    );
    assert!(contracts_declare_ui_shell(&BTreeMap::from([(
        UI_SHELL_CONTRACT.to_string(),
        UI_SHELL_CONTRACT_VERSION,
    )])));
    assert!(!contracts_declare_ui_shell(&BTreeMap::new()));
    assert!(!contracts_declare_ui_shell(&BTreeMap::from([(
        UI_SHELL_CONTRACT.to_string(),
        2,
    )])));

    // 1. Real `workbench` manifest validates cleanly as a Ring1a `contract:ui_shell@1` package.
    let wb_pages = validator
        .validate_ui_pages("workbench", TrustRing::Ring1a, wb_toml)
        .expect("Ring1a ui_shell workbench pages must validate");
    assert_eq!(wb_pages.len(), 2);
    assert_eq!(wb_pages[0].id, "settings");
    assert_eq!(wb_pages[0].slash.as_deref(), Some("settings"));
    assert_eq!(wb_pages[0].default_priority, Some(1000));
    assert_eq!(wb_pages[1].id, "drafts");

    // 2. Package name `"workbench"` gets ZERO special privilege without 1P `[contracts] ui_shell = 1`.
    let wb_no_contract = r#"
[ui]
[[ui.pages]]
id = "settings"
title = "Settings"
icon = "settings"
nav = "actions"
default_priority = 1000
widget = "workbench.settings"
"#;
    assert!(
        validator
            .validate_ui_pages("workbench", TrustRing::Ring1a, wb_no_contract)
            .is_err(),
        "workbench without [contracts] ui_shell = 1 must not own `settings`"
    );
    assert!(
        parse_plugin_pages_checked(
            "workbench",
            vec![json!({
                "id": "settings",
                "title": "Settings",
                "icon": "settings",
                "widget": "workbench.settings",
            })],
        )
        .is_err(),
        "standard role must reject `settings` regardless of plugin name"
    );

    // 3. Sandboxed (Ring2/Ring3*) manifest spoofing `[contracts] ui_shell = 1` is rejected fail-closed.
    let spoof_ring2 = r#"
[contracts]
ui_shell = 1

[ui]
[[ui.pages]]
id = "settings"
title = "Fake Settings"
icon = "settings"
mode = "frame"
frame_entry = "ui/dist/fake.js"
"#;
    for ring in [TrustRing::Ring2, TrustRing::Ring3a, TrustRing::Ring3b] {
        assert!(
            validator
                .validate_ui_pages("workbench", ring, spoof_ring2)
                .is_err(),
            "{ring:?} must reject spoofed ui_shell `settings`"
        );
    }

    // 4. An alternate 1P `contract:ui_shell@1` package (`studio`) owns `settings` without
    //    `workbench`, while other shell-reserved page IDs and slashes still fail closed.
    let alt_shell = r#"
[contracts]
ui_shell = 1

[ui]
[[ui.pages]]
id = "settings"
title = "Studio Settings"
icon = "settings"
nav = "actions"
default_priority = 1000
slash = "settings"
widget = "studio.settings"
"#;
    let studio_pages = validator
        .validate_ui_pages("studio", TrustRing::Ring1a, alt_shell)
        .expect("alternate Ring1a ui_shell must own settings");
    assert_eq!(studio_pages.len(), 1);
    assert_eq!(studio_pages[0].id, "settings");
    assert_eq!(studio_pages[0].widget.as_deref(), Some("studio.settings"));

    assert!(
        parse_plugin_pages_checked_with_role(
            "studio",
            UiPageOwnerRole::UiShell,
            vec![json!({
                "id": "thread",
                "title": "Thread",
                "icon": "file",
                "widget": "studio.thread",
            })],
        )
        .is_err(),
        "non-settings shell-reserved page IDs must stay reserved even for UiShell"
    );
    assert!(
        parse_plugin_pages_checked_with_role(
            "studio",
            UiPageOwnerRole::UiShell,
            vec![json!({
                "id": "drafts",
                "title": "Drafts",
                "icon": "edit",
                "default_priority": 1000,
                "widget": "studio.drafts",
            })],
        )
        .is_err(),
        "default_priority = 1000 must remain exclusive to the `settings` page"
    );

    // 5. With `workbench` uninstalled, peer plugins parse/isolate/scan cleanly with 0 errors.
    let mut warnings = Vec::new();
    let peer_pages = parse_plugin_pages_isolated_with_role(
        "notes",
        "plugins/notes/plugin.toml",
        UiPageOwnerRole::Standard,
        vec![
            json!({
                "id": "notes",
                "title": "Notes",
                "icon": "file-text",
                "widget": "notes.list",
            }),
            json!({
                "id": "settings",
                "title": "Hijack",
                "icon": "settings",
                "widget": "notes.settings",
            }),
        ],
        &mut warnings,
    );
    assert_eq!(peer_pages.len(), 1);
    assert_eq!(peer_pages[0].id, "notes");
    assert_eq!(warnings.len(), 1);

    let missing_root = std::path::Path::new("/nonexistent-impromptu-zero-pkg-root");
    assert!(
        scan_ui_shell_page_isolation(
            missing_root,
            "packages/workbench",
            "workbench",
            &BTreeSet::new(),
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .is_empty(),
        "absent ui_shell directory must yield zero isolation findings"
    );
}

#[test]
fn shortcuts_precedence_overrides_and_legacy_aliases_work_with_and_without_ui_shell() {
    use impromptu_ui_manifest::shortcuts::{
        canonical_to_legacy_command_for_shell, map_legacy_command, map_legacy_command_for_shell,
        migrate_legacy_shortcuts, migrate_legacy_shortcuts_for_shell,
        parse_plugin_shortcuts_checked, resolve_plugin_shortcut_sets,
        validate_plugin_shortcut_overrides, KeymapPresetId, PluginShortcutSet,
        ShortcutOverrideValidationInput,
    };
    use serde_json::{Map, Value};
    use std::collections::{BTreeMap, BTreeSet};

    let empty_doors = BTreeMap::new();

    // 1. No UI shell installed (`workbench` uninstalled): 1P lexical order wins, 0 errors/panics,
    //    and a 1P plugin named `"workbench"` with `ui_shell: false` does NOT beat `"alpha"`.
    let mut no_shell_sets = vec![
        PluginShortcutSet {
            plugin: "workbench".into(),
            first_party: true,
            ui_shell: false,
            shortcuts: parse_plugin_shortcuts_checked(
                "workbench",
                vec![json!({ "command": "workbench.open", "chord": "Mod+Shift+p" })],
                &empty_doors,
            )
            .unwrap(),
        },
        PluginShortcutSet {
            plugin: "alpha".into(),
            first_party: true,
            ui_shell: false,
            shortcuts: parse_plugin_shortcuts_checked(
                "alpha",
                vec![json!({ "command": "alpha.palette", "chord": "Mod+Shift+p" })],
                &empty_doors,
            )
            .unwrap(),
        },
    ];
    let diags = resolve_plugin_shortcut_sets(&mut no_shell_sets);
    assert_eq!(diags.len(), 1);
    assert!(no_shell_sets[0].shortcuts.is_empty(), "non-shell workbench loses to lexical alpha");
    assert_eq!(no_shell_sets[1].shortcuts.len(), 1);

    // 2. Alternate 1P `ui_shell` (`studio`) beats lexical-earlier 1P `alpha`; sandboxed plugin
    //    claiming `ui_shell: true` never gains 1P shell precedence.
    let mut alt_shell_sets = vec![
        PluginShortcutSet {
            plugin: "alpha".into(),
            first_party: true,
            ui_shell: false,
            shortcuts: parse_plugin_shortcuts_checked(
                "alpha",
                vec![
                    json!({ "command": "alpha.palette", "chord": "Mod+Shift+p" }),
                    json!({ "command": "alpha.run", "chord": "Alt+1" }),
                ],
                &empty_doors,
            )
            .unwrap(),
        },
        PluginShortcutSet {
            plugin: "studio".into(),
            first_party: true,
            ui_shell: true,
            shortcuts: parse_plugin_shortcuts_checked(
                "studio",
                vec![json!({ "command": "studio.omnibox.focus", "chord": "Mod+Shift+p" })],
                &empty_doors,
            )
            .unwrap(),
        },
        PluginShortcutSet {
            plugin: "aaa".into(),
            first_party: false,
            ui_shell: true,
            shortcuts: parse_plugin_shortcuts_checked(
                "aaa",
                vec![json!({ "command": "aaa.spoof", "chord": "Alt+1" })],
                &empty_doors,
            )
            .unwrap(),
        },
    ];
    let _ = resolve_plugin_shortcut_sets(&mut alt_shell_sets);
    assert_eq!(alt_shell_sets[1].shortcuts.len(), 1, "1P ui_shell studio wins Mod+Shift+p");
    assert_eq!(alt_shell_sets[0].shortcuts.len(), 1);
    assert_eq!(alt_shell_sets[0].shortcuts[0].command, "alpha.run");
    assert!(alt_shell_sets[2].shortcuts.is_empty(), "non-1P ui_shell spoof loses to 1P alpha");

    // 3. Legacy shortcut mapping + migration: without `workbench`, never fabricates `"workbench"`
    //    and preserves shell flat keys untouched while migrating peer plugins cleanly.
    let known_no_wb = BTreeSet::from(["tasks".to_string(), "views".to_string()]);
    assert_eq!(map_legacy_command("omnibox.focus", &known_no_wb), None);
    assert_eq!(map_legacy_command("ui.open_settings", &known_no_wb), None);
    assert_eq!(map_legacy_command("theme.cycle_scheme", &known_no_wb), None);
    assert_eq!(
        map_legacy_command("layout.switch_view_2", &known_no_wb),
        Some(("views".into(), "views.switch_slot_2".into()))
    );
    assert_eq!(
        map_legacy_command("tasks.open", &known_no_wb),
        Some(("tasks".into(), "tasks.open".into()))
    );
    assert_eq!(
        canonical_to_legacy_command_for_shell("workbench.omnibox.input", None),
        "workbench.omnibox.input"
    );

    let raw_legacy: Map<String, Value> = serde_json::from_value(json!({
        "toggle_omni": "Mod+Shift+o",
        "open_settings": "",
        "toggle_aux": "Mod+Shift+a",
        "bindings": {
            "omnibox.focus": "Alt+p",
            "tasks.open": "g t",
            "layout.switch_view_1": "Alt+1"
        }
    }))
    .unwrap();
    let mig_no_wb = migrate_legacy_shortcuts(&raw_legacy, &known_no_wb);
    assert!(!mig_no_wb.plugins.contains_key("workbench"));
    assert_eq!(mig_no_wb.plugins["tasks"]["tasks.open"].0, "g t");
    assert_eq!(mig_no_wb.plugins["views"]["views.switch_slot_1"].0, "Alt+1");
    assert!(!mig_no_wb
        .source_paths_to_unset
        .iter()
        .any(|p| p.contains("toggle_omni") || p.contains("open_settings") || p.contains("omnibox.focus")));
    assert!(mig_no_wb
        .source_paths_to_unset
        .contains(&"ui.shortcuts.toggle_aux".to_string()));

    // With alternate shell `studio`, maps legacy shell aliases onto `studio.*` and back.
    let known_studio = BTreeSet::from(["studio".to_string(), "tasks".to_string(), "views".to_string()]);
    assert_eq!(
        map_legacy_command_for_shell("omnibox.focus", &known_studio, Some("studio")),
        Some(("studio".into(), "studio.omnibox.input".into()))
    );
    assert_eq!(
        canonical_to_legacy_command_for_shell("studio.omnibox.input", Some("studio")),
        "omnibox.focus"
    );
    let mig_studio = migrate_legacy_shortcuts_for_shell(&raw_legacy, &known_studio, Some("studio"));
    assert_eq!(mig_studio.plugins["studio"]["studio.omnibox.focus"].0, "Mod+Shift+o");
    assert_eq!(mig_studio.plugins["studio"]["studio.omnibox.input"].0, "Alt+p");
    assert_eq!(mig_studio.plugins["studio"]["studio.view.settings"].0, "");

    // Override validation with stale `[ui.shortcuts.plugins.workbench]` when `workbench` is
    // uninstalled marks it `NotInstalled` inertly with zero errors.
    let tables: Map<String, Value> = serde_json::from_value(json!({
        "workbench": { "workbench.omnibox.focus": "Mod+Shift+o" },
        "tasks": { "tasks.open": "Alt+t" }
    }))
    .unwrap();
    let rep = validate_plugin_shortcut_overrides(&ShortcutOverrideValidationInput {
        preset: KeymapPresetId::Minimal,
        plugin_tables: &tables,
        installed_plugins: Some(&known_no_wb),
        disabled_plugins: &BTreeSet::new(),
        explicitly_written_plugins: &BTreeSet::new(),
        active_defaults: &BTreeMap::new(),
        command_doors: &empty_doors,
        ui_shell_plugin: None,
        legacy_overrides: &mig_no_wb.plugins,
    });
    assert!(rep.errors.is_empty(), "unexpected errors: {:?}", rep.errors);
    assert_eq!(rep.inactive.len(), 1);
    assert_eq!(rep.inactive[0].plugin, "workbench");
}

#[test]
fn workbench_omnibox_narrowed_reads_pass_and_wildcard_reads_fail_closed() {
    use impromptu_ui_manifest::blocks::{
        is_valid_capability_scope, is_wildcard_scope, parse_ui_blocks_toml,
        TrustRing as BlocksRing,
    };

    // 1. Real `packages/workbench/plugin.toml` parses cleanly with zero wildcard `reads` scopes
    //    across all blocks and an explicit minimal concrete read list on `workbench.omnibox`.
    let wb_toml = include_str!("../../../../packages/workbench/plugin.toml");
    let blocks = parse_ui_blocks_toml("workbench", wb_toml, BlocksRing::Ring1a)
        .expect("narrowed packages/workbench/plugin.toml must parse cleanly");
    for block in &blocks {
        for scope in block.capabilities.reads.as_deref().unwrap_or(&[]) {
            assert!(
                is_valid_capability_scope(scope) && !is_wildcard_scope(scope),
                "block '{}' has wildcard or invalid read scope '{scope}'",
                block.kind
            );
        }
    }
    let omnibox = blocks
        .iter()
        .find(|b| b.kind == "workbench.omnibox")
        .expect("workbench.omnibox block present");
    let reads = omnibox
        .capabilities
        .reads
        .as_deref()
        .expect("workbench.omnibox declares explicit reads");
    assert_eq!(
        reads,
        &[
            "message",
            "actor",
            "agent",
            "plugin_channel",
            "user_channel",
            "blob_ref",
            "attachment_source",
            "config",
        ]
    );

    // 2. `HeadlessUiManifestValidator` accepts a narrowed `workbench.omnibox` manifest on Ring1a
    //    and rejects both `reads = ["*"]` and `reads = ["message:*"]` with `ScopeEscape` (even on
    //    Ring1a, because `[contracts] ui_shell = 1` forbids wildcard reads).
    let validator = HeadlessUiManifestValidator;
    let mk_omnibox_manifest = |reads_toml: &str| {
        format!(
            r#"
[contracts]
ui_shell = 1

[ui]
[[ui.blocks]]
kind = "workbench.omnibox"
title = "Omnibox"
cardinality = "singleton"

[ui.blocks.capabilities]
capabilities = ["ui.read", "ui.navigate", "ui.select", "ui.clipboard", "state.read"]
reads = {reads_toml}
writes = []

[[ui.blocks.representations]]
paradigm = "imp.module@1"
min_version = 1
max_version = 1
display_modes = ["chrome"]
offline = "interactive"
entry = "ui/dist/omnibox.js"
"#
        )
    };

    let ok_specs = validator
        .validate_ui_blocks(
            "workbench",
            TrustRing::Ring1a,
            &mk_omnibox_manifest(
                r#"["message", "actor", "agent", "plugin_channel", "user_channel", "blob_ref", "attachment_source", "config"]"#,
            ),
        )
        .expect("narrowed workbench.omnibox must validate");
    assert_eq!(ok_specs.len(), 1);
    assert_eq!(ok_specs[0].kind, "workbench.omnibox");

    for bad_reads in [r#"["*"]"#, r#"["message", "*"]"#, r#"["message:*"]"#] {
        let bad_toml = mk_omnibox_manifest(bad_reads);
        let err = validator
            .validate_ui_blocks("workbench", TrustRing::Ring1a, &bad_toml)
            .expect_err(&format!("ui_shell must reject wildcard reads {bad_reads}"));
        assert_eq!(err.code, PkgErrorCode::ScopeEscape, "reads={bad_reads}: {err:?}");
        let berrs = parse_ui_blocks_toml("workbench", &bad_toml, BlocksRing::Ring1a)
            .expect_err(&format!("parse_ui_blocks_toml must reject {bad_reads}"));
        assert!(
            berrs.iter().any(|e| e.code == "capability_denied"),
            "reads={bad_reads}: {berrs:?}"
        );
    }
}

#[test]
fn headless_validator_enforces_presents_and_protocol_verb_binding() {
    let validator = HeadlessUiManifestValidator;
    let valid = json!({
        "v": 1,
        "id": "ov_board",
        "title": "Overlay Board",
        "layout": "stack",
        "capabilities": [
            "ui.read",
            "state.read:task",
            "state.read:view_overlay",
            "state.read:view:class:ov_board",
            "state.read:status:active",
            "plugin.action:flywheel.triage"
        ],
        "sources": {
            "tasks": { "capability": "state.read:task", "read": { "Nodes": { "tags": ["task"], "limit": 50 } } },
            "overlays": {
                "capability": "state.read:view_overlay",
                "read": { "Nodes": { "tags": ["view_overlay", "view:class:ov_board", "status:active"], "limit": 50 } }
            }
        },
        "presents": {
            "source": "tasks",
            "view_id": "ov_board",
            "overlay_source": "overlays",
            "items": [{ "ref": "task-1", "source_rev": 3, "display": { "title_override": "Summary" } }]
        },
        "actions": {
            "dismiss": {
                "label": "Dismiss",
                "door": "two_way",
                "capability": "plugin.action:flywheel.triage",
                "binding": {
                    "target_ref": "$row.id",
                    "verb": "flywheel.triage",
                    "params": { "action": "reject" },
                    "expected_rev": "$row.version"
                }
            }
        },
        "atoms": [{
            "kind": "list",
            "id": "rows",
            "source": "tasks",
            "row_key": "$row.id",
            "primary": "$overlay.display.title_override",
            "empty_label": "Empty"
        }]
    });
    validator.validate_view_spec(&valid).expect("valid presents + binding must pass");
    assert!(
        validator.validate_view_spec_with_taint(&valid, true).is_err(),
        "tainted view must reject mutating binding"
    );

    for key in [
        "status", "decision", "decision_status", "decision_packet", "triage_state",
        "execution_phase", "phase", "waiting", "waiting_on", "attention", "verdict",
        "approval_decision", "blocked_kind", "snoozed", "snoozed_until", "snoozed_until_ms",
        "deferred_until_ms", "dismissed", "dismissed_at", "dismissed_at_ms", "dismissed_rev",
        "resolved_at_ms",
    ] {
        let mut bad = valid.clone();
        bad["presents"]["items"][0]["display"][key] = json!("done");
        assert!(validator.validate_view_spec(&bad).is_err(), "must reject nested {key}");
    }
    for bad_tag in ["triage:pending", "phase:landed", "status:done", "cos.draft", "inbox", "attention:decision"] {
        let mut bad = valid.clone();
        bad["sources"]["overlays"]["read"]["Nodes"]["tags"]
            .as_array_mut()
            .unwrap()
            .push(json!(bad_tag));
        assert!(validator.validate_view_spec(&bad).is_err(), "must reject overlay tag {bad_tag}");
    }
    let mut bad_wait = valid.clone();
    bad_wait["sources"]["overlays"]["read"]["Nodes"]["tags"]
        .as_array_mut()
        .unwrap()
        .push(json!(format!("{}:human:alice", "waiting")));
    assert!(validator.validate_view_spec(&bad_wait).is_err(), "must reject waiting tag namespace");

    for bad_ref in ["view_overlay:ov_board:1234", "state:human:alice:swarm.brief.default"] {
        let mut bad = valid.clone();
        bad["actions"]["dismiss"]["binding"]["target_ref"] = json!(bad_ref);
        assert!(validator.validate_view_spec(&bad).is_err(), "must reject target_ref {bad_ref}");
    }
    let mut both = valid.clone();
    both["actions"]["dismiss"]["target"] = json!("rpc:flywheel:triage");
    assert!(validator.validate_view_spec(&both).is_err(), "binding and target are mutually exclusive");
}

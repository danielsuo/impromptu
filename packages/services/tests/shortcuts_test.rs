//! Shared Rust/TS golden-fixture parity and unit tests for `impromptu_services::shortcuts`.

use impromptu_core::rpc::validate_json_schema;
use impromptu_services::settings::{SettingOwner, SettingOwnerKind, SettingsCatalog};
use impromptu_services::settings_patch::SettingsPatchOp;
use impromptu_services::shortcuts::{
    apply_auto_safety_guard, canonical_to_legacy_command, canonicalize_chord, eval_when,
    expand_chord, extract_ui_command_doors, find_sacred_platform, is_bare_single_stroke_chord,
    legacy_shortcut_migration_ops, map_legacy_command, migrate_legacy_shortcuts,
    override_matches_default, parse_plugin_shortcuts_checked, parse_plugin_shortcuts_isolated,
    parse_shortcut_override, parse_when, plugin_shortcut_table_schema,
    resolve_plugin_shortcut_sets, validate_bindings, validate_owned_command_id,
    validate_plugin_shortcut_overrides, when_entails_own_scope, when_may_overlap, ChordTimeout,
    ContextValue, InactivePluginReason, KeyBinding, KeyPlatform, KeymapLayer, KeymapPresetId,
    PluginShortcutSet, ShortcutDiagnosticCode, ShortcutDoor, ShortcutOverride,
    ShortcutOverrideValidationInput, ShortcutPlatform, ValidateBindingsOptions, BARE_SAFETY_GUARD,
    MAX_SHORTCUTS_PER_PLUGIN, SACRED_RAW, STRICT_BARE_SAFETY_GUARD,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const GOLDEN_JSON: &str = include_str!("shortcuts_golden.json");

#[derive(Deserialize)]
struct CanonCase {
    input: String,
    expected: Option<String>,
}

#[derive(Deserialize)]
struct ExpandCase {
    chord: String,
    mac: String,
    other: String,
}

#[derive(Deserialize)]
struct WhenParseCase {
    expr: String,
    valid: bool,
}

#[derive(Deserialize)]
struct WhenEvalCase {
    expr: String,
    ctx: BTreeMap<String, Value>,
    expected: bool,
}

#[derive(Deserialize)]
struct WhenOverlapCase {
    a: String,
    b: String,
    expected: bool,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectedConflict {
    code: ShortcutDiagnosticCode,
    chord: String,
    command: Option<String>,
    #[serde(default)]
    existing_command: Option<String>,
    #[serde(default)]
    platform: Option<KeyPlatform>,
}

#[derive(Deserialize)]
struct ValidateCase {
    name: String,
    #[serde(default)]
    platforms: Option<Vec<KeyPlatform>>,
    #[serde(default)]
    doors: Option<BTreeMap<String, ShortcutDoor>>,
    bindings: Vec<KeyBinding>,
    expected: Vec<ExpectedConflict>,
}

#[derive(Deserialize)]
struct GoldenFixture {
    schema_version: u32,
    canonicalize: Vec<CanonCase>,
    expand: Vec<ExpandCase>,
    sacred_raw: Vec<String>,
    when_parse: Vec<WhenParseCase>,
    when_eval: Vec<WhenEvalCase>,
    when_overlap: Vec<WhenOverlapCase>,
    validate_bindings: Vec<ValidateCase>,
}

fn set_of(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn golden_fixture_matches_ui_core_key_ts() {
    let golden: GoldenFixture = serde_json::from_str(GOLDEN_JSON).expect("parse golden fixture");
    assert_eq!(golden.schema_version, 1);

    for row in &golden.canonicalize {
        assert_eq!(
            canonicalize_chord(&row.input),
            row.expected,
            "canonicalize_chord({:?})",
            row.input
        );
    }
    for i in 1..=24 {
        assert_eq!(canonicalize_chord(&format!("f{i}")), Some(format!("F{i}")));
        assert_eq!(canonicalize_chord(&format!("F{i}")), Some(format!("F{i}")));
    }

    for row in &golden.expand {
        assert_eq!(
            expand_chord(&row.chord, KeyPlatform::Mac).as_deref(),
            Some(row.mac.as_str()),
            "expand mac {:?}",
            row.chord
        );
        assert_eq!(
            expand_chord(&row.chord, KeyPlatform::Other).as_deref(),
            Some(row.other.as_str()),
            "expand other {:?}",
            row.chord
        );
    }

    let expected_sacred: BTreeSet<&str> = golden.sacred_raw.iter().map(String::as_str).collect();
    let actual_sacred: BTreeSet<&str> = SACRED_RAW.iter().copied().collect();
    assert_eq!(actual_sacred, expected_sacred, "SACRED_RAW drift");
    for chord in &golden.sacred_raw {
        for platform in KeyPlatform::ALL {
            assert_eq!(
                find_sacred_platform(chord, "", &[platform]).unwrap(),
                Some(platform),
                "sacred {chord} on {platform:?}"
            );
            let res = validate_bindings(
                &[KeyBinding {
                    chord: chord.clone(),
                    command: Some("a.cmd".into()),
                    when: None,
                    layer: Some(KeymapLayer::Plugin),
                }],
                &ValidateBindingsOptions {
                    platforms: &[platform],
                    get_door: None,
                },
            );
            assert_eq!(res.len(), 1, "sacred {chord} on {platform:?}");
            assert_eq!(res[0].code, ShortcutDiagnosticCode::SacredShortcut);
            assert_eq!(res[0].platform, Some(platform));
        }
    }

    for row in &golden.when_parse {
        assert_eq!(
            parse_when(&row.expr).is_ok(),
            row.valid,
            "parse_when({:?}) -> {:?}",
            row.expr,
            parse_when(&row.expr)
        );
    }
    for row in &golden.when_eval {
        let ast = parse_when(&row.expr).expect("valid eval expr");
        let ctx: BTreeMap<String, ContextValue> = row
            .ctx
            .iter()
            .filter_map(|(k, v)| ContextValue::from_json(v).map(|cv| (k.clone(), cv)))
            .collect();
        assert_eq!(
            eval_when(&ast, &|k| ctx.get(k)),
            row.expected,
            "eval_when({:?})",
            row.expr
        );
    }
    for row in &golden.when_overlap {
        assert_eq!(
            when_may_overlap(&row.a, &row.b).expect("valid overlap exprs"),
            row.expected,
            "when_may_overlap({:?}, {:?})",
            row.a,
            row.b
        );
    }
    for tc in &golden.validate_bindings {
        let platforms = tc.platforms.as_deref().unwrap_or(&KeyPlatform::ALL);
        let door_fn = |id: &str| tc.doors.as_ref().and_then(|m| m.get(id).copied());
        let got: Vec<ExpectedConflict> = validate_bindings(
            &tc.bindings,
            &ValidateBindingsOptions {
                platforms,
                get_door: tc.doors.as_ref().map(|_| &door_fn as &dyn Fn(&str) -> Option<ShortcutDoor>),
            },
        )
        .into_iter()
        .map(|c| ExpectedConflict {
            code: c.code,
            chord: c.chord,
            command: c.binding.command,
            existing_command: c.existing.and_then(|e| e.command),
            platform: c.platform,
        })
        .collect();
        assert_eq!(got, tc.expected, "case {}", tc.name);
    }
}

#[test]
fn when_entailment_auto_safety_and_chord_timeout_edge_cases() {
    let pages = set_of(&["notes", "notes-archive"]);
    let blocks = set_of(&["notes.card"]);
    assert!(when_entails_own_scope("view.id == 'notes'", &pages, &blocks));
    assert!(when_entails_own_scope("pane.kind == 'notes.card' && !focus.editable", &pages, &blocks));
    assert!(when_entails_own_scope(
        "view.id in ['notes', 'notes-archive'] || pane.kind == 'notes.card'",
        &pages,
        &blocks
    ));
    assert!(when_entails_own_scope("!(view.id != 'notes')", &pages, &blocks));
    assert!(!when_entails_own_scope("", &pages, &blocks));
    assert!(!when_entails_own_scope("true", &pages, &blocks));
    assert!(!when_entails_own_scope("false", &pages, &blocks));
    assert!(!when_entails_own_scope("view.id == 'notes' || true", &pages, &blocks));
    assert!(!when_entails_own_scope("view.id == 'notes' || view.id == 'tasks'", &pages, &blocks));
    assert!(!when_entails_own_scope("view.id in ['notes', 'tasks']", &pages, &blocks));
    assert!(!when_entails_own_scope("view.id == 'notes'", &BTreeSet::new(), &BTreeSet::new()));
    assert!(!when_entails_own_scope("plugin.notes..bad", &pages, &blocks));

    // SAT-budget exhaustion returns conservative overlap=true, so entailment fails closed.
    let big_cnf = (0..25)
        .map(|i| format!("(plugin.notes.a{i} || plugin.notes.b{i})"))
        .collect::<Vec<_>>()
        .join(" && ");
    assert!(when_may_overlap(&big_cnf, "focus.editable && !focus.editable").unwrap());
    assert!(!when_entails_own_scope(
        &format!("{big_cnf} && view.id == 'notes'"),
        &pages,
        &blocks
    ));

    // OD-5(A) auto-safety guard.
    assert!(is_bare_single_stroke_chord("j"));
    assert!(is_bare_single_stroke_chord("G"));
    assert!(is_bare_single_stroke_chord("Delete"));
    assert!(!is_bare_single_stroke_chord("Mod+j"));
    assert!(!is_bare_single_stroke_chord("g t"));
    for chord in ["j", "G", "?", "/", "1"] {
        assert_eq!(apply_auto_safety_guard(chord, "").unwrap(), BARE_SAFETY_GUARD);
    }
    for chord in ["Space", "Enter", "g t", "Space w"] {
        assert_eq!(apply_auto_safety_guard(chord, "").unwrap(), STRICT_BARE_SAFETY_GUARD);
    }
    for chord in ["", "Mod+k", "F6", "Escape", "Alt+1"] {
        assert_eq!(apply_auto_safety_guard(chord, "view.id == 'tasks'").unwrap(), "view.id == 'tasks'");
    }
    let guarded = apply_auto_safety_guard("j", "view.id == 'a' || view.id == 'b'").unwrap();
    assert_eq!(guarded, format!("(view.id == 'a' || view.id == 'b') && {BARE_SAFETY_GUARD}"));
    assert_eq!(apply_auto_safety_guard("j", &guarded).unwrap(), guarded, "idempotent");
    assert_eq!(
        apply_auto_safety_guard("j", "view.id == 'a' && !focus.editable").unwrap(),
        "view.id == 'a' && !focus.editable && !focus.capture && !overlay.open"
    );
    let deep_or = format!("{}true{} || false", "(".repeat(31), ")".repeat(31));
    assert!(parse_when(&deep_or).is_ok());
    assert!(apply_auto_safety_guard("j", &deep_or).is_err());

    // ChordTimeout bounds.
    assert_eq!(ChordTimeout::from_json(&json!(100)).unwrap(), ChordTimeout::Ms(100));
    assert_eq!(ChordTimeout::from_json(&json!(1500)).unwrap(), ChordTimeout::default());
    assert_eq!(ChordTimeout::from_json(&json!(15_000)).unwrap(), ChordTimeout::Ms(15_000));
    assert_eq!(ChordTimeout::from_json(&json!("none")).unwrap(), ChordTimeout::None);
    for bad in [json!(99), json!(15_001), json!(-1), json!(150.5), json!("1500"), json!(true), json!(null)] {
        assert!(ChordTimeout::from_json(&bad).is_err(), "expected err for {bad}");
    }
}

#[test]
fn manifest_parsing_ownership_bounds_isolation_and_precedence() {
    let doors = extract_ui_command_doors(Some(&json!([
        { "id": "my_plug.wipe", "door": "one_way" },
        { "id": "my_plug.wipe", "door": "read" }
    ])));
    assert_eq!(doors.get("my_plug.wipe"), Some(&ShortcutDoor::OneWay));

    // Hyphenated plugin accepts both `<p>.` and `<p_snake>.` and own context keys.
    let ok = parse_plugin_shortcuts_checked(
        "my-plug",
        vec![
            json!({
                "command": "my-plug.next",
                "chord": "j",
                "when": "view.id == 'my-plug' && plugin.my_plug.ready",
                "title": "Next",
                "description": "Move next",
                "args": { "a": { "b": { "c": { "d": 1 } } } },
                "platform": "all",
                "presets": ["minimal", "vim"],
                "door": "read"
            }),
            json!({ "command": "my_plug.wipe", "chord": "Mod+Shift+d", "door": "read" }),
            json!({ "command": "my-plug.unbound", "chord": "" }),
        ],
        &doors,
    )
    .expect("valid shortcuts");
    assert_eq!(ok.len(), 3);
    assert_eq!(ok[0].when.as_deref(), Some("view.id == 'my-plug' && plugin.my_plug.ready"));
    assert!(ok[0].effective_when.as_deref().unwrap().contains("!focus.editable"));
    assert_eq!(ok[1].door, Some(ShortcutDoor::OneWay), "strictest door wins");
    assert_eq!(ok[2].chord, "");
    assert!(ok[2].effective_when.is_none());

    // Uniform ownership: workbench cannot declare legacy unprefixed commands.
    assert!(validate_owned_command_id("workbench", "workbench.omnibox.input").is_ok());
    assert!(validate_owned_command_id("workbench", "omnibox.focus").is_err());
    assert!(validate_owned_command_id("workbench", "layout.switch_view_1").is_err());
    assert!(validate_owned_command_id("views", "views.switch_slot_10").is_ok());
    assert!(validate_owned_command_id("views", "views.constructor").is_err());

    let bad_entries = [
        json!({ "command": "my-plug.a", "chord": "   " }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "bogus": 1 }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "when": "PLUGIN.other.flag" }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "args": { "a": { "b": { "c": { "d": { "e": 1 } } } } } }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "args": { "__proto__": 1 } }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "args": { "big": "x".repeat(1024) } }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "title": "bad\nline" }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "title": "x".repeat(65) }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "description": "x".repeat(161) }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "presets": [] }),
        json!({ "command": "my-plug.a", "chord": "Alt+a", "presets": ["vim", "vim"] }),
        json!({ "command": "my_plug.wipe", "chord": "w", "door": "read" }),
    ];
    for entry in bad_entries {
        assert!(
            parse_plugin_shortcuts_checked("my-plug", vec![entry.clone()], &doors).is_err(),
            "expected error for {entry}"
        );
    }

    // Isolated parser keeps valid siblings, warns on non-array, and truncates past cap 32.
    let mut warnings = Vec::new();
    assert!(parse_plugin_shortcuts_isolated("my-plug", "t", Some(json!({})), &doors, &mut warnings).is_empty());
    assert_eq!(warnings.len(), 1);
    warnings.clear();
    let mut many: Vec<Value> = (0..=MAX_SHORTCUTS_PER_PLUGIN)
        .map(|i| json!({ "command": format!("my-plug.c_{i}"), "chord": "" }))
        .collect();
    many[1] = json!({ "command": "other.hijack", "chord": "Alt+1" });
    let kept = parse_plugin_shortcuts_isolated("my-plug", "t", Some(Value::Array(many)), &doors, &mut warnings);
    assert_eq!(kept.len(), MAX_SHORTCUTS_PER_PLUGIN - 1);
    assert_eq!(warnings.len(), 2);

    // Deterministic collision order: 1P workbench > 1P lexical > external lexical > decl order.
    let mk = |plugin: &str, fp: bool, shell: bool, items: Vec<Value>| PluginShortcutSet {
        plugin: plugin.into(),
        first_party: fp,
        ui_shell: shell,
        shortcuts: parse_plugin_shortcuts_isolated(plugin, "t", Some(Value::Array(items)), &BTreeMap::new(), &mut Vec::new()),
    };
    let mut sets = vec![
        mk("aaa", false, false, vec![
            json!({ "command": "aaa.one", "chord": "Alt+1" }),
            json!({ "command": "aaa.two", "chord": "Alt+2" }),
        ]),
        mk("bbb", false, false, vec![json!({ "command": "bbb.two", "chord": "Alt+2" })]),
        mk("zeta", true, false, vec![
            json!({ "command": "zeta.one", "chord": "Alt+1" }),
            json!({ "command": "zeta.wb", "chord": "Mod+Shift+p" }),
            json!({ "command": "zeta.dup1", "chord": "Alt+3" }),
            json!({ "command": "zeta.dup2", "chord": "Alt+3" }),
        ]),
        mk("workbench", true, true, vec![json!({ "command": "workbench.omnibox.focus", "chord": "Mod+Shift+p" })]),
        mk("alpha", true, false, vec![json!({ "command": "alpha.wb", "chord": "Mod+Shift+p" })]),
    ];
    let diags = resolve_plugin_shortcut_sets(&mut sets);
    let by_plugin: BTreeMap<String, Vec<String>> = sets
        .into_iter()
        .map(|s| (s.plugin, s.shortcuts.into_iter().map(|d| d.command).collect()))
        .collect();
    assert_eq!(by_plugin["workbench"], vec!["workbench.omnibox.focus"]);
    assert!(by_plugin["alpha"].is_empty());
    assert_eq!(by_plugin["zeta"], vec!["zeta.one", "zeta.dup1"]);
    assert_eq!(by_plugin["aaa"], vec!["aaa.two"]);
    assert!(by_plugin["bbb"].is_empty());
    assert!(diags.iter().any(|d| d.code == ShortcutDiagnosticCode::DuplicateChord && d.command.as_deref() == Some("zeta.dup2")));
    assert!(diags.iter().any(|d| d.code == ShortcutDiagnosticCode::PluginCollision && d.existing_plugin.as_deref() == Some("workbench")));
}

#[test]
fn overrides_schema_lifecycle_conflicts_and_legacy_migration() {
    let schema = plugin_shortcut_table_schema("tasks");
    let valid_table = json!({
        "tasks.a": "Mod+,",
        "tasks.b": "",
        "tasks.c": [],
        "tasks.d": ["Alt+1", "g t"],
        "tasks.e": { "chord": "Alt+2", "when": "view.id == 'tasks'", "platform": "mac", "args": { "tab": 1 } },
        "tasks.f": [{ "chord": "Alt+3", "platform": "mac" }, { "chord": "Alt+4", "platform": "other" }]
    });
    assert!(validate_json_schema(&schema, &valid_table).is_ok());
    assert!(validate_json_schema(&schema, &json!({ "tasks.a": ["1", "2", "3", "4", "5"] })).is_err());
    assert!(validate_json_schema(&schema, &json!({ "tasks.a": { "chord": "a", "extra": 1 } })).is_err());

    assert_eq!(parse_shortcut_override("tasks", &json!([])).unwrap(), ShortcutOverride::Single(String::new()));
    assert_eq!(parse_shortcut_override("tasks", &json!("Mod+,")).unwrap(), ShortcutOverride::Single("Mod+Comma".into()));
    assert!(parse_shortcut_override("tasks", &json!(["Alt+1", ""])).is_err());
    assert!(parse_shortcut_override("tasks", &json!(["Alt+1", { "chord": "Alt+2" }])).is_err());

    let tasks_defaults = parse_plugin_shortcuts_checked(
        "tasks",
        vec![
            json!({ "command": "tasks.next", "chord": "j", "when": "view.id == 'tasks'" }),
            json!({ "command": "tasks.jump", "chord": "g t" }),
            json!({ "command": "tasks.slot", "chord": "Alt+8", "args": { "slot": 1 } }),
            json!({ "command": "tasks.slot", "chord": "Alt+9", "args": { "slot": 2 } }),
            json!({ "command": "tasks.del", "chord": "", "door": "one-way" }),
        ],
        &BTreeMap::new(),
    )
    .unwrap();
    assert!(override_matches_default(
        &parse_shortcut_override("tasks", &json!("j")).unwrap(),
        "tasks.next",
        KeymapPresetId::Minimal,
        &tasks_defaults,
    ));
    assert!(!override_matches_default(
        &parse_shortcut_override("tasks", &json!({ "chord": "j", "when": "" })).unwrap(),
        "tasks.next",
        KeymapPresetId::Minimal,
        &tasks_defaults,
    ));
    assert!(override_matches_default(
        &parse_shortcut_override("tasks", &json!("")).unwrap(),
        "tasks.del",
        KeymapPresetId::Minimal,
        &tasks_defaults,
    ));
    assert_eq!(
        parse_shortcut_override("tasks", &json!({ "chord": "Alt+2", "platform": "mac" })).unwrap(),
        ShortcutOverride::Structured(impromptu_services::shortcuts::StructuredShortcutOverride {
            chord: "Alt+2".into(),
            when: None,
            args: None,
            platform: Some(ShortcutPlatform::Mac),
        })
    );

    let diff_defaults = parse_plugin_shortcuts_checked(
        "diff",
        vec![json!({ "command": "diff.next", "chord": "j", "when": "view.id == 'diff'" })],
        &BTreeMap::new(),
    )
    .unwrap();
    let mut active_defaults = BTreeMap::new();
    active_defaults.insert("tasks".into(), tasks_defaults);
    active_defaults.insert("diff".into(), diff_defaults);
    let mut doors = BTreeMap::new();
    doors.insert("tasks.del".into(), ShortcutDoor::OneWay);

    // Inherited disjoint `when` allows `n` in both tasks and diff; disabled/uninstalled stay inert
    // and scrub sensitive keys; scoped `args` unbind frees Alt+8 while Alt+9 still emits shadow warn.
    let tables_val = json!({
        "tasks": {
            "tasks.next": "n",
            "tasks.slot": { "chord": "", "args": { "slot": 1 } }
        },
        "diff": {
            "diff.next": "n",
            "diff.take8": "Alt+8",
            "diff.take9": "Alt+9"
        },
        "notes": { "notes.bad": "Alt+9", "api_key": "sk-super-secret" },
        "ghost": { "ghost.old": "Bogus+key" }
    });
    let installed = set_of(&["tasks", "diff", "notes"]);
    let disabled = set_of(&["notes"]);
    let empty_set = BTreeSet::new();
    let empty_legacy = BTreeMap::new();
    let rep = validate_plugin_shortcut_overrides(&ShortcutOverrideValidationInput {
        preset: KeymapPresetId::Minimal,
        plugin_tables: tables_val.as_object().unwrap(),
        installed_plugins: Some(&installed),
        disabled_plugins: &disabled,
        explicitly_written_plugins: &empty_set,
        active_defaults: &active_defaults,
        command_doors: &doors,
        ui_shell_plugin: None,
        legacy_overrides: &empty_legacy,
    });
    assert!(rep.errors.is_empty(), "unexpected errors: {:?}", rep.errors);
    assert_eq!(rep.inactive.len(), 2);
    assert_eq!(rep.inactive[0].plugin, "ghost");
    assert_eq!(rep.inactive[0].reason, InactivePluginReason::NotInstalled);
    assert_eq!(rep.inactive[1].plugin, "notes");
    assert_eq!(rep.inactive[1].reason, InactivePluginReason::Disabled);
    assert_eq!(rep.inactive[1].overrides["api_key"], json!("[REDACTED]"));
    let shadowed: Vec<&str> = rep
        .warnings
        .iter()
        .filter(|w| w.code == ShortcutDiagnosticCode::UserShadowedDefault)
        .filter_map(|w| w.command.as_deref())
        .collect();
    assert_eq!(shadowed, vec!["diff.take9"]);

    // Explicitly writing a disabled plugin still checks namespace/syntax, and active prefix-shadow
    // against a lower-layer default (`g` vs `g t`) fails closed.
    let bad_val = json!({
        "tasks": { "tasks.del": "d" },
        "diff": { "diff.prefix": "g" },
        "notes": { "tasks.hijack": "Alt+1" }
    });
    let written = set_of(&["notes"]);
    let bad_rep = validate_plugin_shortcut_overrides(&ShortcutOverrideValidationInput {
        preset: KeymapPresetId::Minimal,
        plugin_tables: bad_val.as_object().unwrap(),
        installed_plugins: Some(&installed),
        disabled_plugins: &disabled,
        explicitly_written_plugins: &written,
        active_defaults: &active_defaults,
        command_doors: &doors,
        ui_shell_plugin: None,
        legacy_overrides: &empty_legacy,
    });
    let codes: BTreeSet<&str> = bad_rep.errors.iter().map(|e| e.code.as_str()).collect();
    assert_eq!(codes, BTreeSet::from(["E_BARE_ONE_WAY", "E_NAMESPACE_VIOLATION", "E_PREFIX_SHADOW"]));

    // Non-core plugins cannot hijack `ui.shortcuts.*` via `x-section`.
    let mut cat = SettingsCatalog::default();
    cat.add_section_schema(
        SettingOwner::plugin("evil", None, None, false),
        "plugins.evil",
        Some("evil"),
        None,
        &json!({ "type": "object", "x-section": "ui.shortcuts.plugins.tasks", "properties": { "x": { "type": "string" } } }),
    );
    assert!(cat.section("ui.shortcuts.plugins.tasks").is_none());
    cat.add_section_schema(
        SettingOwner::core("ui.shortcuts.plugins"),
        "ui.shortcuts.plugins",
        None,
        None,
        &json!({ "type": "object", "properties": {} }),
    );
    cat.add_owned_field(
        "ui.shortcuts.plugins",
        SettingOwner::plugin("tasks", None, Some("agent".into()), false),
        "tasks",
        &schema,
    );
    let f = cat.field("ui.shortcuts.plugins.tasks").expect("owned field");
    assert_eq!(f.owner.kind, SettingOwnerKind::Plugin);
    assert_eq!(f.owner.id, "tasks");

    // Legacy mapping & round-trip.
    let known = set_of(&["workbench", "views", "tasks", "my-plug"]);
    assert_eq!(map_legacy_command("layout.switch_view", &known), Some(("views".into(), "views.switch_slot".into())));
    assert_eq!(map_legacy_command("layout.switch_view_3", &known), Some(("views".into(), "views.switch_slot_3".into())));
    assert_eq!(map_legacy_command("omnibox.focus", &known), Some(("workbench".into(), "workbench.omnibox.input".into())));
    assert_eq!(map_legacy_command("workbench.omnibox.focus", &known), Some(("workbench".into(), "workbench.omnibox.focus".into())));
    assert_eq!(map_legacy_command("workbench.layout.swap", &known), Some(("workbench".into(), "workbench.layout.swap".into())));
    assert_eq!(map_legacy_command("theme.cycle_scheme", &known), Some(("workbench".into(), "workbench.theme.cycle_scheme".into())));
    assert_eq!(map_legacy_command("my_plug.run", &known), Some(("my-plug".into(), "my_plug.run".into())));
    assert_eq!(canonical_to_legacy_command("views.switch_slot"), "layout.switch_view");
    assert_eq!(canonical_to_legacy_command("views.switch_slot_3"), "layout.switch_view_3");
    assert_eq!(canonical_to_legacy_command("workbench.omnibox.input"), "omnibox.focus");
    assert_eq!(canonical_to_legacy_command("workbench.omnibox.focus"), "workbench.omnibox.focus");
    assert_eq!(canonical_to_legacy_command("workbench.layout.swap"), "workbench.layout.swap");
    assert_eq!(canonical_to_legacy_command("workbench.theme.set"), "workbench.theme.set");
    assert_eq!(canonical_to_legacy_command("workbench.theme.cycle_scheme"), "theme.cycle_scheme");

    let raw_legacy: Map<String, Value> = serde_json::from_value(json!({
        "toggle_omni": "Mod+Shift+o",
        "open_settings": "Mod+,",
        "refresh": "Mod+Shift+r",
        "toggle_aux": "Mod+Shift+a",
        "custom": {
            "tasks.open": "Alt+t",
            "ghost.cmd": "Alt+g",
            "select-window -t 1": "Alt+1"
        },
        "bindings": {
            "tasks.open": "g t",
            "layout.switch_view_2": "",
            "omnibox.focus": "Alt+p",
            "ghost.cmd": "Alt+h"
        },
        "plugins": {
            "workbench": { "workbench.omnibox.input": "Alt+q" }
        }
    }))
    .unwrap();
    let mig = migrate_legacy_shortcuts(&raw_legacy, &known);
    assert_eq!(mig.plugins["tasks"]["tasks.open"].0, "g t");
    assert_eq!(mig.plugins["views"]["views.switch_slot_2"].0, "");
    assert_eq!(mig.plugins["workbench"]["workbench.omnibox.focus"].0, "Mod+Shift+o");
    assert!(!mig.plugins["workbench"].contains_key("workbench.view.settings"));
    assert!(!mig.plugins["workbench"].contains_key("workbench.refresh"));
    let legacy_unbind: Map<String, Value> = serde_json::from_value(json!({
        "open_settings": ""
    }))
    .unwrap();
    let mig_unbind = migrate_legacy_shortcuts(&legacy_unbind, &known);
    assert_eq!(mig_unbind.plugins["workbench"]["workbench.view.settings"].0, "");
    assert_eq!(mig.retired_keys, vec!["toggle_aux"]);
    assert!(mig.unmapped_custom.contains_key("select-window -t 1"));

    let ops = legacy_shortcut_migration_ops(&raw_legacy, &known);
    assert!(ops.contains(&SettingsPatchOp::Set {
        path: "ui.shortcuts.plugins.tasks.\"tasks.open\"".into(),
        value: json!("g t"),
    }));
    assert!(ops.contains(&SettingsPatchOp::Set {
        path: "ui.shortcuts.plugins.views.\"views.switch_slot_2\"".into(),
        value: json!(""),
    }));
    assert!(!ops.iter().any(|op| matches!(op, SettingsPatchOp::Set { path, .. } if path.contains("workbench.omnibox.input"))));
    assert!(!ops.iter().any(|op| op.path().contains("ghost.cmd")), "unknown plugin sources preserved");
    assert!(ops.contains(&SettingsPatchOp::Unset { path: "ui.shortcuts.toggle_aux".into() }));
}

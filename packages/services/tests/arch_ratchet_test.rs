use impromptu_services::contracts::{
    render_arch_text, run_arch_check, ArchCheckOptions, HealthMetric, HealthReport, HealthStatus,
    MetricDirection, HEALTH_REPORT_SCHEMA_VERSION,
};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn write(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, body).unwrap();
}

fn build_clean_fixture() -> TempDir {
    let dir = TempDir::new().unwrap();
    let r = dir.path();

    write(
        &r.join("Cargo.toml"),
        "[workspace]\nmembers = [\"core\", \"imp\", \"ui\", \"eval\", \"packages/alpha\", \"packages/beta\"]\n",
    );
    write(
        &r.join("ARCHITECTURE.md"),
        "# Architecture\n- `plugins/alpha/`\n- `plugins/beta/`\n",
    );
    write(
        &r.join("packages/README.md"),
        "# Plugins\n- `plugins/alpha/`\n- `plugins/beta/`\n",
    );
    write(
        &r.join("core/Cargo.toml"),
        "[package]\nname = \"impromptu_core\"\nversion = \"0.1.0\"\n[dependencies]\n",
    );
    write(&r.join("core/src/lib.rs"), "pub fn kernel() {}\n");

    write(
        &r.join("imp/Cargo.toml"),
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\nimpromptu_alpha = { path = \"../plugins/alpha\" }\nimpromptu_beta = { path = \"../plugins/beta\" }\n",
    );
    write(
        &r.join("imp/src/builtins.rs"),
        "//! 2 OSS plugins.\npub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[\"alpha\", \"beta\"];\npub fn register_builtin_plugins() {}\n",
    );

    write(
        &r.join("clients/web/Cargo.toml"),
        "[package]\nname = \"impromptu_ui\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\n",
    );
    write(&r.join("clients/web/src/lib.rs"), "pub fn ui() {}\n");

    write(
        &r.join("tools/eval/Cargo.toml"),
        "[package]\nname = \"impromptu_eval\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\n",
    );
    write(&r.join("tools/eval/src/lib.rs"), "pub fn eval() {}\n");

    for (name, tool, table, edge) in [
        ("alpha", "alpha_ping", "alpha_items", "alpha_rel"),
        ("beta", "beta_ping", "beta_items", "beta_rel"),
    ] {
        write(
            &r.join(format!("packages/{name}/Cargo.toml")),
            &format!(
                "[package]\nname = \"impromptu_{name}\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = {{ path = \"../../core\" }}\n"
            ),
        );
        write(
            &r.join(format!("packages/{name}/plugin.toml")),
            &format!(
                r#"name = "{name}"
rpc_version = 1
inproc_only = true
owns_edges = ["{edge}"]

[capabilities]
allow = ["{tool}"]
emit_allow = ["{name}.done"]
tables_allow = ["{table}"]

[[groups]]
name = "{name}"
tools = ["{tool}"]

[groups.config_schema]
type = "object"
x-section = "plugins.{name}"
"#
            ),
        );
        write(
            &r.join(format!("packages/{name}/src/lib.rs")),
            &format!(
                "pub fn {tool}() -> &'static str {{ \"{table}\" }}\npub fn edge() -> &'static str {{ \"{edge}\" }}\n"
            ),
        );
    }

    write(
        &r.join("tools/verify/arch_ratchet.toml"),
        r#"schema_version = 1

[metrics]
l2_sibling_dep_edges = 0
missing_manifests_or_unbundled = 0
empty_plugin_groups = 0
undeclared_or_colliding_tools = 0
edge_alias_and_unowned_seams = 0
cross_plugin_state_or_config_peeks = 0
missing_config_x_sections = 0
undeclared_orm_tables = 0
ui_manifest_drift = 0
dead_or_unmounted_surfaces = 0
ui_plugin_dep_count = 0
arch_doc_drift = 0
"#,
    );

    dir
}

fn check(root: &Path) -> HealthReport {
    run_arch_check(&ArchCheckOptions {
        root: root.to_path_buf(),
        check: true,
        stack: false,
        ratchet: None,
    })
    .unwrap()
}

fn metric(report: &HealthReport, id: &str) -> u64 {
    report
        .metrics
        .iter()
        .find(|m| m.id == id)
        .unwrap_or_else(|| panic!("missing {id}"))
        .value
}

#[test]
fn clean_fixture_passes_and_produces_deterministic_json() {
    let dir = build_clean_fixture();
    let r1 = check(dir.path());
    let r2 = check(dir.path());
    assert_eq!(r1.schema_version, HEALTH_REPORT_SCHEMA_VERSION);
    assert_eq!(
        r1.status,
        HealthStatus::Pass,
        "unexpected violations: {:?}",
        r1.violations
    );
    assert!(!r1.has_regression());
    let j1 = serde_json::to_string_pretty(&r1).unwrap();
    let j2 = serde_json::to_string_pretty(&r2).unwrap();
    assert_eq!(j1, j2, "JSON output must be byte-identical across runs");
}

#[test]
fn tightening_below_baseline_passes_and_reports_tightenable_metric() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("tools/verify/arch_ratchet.toml"),
        "schema_version = 1\n[metrics]\narch_doc_drift = 2\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Pass);
    assert!(!rep.has_regression());
    assert!(rep
        .tightenable_metrics()
        .contains(&("arch_doc_drift", 2, 0)));
    let text = render_arch_text(&rep, false);
    assert!(
        text.contains("ratchet tighten hints"),
        "text should hint tightening: {text}"
    );
}

#[test]
fn g1_sibling_plugin_dependency_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/beta/Cargo.toml"),
        "[package]\nname = \"impromptu_beta\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../../core\" }\nimpromptu_alpha = { path = \"../alpha\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "l2_sibling_dep_edges"), 1);
    assert!(rep
        .violations
        .iter()
        .any(|v| v.gate_id == "G1" && v.fingerprint.len() == 16));
}

#[test]
fn g2_missing_manifest_and_unbundled_plugin_fail_ratchet() {
    let dir = build_clean_fixture();
    fs::remove_file(dir.path().join("packages/beta/plugin.toml")).unwrap();
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert!(metric(&rep, "missing_manifests_or_unbundled") >= 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G2"));
}

#[test]
fn g3_duplicate_tool_fails_unless_supersedes_is_declared() {
    let dir = build_clean_fixture();
    let beta_manifest = dir.path().join("packages/beta/plugin.toml");
    let orig = fs::read_to_string(&beta_manifest).unwrap();
    write(&beta_manifest, &orig.replace("beta_ping", "alpha_ping"));
    let fail_rep = check(dir.path());
    assert_eq!(fail_rep.status, HealthStatus::Fail);
    assert!(metric(&fail_rep, "undeclared_or_colliding_tools") >= 1);

    write(
        &beta_manifest,
        &format!(
            "supersedes = \"alpha.alpha\"\n{}",
            orig.replace("beta_ping", "alpha_ping")
        ),
    );
    let pass_rep = check(dir.path());
    assert_eq!(metric(&pass_rep, "undeclared_or_colliding_tools"), 0);
}

#[test]
fn g4_banned_edge_alias_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/alpha/src/lib.rs"),
        "pub fn alpha_ping() -> &'static str { \"reply_to\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert!(metric(&rep, "edge_alias_and_unowned_seams") >= 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G4"));
}

#[test]
fn g5_cross_plugin_state_peek_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/beta/src/lib.rs"),
        "pub fn beta_ping() -> &'static str { \"state:global:alpha.private\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "cross_plugin_state_or_config_peeks"), 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G5"));
}

#[test]
fn g6_missing_x_section_fails_ratchet() {
    let dir = build_clean_fixture();
    let beta_manifest = dir.path().join("packages/beta/plugin.toml");
    let orig = fs::read_to_string(&beta_manifest).unwrap();
    write(
        &beta_manifest,
        &orig.replace("x-section = \"plugins.beta\"\n", ""),
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "missing_config_x_sections"), 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G6"));
}

#[test]
fn g7_hardcoded_ui_table_allowlist_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("clients/web/src/api_extra.rs"),
        "fn is_sibling_table(table: &str) -> bool { table == \"alpha_items\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "undeclared_orm_tables"), 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G7"));
}

#[test]
fn g8_legacy_ui_manifest_key_fails_ratchet() {
    let dir = build_clean_fixture();
    let beta_manifest = dir.path().join("packages/beta/plugin.toml");
    let mut body = fs::read_to_string(&beta_manifest).unwrap();
    body.push_str("\n[ui]\nstylesheets = [\"legacy.css\"]\n");
    write(&beta_manifest, &body);
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "ui_manifest_drift"), 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G8"));
}

#[test]
fn g8_validates_ui_blocks_and_rejects_legacy_ui_widgets() {
    let dir = build_clean_fixture();
    let alpha_manifest = dir.path().join("packages/alpha/plugin.toml");
    let mut alpha_body = fs::read_to_string(&alpha_manifest).unwrap();
    alpha_body.push_str(
        r#"
[ui]
entry = "ui/dist/index.js"

[[ui.pages]]
id = "alpha"
title = "Alpha"
icon = "file"
widget = "alpha.panel"

[[ui.blocks]]
kind = "alpha.panel"
title = "Alpha Panel"
cardinality = "singleton"

[ui.blocks.capabilities]
capabilities = ["ui.read", "state.read"]
reads = ["*"]
writes = []

[[ui.blocks.representations]]
paradigm = "imp.module@1"
min_version = 1
max_version = 1
display_modes = ["pane"]
offline = "interactive"
entry = "ui/dist/index.js"
"#,
    );
    write(&alpha_manifest, &alpha_body);
    write(
        &dir.path().join("packages/alpha/ui/dist/index.js"),
        "export function registerWidgets() {}\n",
    );
    let clean = check(dir.path());
    assert_eq!(
        clean.status,
        HealthStatus::Pass,
        "valid [[ui.blocks]] + [[ui.pages]] must pass G8: {:?}",
        clean.violations
    );
    assert_eq!(metric(&clean, "ui_manifest_drift"), 0);

    // Legacy [ui].widgets string array and invalid [[ui.blocks]] must fail G8.
    let beta_manifest = dir.path().join("packages/beta/plugin.toml");
    let beta_orig = fs::read_to_string(&beta_manifest).unwrap();
    write(
        &beta_manifest,
        &format!(
            "{beta_orig}\n[ui]\nwidgets = [\"beta.card\"]\n\n[[ui.blocks]]\nkind = \"alpha.stolen\"\ntitle = \"Bad\"\n"
        ),
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "ui_manifest_drift"), 2, "{:?}", rep.violations);
    assert!(rep
        .violations
        .iter()
        .any(|v| v.gate_id == "G8" && v.summary.contains("legacy_ui_widgets")));
    assert!(rep
        .violations
        .iter()
        .any(|v| v.gate_id == "G8" && v.summary.contains("unowned_kind_prefix")));

    // Legacy [[ui.widgets]] table array must also fail G8.
    write(
        &beta_manifest,
        &format!(
            "{beta_orig}\n[ui]\nentry = \"ui/dist/index.js\"\n\n[[ui.widgets]]\nid = \"beta.card\"\nkind = \"beta.card\"\n"
        ),
    );
    let rep_tbl = check(dir.path());
    assert_eq!(rep_tbl.status, HealthStatus::Fail);
    assert_eq!(metric(&rep_tbl, "ui_manifest_drift"), 1);
    assert!(rep_tbl
        .violations
        .iter()
        .any(|v| v.gate_id == "G8" && v.summary.contains("legacy_ui_widgets")));

    // Cross-plugin duplicate block kind (via `-` -> `_` normalized prefix) fails G8.
    let beta_dup = beta_orig.replace("name = \"beta\"", "name = \"alpha\"");
    write(
        &beta_manifest,
        &format!(
            "{beta_dup}\n[ui]\n\n[[ui.blocks]]\nkind = \"alpha.panel\"\ntitle = \"Dup\"\n"
        ),
    );
    let rep_dup = check(dir.path());
    assert_eq!(rep_dup.status, HealthStatus::Fail);
    assert_eq!(metric(&rep_dup, "ui_manifest_drift"), 1, "{:?}", rep_dup.violations);
    assert!(rep_dup
        .violations
        .iter()
        .any(|v| v.gate_id == "G8" && v.summary.contains("duplicate [[ui.blocks]] kind `alpha.panel`")));
}

fn check_stack(root: &Path) -> HealthReport {
    run_arch_check(&ArchCheckOptions {
        root: root.to_path_buf(),
        check: true,
        stack: true,
        ratchet: None,
    })
    .unwrap()
}

fn g8_summaries(rep: &HealthReport) -> Vec<&str> {
    rep.violations
        .iter()
        .filter(|v| v.gate_id == "G8")
        .map(|v| v.summary.as_str())
        .collect()
}

#[test]
fn g8_validates_ui_pages_schema_ownership_and_stack_uniqueness() {
    let dir = build_clean_fixture();
    let r = dir.path();
    let alpha_manifest = r.join("packages/alpha/plugin.toml");
    let mut alpha_body = fs::read_to_string(&alpha_manifest).unwrap();
    alpha_body.push_str(
        r#"
[ui]
entry = "ui/dist/index.js"

[[ui.blocks]]
kind = "alpha.panel"
title = "Alpha Panel"

[[ui.pages]]
id = "alpha"
title = "Alpha"
icon = "file"
widget = "alpha.panel"
params = ["tab", "q"]
filter_params = ["q"]
slash = "alpha"
slash_arg_param = "q"

[[ui.pages.aliases]]
id = "alpha-alt"
params = { tab = "alt" }
slash = "aalt"
"#,
    );
    write(&alpha_manifest, &alpha_body);
    write(
        &r.join("packages/alpha/ui/dist/index.js"),
        "export function registerWidgets() {}\n",
    );

    let beta_manifest = r.join("packages/beta/plugin.toml");
    let beta_orig = fs::read_to_string(&beta_manifest).unwrap();
    write(
        &r.join("packages/beta/ui/dist/page.js"),
        "export function mount() {}\n",
    );
    write(
        &beta_manifest,
        &format!(
            r#"{beta_orig}
[ui]

[[ui.pages]]
id = "beta"
title = "Beta"
icon = "file"
mode = "frame"
frame_entry = "ui/dist/page.js"
params = ["q"]
"#
        ),
    );
    let ok = check(r);
    assert_eq!(metric(&ok, "ui_manifest_drift"), 0, "{:?}", g8_summaries(&ok));

    let bad_cases = [
        (
            "invalid slug",
            "[ui]\n[[ui.pages]]\nid = \"Bad_Slug\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\n",
            "must match ^[a-z][a-z0-9_-]{0,31}$",
        ),
        (
            "missing required icon",
            "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\n",
            "missing field `icon`",
        ),
        (
            "reserved page id",
            "[ui]\n[[ui.pages]]\nid = \"settings\"\ntitle = \"S\"\nicon = \"settings\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\n",
            "reserved by the Workbench shell",
        ),
        (
            "unowned widget prefix",
            "[ui]\nentry = \"ui/dist/index.js\"\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nwidget = \"alpha.panel\"\n",
            "must use owning plugin prefix",
        ),
        (
            "undeclared block and missing entry",
            "[ui]\nentry = \"ui/dist/index.js\"\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nwidget = \"beta.missing\"\n",
            "is not declared in [[ui.blocks]]",
        ),
        (
            "missing frame entry on disk",
            "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/absent.js\"\n",
            "is missing on disk",
        ),
        (
            "traversal frame entry",
            "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/../page.js\"\n",
            "invalid path segment",
        ),
        (
            "cross-plugin requires_plugin in page",
            "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\nrequires_plugin = \"alpha\"\n",
            "requires_plugin = \"alpha\"",
        ),
        (
            "cross-plugin requires_plugin in layout",
            "[ui]\n[[ui.layouts]]\nid = \"alpha\"\ntitle = \"A\"\nrequires_plugin = \"alpha\"\n",
            "requires_plugin = \"alpha\"",
        ),
        (
            "legacy route key",
            "[ui]\nroute = \"/?view=beta\"\n",
            "legacy key `route`",
        ),
        (
            "duplicate primary page id",
            "[ui]\n[[ui.pages]]\nid = \"alpha\"\ntitle = \"Dup\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\n",
            "duplicate [[ui.pages]] id `alpha`",
        ),
        (
            "duplicate alias id",
            "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\n[[ui.pages.aliases]]\nid = \"alpha-alt\"\n",
            "duplicate [[ui.pages]] alias id `alpha-alt`",
        ),
        (
            "duplicate slash trigger",
            "[ui]\n[[ui.pages]]\nid = \"beta\"\ntitle = \"B\"\nicon = \"file\"\nmode = \"frame\"\nframe_entry = \"ui/dist/page.js\"\nslash = \"aalt\"\n",
            "duplicate [[ui.pages]] slash `/aalt`",
        ),
        (
            "page-duplicating ui.chrome",
            "[ui]\n[[ui.chrome]]\nid = \"alpha\"\ncommand = \"workbench.view.alpha\"\n",
            "duplicates a page view entry",
        ),
    ];
    for (label, snippet, needle) in bad_cases {
        write(&beta_manifest, &format!("{beta_orig}\n{snippet}"));
        let rep = check(r);
        assert_eq!(rep.status, HealthStatus::Fail, "{label} should fail");
        assert!(metric(&rep, "ui_manifest_drift") >= 1, "{label}");
        let hits = g8_summaries(&rep);
        assert!(
            hits.iter().any(|s| s.contains(needle)),
            "{label}: expected {needle:?} in {hits:?}"
        );
    }

    // Restore beta and verify downstream --stack plugin duplicate [[ui.pages]].id fails G8.
    write(&beta_manifest, &format!("{beta_orig}\n[ui]\n"));
    write(
        &r.join("downstream/plugins/ext/Cargo.toml"),
        "[package]\nname = \"impromptu_ext\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../../../core\" }\n",
    );
    write(&r.join("downstream/plugins/ext/src/lib.rs"), "pub fn ext() {}\n");
    write(
        &r.join("downstream/plugins/ext/ui/dist/page.js"),
        "export {};\n",
    );
    write(
        &r.join("downstream/plugins/ext/plugin.toml"),
        r#"name = "ext"
rpc_version = 1
[capabilities]
allow = ["widgets"]
[ui]
[[ui.pages]]
id = "alpha"
title = "Ext Alpha"
icon = "file"
mode = "frame"
frame_entry = "ui/dist/page.js"
"#,
    );
    assert_eq!(metric(&check(r), "ui_manifest_drift"), 0);
    let stack_rep = check_stack(r);
    assert_eq!(stack_rep.status, HealthStatus::Fail);
    assert!(
        g8_summaries(&stack_rep)
            .iter()
            .any(|s| s.contains("duplicate [[ui.pages]] id `alpha`")),
        "{:?}",
        g8_summaries(&stack_rep)
    );
}

#[test]
fn g8_validates_ui_shortcuts_schema_ownership_and_collisions() {
    let dir = build_clean_fixture();
    let r = dir.path();
    let alpha_manifest = r.join("packages/alpha/plugin.toml");
    let mut alpha_body = fs::read_to_string(&alpha_manifest).unwrap();
    alpha_body.push_str(
        r#"
[ui]

[[ui.shortcuts]]
command = "alpha.next"
chord = "j"
when = "view.id == 'alpha'"
title = "Next alpha"
door = "read"

[[ui.shortcuts]]
command = "alpha.jump"
chord = "g a"
title = "Jump alpha"

[[ui.shortcuts]]
command = "alpha.global"
chord = "Mod+,"
title = "Alpha global"

[[ui.shortcuts]]
command = "alpha.unbound"
chord = ""
title = "Unbound alpha"
door = "one-way"
"#,
    );
    write(&alpha_manifest, &alpha_body);

    let beta_manifest = r.join("packages/beta/plugin.toml");
    let beta_orig = fs::read_to_string(&beta_manifest).unwrap();
    // Disjoint `when`, disjoint `platform`, disjoint `presets`, and unbound `""` all pass G8.
    write(
        &beta_manifest,
        &format!(
            r#"{beta_orig}
[ui]

[[ui.shortcuts]]
command = "beta.next"
chord = "j"
when = "view.id == 'beta'"

[[ui.shortcuts]]
command = "beta.mac_only"
chord = "Ctrl+j"
platform = "mac"

[[ui.shortcuts]]
command = "beta.other_only"
chord = "Ctrl+j"
platform = "other"

[[ui.shortcuts]]
command = "beta.vim_only"
chord = "Alt+v"
presets = ["vim"]

[[ui.shortcuts]]
command = "beta.min_only"
chord = "Alt+v"
presets = ["minimal"]

[[ui.shortcuts]]
command = "beta.unbound"
chord = ""
"#
        ),
    );
    let ok = check(r);
    assert_eq!(metric(&ok, "ui_manifest_drift"), 0, "{:?}", g8_summaries(&ok));

    let bad_cases = [
        (
            "not array of tables",
            "[ui]\n[ui.shortcuts]\ncommand = \"beta.x\"\nchord = \"Alt+x\"\n",
            "must be an array of tables",
        ),
        (
            "unknown field",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.x\"\nchord = \"Alt+x\"\nextra = true\n",
            "unknown field `extra`",
        ),
        (
            "cross-plugin command hijack",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"alpha.x\"\nchord = \"Alt+x\"\n",
            "E_NAMESPACE_VIOLATION",
        ),
        (
            "cross-plugin context key",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.x\"\nchord = \"Alt+x\"\nwhen = \"plugin.alpha.open\"\n",
            "E_NAMESPACE_VIOLATION",
        ),
        (
            "invalid chord",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.x\"\nchord = \"Mod+F25\"\n",
            "E_INVALID_CHORD",
        ),
        (
            "invalid when",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.x\"\nchord = \"Alt+x\"\nwhen = \"plugin.beta..bad\"\n",
            "E_INVALID_WHEN",
        ),
        (
            "sacred chord",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.x\"\nchord = \"Mod+0\"\n",
            "E_SACRED_SHORTCUT",
        ),
        (
            "bare one-way declared door",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.del\"\nchord = \"d\"\ndoor = \"one-way\"\n",
            "E_BARE_ONE_WAY",
        ),
        (
            "bare one-way inherited from ui.commands",
            "[ui]\n[[ui.commands]]\nid = \"beta.purge\"\ntitle = \"Purge\"\ndoor = \"one_way\"\n[[ui.shortcuts]]\ncommand = \"beta.purge\"\nchord = \"D\"\n",
            "E_BARE_ONE_WAY",
        ),
        (
            "cross-plugin duplicate chord",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.dup\"\nchord = \"Mod+Comma\"\n",
            "W_PLUGIN_COLLISION",
        ),
        (
            "cross-plugin prefix shadow",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.prefix\"\nchord = \"g\"\n",
            "W_PLUGIN_COLLISION",
        ),
        (
            "intra-plugin duplicate chord",
            "[ui]\n[[ui.shortcuts]]\ncommand = \"beta.one\"\nchord = \"Alt+1\"\n[[ui.shortcuts]]\ncommand = \"beta.two\"\nchord = \"alt+1\"\n",
            "E_DUPLICATE_CHORD",
        ),
    ];
    for (label, snippet, needle) in bad_cases {
        write(&beta_manifest, &format!("{beta_orig}\n{snippet}"));
        let rep = check(r);
        assert_eq!(rep.status, HealthStatus::Fail, "{label} should fail G8");
        assert!(metric(&rep, "ui_manifest_drift") >= 1, "{label}");
        let hits = g8_summaries(&rep);
        assert!(
            hits.iter().any(|s| s.contains(needle)),
            "{label}: expected {needle:?} in {hits:?}"
        );
    }

    // Cap of 32 [[ui.shortcuts]] per plugin fails closed in G8.
    let mut over_cap = format!("{beta_orig}\n[ui]\n");
    for i in 0..33 {
        over_cap.push_str(&format!(
            "[[ui.shortcuts]]\ncommand = \"beta.cmd_{i}\"\nchord = \"\"\n"
        ));
    }
    write(&beta_manifest, &over_cap);
    let cap_rep = check(r);
    assert_eq!(cap_rep.status, HealthStatus::Fail, "33 shortcuts must fail G8");
    assert!(
        g8_summaries(&cap_rep).iter().any(|s| s.contains("max 32")),
        "{:?}",
        g8_summaries(&cap_rep)
    );
}

#[test]
fn g8_enforces_workbench_page_isolation_and_ignores_tests_and_allowlisted_keys() {
    let dir = build_clean_fixture();
    let r = dir.path();
    // Declare peer `[[ui.pages]]` + `[[ui.blocks]]` manifests so G8 derives sibling prefixes,
    // widgets, and views purely from peer manifests (`0` hardcoded WORKBENCH_SIBLING_* constants).
    for (plug, block, page) in [
        ("swarm", "swarm.feed", "chat"),
        ("tasks", "tasks.board", "tasks"),
        ("flywheel", "flywheel.dashboard", "flywheel"),
        ("models", "models.quota_pill", "quota"),
    ] {
        write(
            &r.join(format!("packages/{plug}/plugin.toml")),
            &format!(
                "name = \"{plug}\"\nrpc_version = 1\n[capabilities]\nallow = []\n[ui]\nentry = \"ui/dist/index.js\"\n[[ui.blocks]]\nkind = \"{block}\"\ntitle = \"{plug}\"\n[[ui.pages]]\nid = \"{page}\"\ntitle = \"{plug}\"\nicon = \"file\"\nwidget = \"{block}\"\n"
            ),
        );
        write(
            &r.join(format!("packages/{plug}/ui/dist/index.js")),
            "export {};\n",
        );
    }
    write(
        &r.join("packages/workbench/plugin.toml"),
        r#"name = "workbench"
rpc_version = 1
[contracts]
ui_shell = 1
[capabilities]
allow = []
[ui]
entry = "ui/dist/index.js"
[[ui.blocks]]
kind = "workbench.settings"
title = "Settings"
[[ui.pages]]
id = "settings"
title = "Settings"
icon = "settings"
nav = "actions"
default_priority = 1000
widget = "workbench.settings"
[[ui.chrome]]
id = "back"
command = "workbench.nav.back"
"#,
    );
    write(&r.join("packages/workbench/src/lib.rs"), "pub fn ok() {}\n");
    write(
        &r.join("packages/workbench/ui/dist/index.js"),
        "export {};\n",
    );
    write(
        &r.join("packages/workbench/ui/layouts/default.layout.json"),
        r#"{"document":{"params":{"view":{"default":""}},"root":{"id":"shell","children":[{"id":"views","children":[{"id":"settings","props":{"widget":"workbench.settings"}}]}]}}}"#,
    );
    write(
        &r.join("packages/workbench/ui/offline_cache.ts"),
        "export const K = ['swarm.read.v1', 'swarm.feed.activeChannel', 'swarm.activeChannel', 'swarm.feed.lastReadSeq'];\n",
    );
    write(
        &r.join("packages/workbench/ui/shell.ts"),
        "const tasks: number[] = []; tasks.push(1);\nconst RE = /[\"\\\\]/g;\nexport const ok = (p: string, ev: string) => p.startsWith('models.') || ev === 'models.refresh' || `${tasks.length}` === '0' || `workbench.view.${p}` === 'workbench.view.settings' || RE.test(p);\n",
    );
    write(
        &r.join("packages/workbench/ui/tests/ok.test.ts"),
        "export const WORKBENCH_VIEW_IDS = ['chat']; export const W = 'swarm.feed';\n",
    );
    let clean = check(r);
    assert_eq!(
        metric(&clean, "ui_manifest_drift"),
        0,
        "{:?}",
        g8_summaries(&clean)
    );

    let cases = [
        (
            "packages/workbench/ui/bad.ts",
            "export const WORKBENCH_VIEW_IDS = ['settings'];\n",
            "WORKBENCH_VIEW_IDS",
        ),
        (
            "packages/workbench/src/lib.rs",
            "pub enum WorkbenchView { Settings }\n",
            "enum WorkbenchView",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "const RE = /[\"\\\\]/g;\nexport const W = 'swarm.feed';\nexport const R = RE;\n",
            "swarm.feed",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'tasks.board';\n",
            "tasks.board",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'flywheel.dashboard';\n",
            "flywheel.dashboard",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'models.quota_pill';\n",
            "models.quota_pill",
        ),
        (
            "packages/workbench/ui/offline_cache.ts",
            "export const W = 'swarm.feed';\n",
            "swarm.feed",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const C = 'workbench.view.tasks';\n",
            "workbench.view.tasks",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const f = (view: string) => view === 'chat';\n",
            "sibling view branch on `chat`",
        ),
        (
            "packages/workbench/ui/layouts/default.layout.json",
            r#"{"document":{"params":{"view":{"default":"chat"}},"root":{"id":"shell","children":[{"id":"views","children":[{"id":"chat","props":{"widget":"swarm.feed"}},{"id":"settings","props":{"widget":"workbench.settings"}}]}]}}}"#,
            "sibling page node `chat`",
        ),
    ];
    for (rel, body, needle) in cases {
        let target = r.join(rel);
        let prev = fs::read_to_string(&target).ok();
        write(&target, body);
        let rep = check(r);
        let hits = g8_summaries(&rep);
        assert!(
            hits.iter().any(|s| s.contains(needle)),
            "{rel}: expected {needle:?} in {hits:?}"
        );
        match prev {
            Some(old) => write(&target, &old),
            None => fs::remove_file(&target).unwrap(),
        }
    }

    // `contract:ui_shell@1` blocks with wildcard `reads = ["*"]` fail G8 fail-closed.
    let wb_manifest = r.join("packages/workbench/plugin.toml");
    let wb_clean = fs::read_to_string(&wb_manifest).unwrap();
    write(
        &wb_manifest,
        &format!(
            "{wb_clean}\n[[ui.blocks]]\nkind = \"workbench.omnibox\"\ntitle = \"Omnibox\"\n[ui.blocks.capabilities]\ncapabilities = [\"ui.read\", \"state.read\"]\nreads = [\"*\"]\n"
        ),
    );
    let wc_rep = check(r);
    assert!(
        g8_summaries(&wc_rep)
            .iter()
            .any(|s| s.contains("wildcard reads scope '*' on 'workbench.omnibox'")),
        "{:?}",
        g8_summaries(&wc_rep)
    );

    // Uninstalling `packages/workbench` entirely keeps G8 passing with 0 drift across peer pages.
    fs::remove_dir_all(r.join("packages/workbench")).unwrap();
    let uninstalled = check(r);
    assert_eq!(
        metric(&uninstalled, "ui_manifest_drift"),
        0,
        "{:?}",
        g8_summaries(&uninstalled)
    );
}

#[test]
fn g9_unbundled_dead_plugin_crate_and_orphan_mod_fail_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("imp/Cargo.toml"),
        "[package]\nname = \"impromptu\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\nimpromptu_alpha = { path = \"../plugins/alpha\" }\n",
    );
    write(
        &dir.path().join("imp/src/builtins.rs"),
        "//! 1 OSS plugins.\npub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[\"alpha\"];\npub fn register_builtin_plugins() {}\n",
    );
    write(
        &dir.path().join("packages/alpha/src/orphan.rs"),
        "pub fn unused() {}\n",
    );
    write(
        &dir.path().join("packages/alpha/src/lib.rs"),
        "pub mod orphan;\npub fn alpha_ping() -> &'static str { \"alpha_items\" }\npub fn edge() -> &'static str { \"alpha_rel\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert!(metric(&rep, "dead_or_unmounted_surfaces") >= 2);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G9"));
}

#[test]
fn g10_ui_plugin_dep_regression_fails_ratchet_without_loc_limits() {
    let dir = build_clean_fixture();
    let big = "pub fn line() {}\n".repeat(2505);
    write(&dir.path().join("packages/alpha/src/big.rs"), &big);
    write(
        &dir.path().join("clients/web/src/api_domain.rs"),
        "pub fn api() {}\n",
    );
    let rep_loc = check(dir.path());
    assert_eq!(rep_loc.status, HealthStatus::Pass);
    assert!(rep_loc.metrics.iter().all(|m| !m.id.contains("loc")));

    write(
        &dir.path().join("clients/web/Cargo.toml"),
        "[package]\nname = \"impromptu_ui\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\nimpromptu_ui_assets = { path = \"embedded_assets\", optional = true }\nimpromptu_ui_manifest = { path = \"manifest\" }\n",
    );
    let rep_leaf = check(dir.path());
    assert_eq!(rep_leaf.status, HealthStatus::Pass);
    assert_eq!(metric(&rep_leaf, "ui_plugin_dep_count"), 0);

    write(
        &dir.path().join("clients/web/Cargo.toml"),
        "[package]\nname = \"impromptu_ui\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\nimpromptu_ui_manifest = { path = \"manifest\" }\nimpromptu_alpha = { path = \"../plugins/alpha\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "ui_plugin_dep_count"), 1);
}

#[test]
fn g11_doc_drift_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("ARCHITECTURE.md"),
        "# Architecture\n- `plugins/alpha/`\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "arch_doc_drift"), 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G11"));
}

#[test]
fn g7_undeclared_prod_store_table_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/alpha/src/lib.rs"),
        r#"
store_table! {
    pub struct SecretTable => {
        table: "secret_rows",
        kind: "secret_row",
    }
}
pub fn alpha_ping() -> &'static str { "alpha_items" }
pub fn edge() -> &'static str { "alpha_rel" }
"#,
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "undeclared_orm_tables"), 1);
    assert!(rep
        .violations
        .iter()
        .any(|v| v.gate_id == "G7" && v.summary.contains("secret_rows")));
}

#[test]
fn g3_tool_typed_with_door_and_scoped_supersedes_checks() {
    // 1) Undeclared `Func::tool_typed_with_door` fails G3.
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/alpha/src/lib.rs"),
        "pub fn alpha_ping() -> &'static str { \"alpha_items\" }\npub fn extra() { Func::tool_typed_with_door(\"unregistered_door_tool\", \"alpha\", \"d\", ()); }\npub fn edge() -> &'static str { \"alpha_rel\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "undeclared_or_colliding_tools"), 1);
    assert!(rep
        .violations
        .iter()
        .any(|v| v.gate_id == "G3" && v.summary.contains("unregistered_door_tool")));

    // 2) Order-independent supersedes: `alpha` sorts before `beta` and declares `supersedes = "beta.shared"`.
    let dir2 = build_clean_fixture();
    write(
        &dir2.path().join("packages/alpha/plugin.toml"),
        r#"name = "alpha"
rpc_version = 1
inproc_only = true
supersedes = "beta.shared"
owns_edges = ["alpha_rel"]

[capabilities]
allow = ["alpha_ping"]
emit_allow = ["alpha.done"]
tables_allow = ["alpha_items"]

[[groups]]
name = "shared"
tools = ["alpha_ping"]

[groups.config_schema]
type = "object"
x-section = "plugins.alpha"
"#,
    );
    write(
        &dir2.path().join("packages/beta/plugin.toml"),
        r#"name = "beta"
rpc_version = 1
inproc_only = true
owns_edges = ["beta_rel"]

[capabilities]
allow = ["beta_ping"]
emit_allow = ["beta.done"]
tables_allow = ["beta_items"]

[[groups]]
name = "shared"
tools = ["beta_ping"]

[groups.config_schema]
type = "object"
x-section = "plugins.beta"
"#,
    );
    let rep2 = check(dir2.path());
    assert_eq!(
        metric(&rep2, "undeclared_or_colliding_tools"),
        0,
        "alpha superseding beta.shared must waive regardless of sort order: {:?}",
        rep2.violations
    );

    // 3) Top-level supersedes on `alpha` targeting `unrelated` must NOT waive collision between `alpha` and `beta`.
    let dir3 = build_clean_fixture();
    write(
        &dir3.path().join("packages/alpha/plugin.toml"),
        r#"name = "alpha"
rpc_version = 1
inproc_only = true
supersedes = "unrelated"
owns_edges = ["alpha_rel"]

[capabilities]
allow = ["alpha_ping"]
emit_allow = ["alpha.done"]
tables_allow = ["alpha_items"]

[[groups]]
name = "shared"
tools = ["alpha_ping"]

[groups.config_schema]
type = "object"
x-section = "plugins.alpha"
"#,
    );
    write(
        &dir3.path().join("packages/beta/plugin.toml"),
        r#"name = "beta"
rpc_version = 1
inproc_only = true
owns_edges = ["beta_rel"]

[capabilities]
allow = ["beta_ping"]
emit_allow = ["beta.done"]
tables_allow = ["beta_items"]

[[groups]]
name = "shared"
tools = ["beta_ping"]

[groups.config_schema]
type = "object"
x-section = "plugins.beta"
"#,
    );
    let rep3 = check(dir3.path());
    assert_eq!(rep3.status, HealthStatus::Fail);
    assert!(metric(&rep3, "undeclared_or_colliding_tools") >= 1);
}

#[test]
fn g6_direct_root_get_sibling_config_peek_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/beta/src/lib.rs"),
        "pub fn beta_ping(root: &serde_json::Value) -> bool { root.get(\"plugins.alpha\").is_some() }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "cross_plugin_state_or_config_peeks"), 1);
    assert!(rep
        .violations
        .iter()
        .any(|v| v.gate_id == "G6" && v.summary.contains("plugins.alpha")));
}

#[test]
fn g1_target_gated_sibling_dep_fails_ratchet() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/beta/Cargo.toml"),
        "[package]\nname = \"impromptu_beta\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../../core\" }\n[target.'cfg(unix)'.dependencies]\nimpromptu_alpha = { path = \"../alpha\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "l2_sibling_dep_edges"), 1);
}

#[test]
fn render_arch_text_respects_metric_direction_up() {
    let rep = HealthReport {
        schema_version: HEALTH_REPORT_SCHEMA_VERSION,
        suite_id: "arch".to_string(),
        kind: "architecture".to_string(),
        status: HealthStatus::Fail,
        metrics: vec![
            HealthMetric {
                id: "cov_up_bad".to_string(),
                label: "Coverage".to_string(),
                value: 70,
                unit: "%".to_string(),
                direction: MetricDirection::Up,
                baseline: 80,
                target: 90,
            },
            HealthMetric {
                id: "cov_up_good".to_string(),
                label: "Coverage 2".to_string(),
                value: 95,
                unit: "%".to_string(),
                direction: MetricDirection::Up,
                baseline: 80,
                target: 90,
            },
        ],
        violations: Vec::new(),
    };
    let text = render_arch_text(&rep, false);
    assert!(
        text.contains("cov_up_bad") && text.contains("[REGRESSED]"),
        "{text}"
    );
    assert!(
        text.contains("cov_up_good") && text.contains("[IMPROVED]"),
        "{text}"
    );
}

#[test]
fn mobile_is_recognized_as_oss_top_level_not_downstream_stack() {
    let dir = build_clean_fixture();
    let r = dir.path();
    // Even if clients/mobile/ contains a plugins/ subdir (e.g. native host plugin code),
    // discover_stack_dirs must treat clients/ as an OSS top-level dir, not a stack layer.
    write(
        &r.join("clients/mobile/plugins/instance_view/src/lib.rs"),
        "pub fn native_bridge() {}\n",
    );
    write(
        &r.join("clients/mobile/plugins/instance_view/Cargo.toml"),
        "[package]\nname = \"instance_view\"\nversion = \"0.1.0\"\n",
    );
    let rep = run_arch_check(&ArchCheckOptions {
        root: r.to_path_buf(),
        check: true,
        stack: true,
        ratchet: None,
    })
    .unwrap();
    assert!(
        rep.violations
            .iter()
            .all(|v| !v.path.starts_with("clients/")),
        "clients/ was misclassified as a downstream stack dir: {:?}",
        rep.violations
    );
}

fn collect_manifest_paths(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|e| panic!("dir entry in {}: {e}", dir.display()));
        let path = entry.path();
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if path.is_dir() {
            if matches!(name, "target" | "node_modules" | "dist") {
                continue;
            }
            collect_manifest_paths(&path, out);
        } else if matches!(name, "plugin.toml" | "package.toml") {
            out.push(path);
        }
    }
}

/// Parses every `plugin.toml` and `package.toml` under `plugins/` and `packages/` and returns
/// `(manifests_checked, blocks_checked, bare_star_read_hits)` so multiline arrays containing `"*"`
/// are caught structurally rather than by line regex.
fn scan_bare_wildcard_ui_reads(repo_root: &Path) -> (usize, usize, Vec<String>) {
    use impromptu_services::blocks::{parse_ui_blocks_toml, TrustRing};
    use impromptu_services::settings_patch::parse_user_config_toml;

    let mut manifests = Vec::new();
    for top in ["plugins", "packages"] {
        collect_manifest_paths(&repo_root.join(top), &mut manifests);
    }
    manifests.sort();

    let mut blocks_checked = 0usize;
    let mut hits = Vec::new();
    for path in &manifests {
        let rel = path.strip_prefix(repo_root).unwrap_or(path);
        let raw = fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read {}: {e}", rel.display()));
        let (_, parsed) = parse_user_config_toml(&raw)
            .unwrap_or_else(|e| panic!("parse TOML {}: {e:?}", rel.display()));
        let plugin_name = parsed
            .get("name")
            .or_else(|| parsed.pointer("/package/name"))
            .and_then(serde_json::Value::as_str)
            .or_else(|| path.parent().and_then(Path::file_name).and_then(|n| n.to_str()))
            .unwrap_or_else(|| panic!("missing manifest name in {}", rel.display()));
        let blocks = parse_ui_blocks_toml(plugin_name, &raw, TrustRing::Ring1a)
            .unwrap_or_else(|e| panic!("parse [[ui.blocks]] in {}: {e:?}", rel.display()));
        for block in &blocks {
            blocks_checked += 1;
            if let Some(reads) = &block.capabilities.reads {
                if reads.iter().any(|s| s.trim() == "*") {
                    hits.push(format!("{}:{}", rel.display(), block.kind));
                }
            }
        }
        if let Some(ui_reads) = parsed.pointer("/ui/capabilities/reads") {
            let arr = ui_reads
                .as_array()
                .unwrap_or_else(|| panic!("{}: [ui.capabilities].reads must be an array", rel.display()));
            if arr.iter().any(|v| {
                v.as_str()
                    .unwrap_or_else(|| panic!("{}: non-string [ui.capabilities].reads entry", rel.display()))
                    .trim()
                    == "*"
            }) {
                hits.push(format!("{}:[ui.capabilities]", rel.display()));
            }
        }
    }
    (manifests.len(), blocks_checked, hits)
}

#[test]
fn bare_wildcard_ui_reads_scan_catches_multiline_star_and_allows_explicit_scopes() {
    let dir = TempDir::new().unwrap();
    write(
        &dir.path().join("packages/alpha/plugin.toml"),
        "name = \"alpha\"\n[ui]\n[[ui.blocks]]\nkind = \"alpha.ok\"\ntitle = \"OK\"\n\
         [ui.blocks.capabilities]\ncapabilities = [\"ui.read\", \"state.read\"]\n\
         reads = [\"message\", \"triage:pending\"]\n\
         [[ui.blocks]]\nkind = \"alpha.wild\"\ntitle = \"Wild\"\n\
         [ui.blocks.capabilities]\ncapabilities = [\"ui.read\", \"state.read\"]\n\
         reads = [\n  \"message\",\n  \"*\",\n]\n",
    );
    write(
        &dir.path().join("packages/beta/ui/plugin.toml"),
        "name = \"beta\"\n[ui]\n[ui.capabilities]\n\
         capabilities = [\"ui.read\", \"state.read\"]\nreads = [\n  \"*\"\n]\n",
    );
    let (manifests, blocks, hits) = scan_bare_wildcard_ui_reads(dir.path());
    assert_eq!((manifests, blocks), (2, 2));
    assert_eq!(
        hits,
        vec![
            "packages/alpha/plugin.toml:alpha.wild".to_string(),
            "packages/beta/ui/plugin.toml:[ui.capabilities]".to_string(),
        ]
    );
}

#[test]
fn live_workspace_passes_oss_ratchet_when_present() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if !repo_root.join("tools/verify/arch_ratchet.toml").is_file() {
        return;
    }
    let r1 = check(&repo_root);
    let r2 = check(&repo_root);
    assert!(
        !r1.has_regression(),
        "live repo regressed: {:?}",
        r1.violations
    );
    assert_eq!(
        serde_json::to_string_pretty(&r1).unwrap(),
        serde_json::to_string_pretty(&r2).unwrap()
    );
    let (manifests, blocks, wildcard_hits) = scan_bare_wildcard_ui_reads(&repo_root);
    assert!(manifests > 0 && blocks > 0, "expected live manifests and UI blocks, got ({manifests}, {blocks})");
    assert!(
        wildcard_hits.is_empty(),
        "bare '*' UI read scopes must remain 0 across plugins/ and packages/: {wildcard_hits:?}"
    );
}

#[test]
fn g1_promotes_reqwest_free_models_to_l1_and_rejects_reqwest_telemetry_or_contracts_dir() {
    use impromptu_services::contracts::L1_SUBSTRATE_CRATES;

    assert_eq!(
        L1_SUBSTRATE_CRATES,
        &[
            "impromptu_turn",
            "impromptu_store",
            "impromptu_store_http",
            "impromptu_workspace",
            "impromptu_permissions",
            "impromptu_models",
            "impromptu_agents",
        ]
    );

    let dir = build_clean_fixture();
    let root = dir.path();

    // 1) Reqwest-free `impromptu_models` depending on `{core, turn, store}` + peer `impromptu_gemini`
    //    depending on `{core, turn, store, models}` has 0 G1 violations.
    write(
        &root.join("packages/models/Cargo.toml"),
        "[package]\nname = \"impromptu_models\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_turn = \"0.1\"\nimpromptu_store = \"0.1\"\n",
    );
    write(
        &root.join("packages/models/plugin.toml"),
        "name = \"models\"\ndistribution = \"external-only\"\n[[groups]]\nname = \"models\"\nkind = \"capability\"\n",
    );
    write(
        &root.join("packages/gemini/Cargo.toml"),
        "[package]\nname = \"impromptu_gemini\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_turn = \"0.1\"\nimpromptu_models = \"0.1\"\nreqwest = \"0.12\"\n",
    );
    write(
        &root.join("packages/gemini/plugin.toml"),
        "name = \"gemini\"\ndistribution = \"external-only\"\n[[groups]]\nname = \"gemini\"\nkind = \"capability\"\n",
    );
    write(
        &root.join("packages/telemetry/Cargo.toml"),
        "[package]\nname = \"impromptu_telemetry\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_models = \"0.1\"\n",
    );
    write(
        &root.join("packages/telemetry/plugin.toml"),
        "name = \"telemetry\"\ndistribution = \"external-only\"\n[[groups]]\nname = \"telemetry\"\nkind = \"capability\"\n",
    );
    let clean = check(root);
    assert_eq!(metric(&clean, "l2_sibling_dep_edges"), 0, "violations: {:?}", clean.violations);

    // 2) Adding `reqwest`, `impromptu_telemetry`, or `impromptu_gemini` to `packages/models`,
    //    `impromptu_models` to lower L1 `packages/turn`, a peer `gemini -> telemetry` edge, or a
    //    top-level `contracts/` directory must ALL fail G1.
    write(
        &root.join("packages/models/Cargo.toml"),
        "[package]\nname = \"impromptu_models\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_telemetry = \"0.1\"\nimpromptu_gemini = \"0.1\"\nreqwest = \"0.12\"\n",
    );
    write(
        &root.join("packages/turn/Cargo.toml"),
        "[package]\nname = \"impromptu_turn\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_models = \"0.1\"\n",
    );
    write(
        &root.join("packages/gemini/Cargo.toml"),
        "[package]\nname = \"impromptu_gemini\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_models = \"0.1\"\nimpromptu_telemetry = \"0.1\"\n",
    );
    std::fs::create_dir_all(root.join("contracts/models")).unwrap();

    let bad = check(root);
    assert_eq!(metric(&bad, "l2_sibling_dep_edges"), 6, "violations: {:?}", bad.violations);
    let g1_summaries: Vec<&str> =
        bad.violations.iter().filter(|v| v.gate_id == "G1").map(|v| v.summary.as_str()).collect();
    assert!(g1_summaries.iter().any(|s| s.contains("reqwest")), "{g1_summaries:?}");
    assert!(g1_summaries.iter().any(|s| s.contains("contracts/")), "{g1_summaries:?}");
    assert!(
        g1_summaries.iter().any(|s| s.contains("`impromptu_models` -> `impromptu_telemetry`")),
        "{g1_summaries:?}"
    );
    assert!(
        g1_summaries.iter().any(|s| s.contains("`impromptu_models` -> `impromptu_gemini`")),
        "{g1_summaries:?}"
    );
    assert!(
        g1_summaries.iter().any(|s| s.contains("`impromptu_turn` -> `impromptu_models`")),
        "{g1_summaries:?}"
    );
    assert!(
        g1_summaries.iter().any(|s| s.contains("`impromptu_gemini` -> `impromptu_telemetry`")),
        "{g1_summaries:?}"
    );

    // 3) `impromptu_store_http` (L1 substrate) omits `distribution = "external-only"`:
    //    - G2 passes when linked as a required `[dependencies]` entry OR as an `optional = true`
    //      entry transitively enabled by `[features].default` in `imp/Cargo.toml` with no OOP
    //      `cmd`, and fails closed when unlinked, optional & off-by-default (or weak `dep?/feat`),
    //      given `cmd`, or for any other non-builtin plugin.
    //    - G1 allows only `{impromptu_core, impromptu_store}` and rejects any L2 dependency.
    let shttp_dir = build_clean_fixture();
    let shttp_root = shttp_dir.path();
    let imp_cargo_base = fs::read_to_string(shttp_root.join("imp/Cargo.toml")).unwrap();
    let shttp_manifest =
        "name = \"store_http\"\n[[groups]]\nname = \"store_http\"\nkind = \"capability\"\n";
    write(
        &shttp_root.join("state/http/Cargo.toml"),
        "[package]\nname = \"impromptu_store_http\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_store = \"0.1\"\n",
    );
    write(&shttp_root.join("state/http/plugin.toml"), shttp_manifest);
    let shttp_unlinked = check(shttp_root);
    assert_eq!(
        metric(&shttp_unlinked, "missing_manifests_or_unbundled"),
        1,
        "unlinked store_http must fail closed on G2: {:?}",
        shttp_unlinked.violations
    );

    write(
        &shttp_root.join("imp/Cargo.toml"),
        &format!(
            "{imp_cargo_base}impromptu_store_http = {{ path = \"../state/http\", optional = true }}\n"
        ),
    );
    let shttp_optional = check(shttp_root);
    assert_eq!(
        metric(&shttp_optional, "missing_manifests_or_unbundled"),
        1,
        "optional store_http without external-only must fail closed on G2: {:?}",
        shttp_optional.violations
    );

    write(
        &shttp_root.join("imp/Cargo.toml"),
        &format!(
            "{imp_cargo_base}impromptu_store_http = {{ path = \"../state/http\", optional = true }}\n\
             [features]\ndefault = [\"weak\"]\nweak = [\"impromptu_store_http?/extra\"]\npkg-store-http = [\"dep:impromptu_store_http\"]\n"
        ),
    );
    let shttp_off_by_default = check(shttp_root);
    assert_eq!(
        metric(&shttp_off_by_default, "missing_manifests_or_unbundled"),
        1,
        "optional store_http outside default (or weak dep?/feat) must fail closed on G2: {:?}",
        shttp_off_by_default.violations
    );

    write(
        &shttp_root.join("imp/Cargo.toml"),
        &format!(
            "{imp_cargo_base}impromptu_store_http = {{ path = \"../state/http\", optional = true }}\n\
             [features]\ndefault = [\"pkg-store-http\"]\npkg-store-http = [\"dep:impromptu_store_http\"]\n"
        ),
    );
    let shttp_default_opt = check(shttp_root);
    assert_eq!(
        metric(&shttp_default_opt, "missing_manifests_or_unbundled"),
        0,
        "default-enabled optional store_http must pass G2: {:?}",
        shttp_default_opt.violations
    );

    // `#[cfg(feature = "...")]` attributes inside `OSS_BUILTIN_PLUGIN_NAMES` must not
    // inflate the parsed builtin count or leak feature names into G2/G11.
    let cfg_dir = build_clean_fixture();
    write(
        &cfg_dir.path().join("imp/src/builtins.rs"),
        "//! Registration of all 2 first-party OSS plugins.\n\
         pub const OSS_BUILTIN_PLUGIN_NAMES: &[&str] = &[\n\
             #[cfg(feature = \"pkg-alpha\")]\n\
             \"alpha\",\n\
             #[cfg(all(\n\
                 feature = \"pkg-beta\",\n\
                 not(feature = \"gamma\"),\n\
             ))]\n\
             \"beta\",\n\
         ];\n\
         pub fn register_builtin_plugins() {}\n",
    );
    let cfg_builtins = check(cfg_dir.path());
    assert_eq!(
        metric(&cfg_builtins, "arch_doc_drift"),
        0,
        "cfg-gated OSS_BUILTIN_PLUGIN_NAMES must not trigger G11 drift: {:?}",
        cfg_builtins.violations
    );
    assert_eq!(
        metric(&cfg_builtins, "missing_manifests_or_unbundled"),
        0,
        "cfg-gated OSS_BUILTIN_PLUGIN_NAMES must still satisfy G2: {:?}",
        cfg_builtins.violations
    );

    let imp_cargo_linked =
        format!("{imp_cargo_base}impromptu_store_http = {{ path = \"../state/http\" }}\n");
    write(&shttp_root.join("imp/Cargo.toml"), &imp_cargo_linked);
    let shttp_clean = check(shttp_root);
    assert_eq!(
        metric(&shttp_clean, "missing_manifests_or_unbundled"),
        0,
        "violations: {:?}",
        shttp_clean.violations
    );
    assert_eq!(
        metric(&shttp_clean, "l2_sibling_dep_edges"),
        0,
        "violations: {:?}",
        shttp_clean.violations
    );

    write(
        &shttp_root.join("state/http/plugin.toml"),
        "name = \"store_http\"\ncmd = [\"impromptu-store-http\"]\n[[groups]]\nname = \"store_http\"\nkind = \"capability\"\n",
    );
    let shttp_oop = check(shttp_root);
    assert_eq!(
        metric(&shttp_oop, "missing_manifests_or_unbundled"),
        1,
        "OOP store_http with cmd must still register in builtins.rs: {:?}",
        shttp_oop.violations
    );
    write(&shttp_root.join("state/http/plugin.toml"), shttp_manifest);

    write(
        &shttp_root.join("packages/gamma/Cargo.toml"),
        "[package]\nname = \"impromptu_gamma\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\n",
    );
    write(
        &shttp_root.join("packages/gamma/plugin.toml"),
        "name = \"gamma\"\n[[groups]]\nname = \"gamma\"\nkind = \"capability\"\n",
    );
    write(
        &shttp_root.join("imp/Cargo.toml"),
        &format!("{imp_cargo_linked}impromptu_gamma = {{ path = \"../plugins/gamma\" }}\n"),
    );
    let gamma_unbundled = check(shttp_root);
    assert_eq!(
        metric(&gamma_unbundled, "missing_manifests_or_unbundled"),
        1,
        "other non-builtin non-external-only plugins must fail closed on G2: {:?}",
        gamma_unbundled.violations
    );
    fs::remove_dir_all(shttp_root.join("packages/gamma")).unwrap();
    write(&shttp_root.join("imp/Cargo.toml"), &imp_cargo_linked);

    write(
        &shttp_root.join("state/http/Cargo.toml"),
        "[package]\nname = \"impromptu_store_http\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_store = \"0.1\"\nimpromptu_alpha = \"0.1\"\n",
    );
    let shttp_bad = check(shttp_root);
    assert_eq!(
        metric(&shttp_bad, "l2_sibling_dep_edges"),
        1,
        "violations: {:?}",
        shttp_bad.violations
    );
}

#[test]
fn g4_supersedes_alias_is_banned_and_lifecycle_edges_are_canonical() {
    let dir = build_clean_fixture();
    write(
        &dir.path().join("packages/alpha/src/lib.rs"),
        "pub fn alpha_ping() -> &'static str { \"supersedes\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert!(
        metric(&rep, "edge_alias_and_unowned_seams") >= 1,
        "violations: {:?}",
        rep.violations
    );
    assert!(
        rep.violations
            .iter()
            .any(|v| v.gate_id == "G4" && v.summary.contains("superseded_by")),
        "expected edge-alias violation pointing at superseded_by, got {:?}",
        rep.violations
    );

    // Owned canonical shared lifecycle edges (`inbox_for`, `awaits`, `resolves`) pass the
    // edge-ownership gate cleanly when declared in `owns_edges` / `reads_edges`.
    let clean = build_clean_fixture();
    let alpha_toml = fs::read_to_string(clean.path().join("packages/alpha/plugin.toml")).unwrap();
    write(
        &clean.path().join("packages/alpha/plugin.toml"),
        &alpha_toml.replace(
            "owns_edges = [\"alpha_rel\"]",
            "owns_edges = [\"alpha_rel\", \"inbox_for\", \"awaits\", \"resolves\"]",
        ),
    );
    let beta_toml = fs::read_to_string(clean.path().join("packages/beta/plugin.toml")).unwrap();
    write(
        &clean.path().join("packages/beta/plugin.toml"),
        &format!("reads_edges = [\"inbox_for\", \"awaits\", \"resolves\"]\n{beta_toml}"),
    );
    write(
        &clean.path().join("packages/beta/src/lib.rs"),
        "pub fn beta_edges() -> [&'static str; 3] { [\"inbox_for\", \"awaits\", \"resolves\"] }\n",
    );
    let clean_rep = check(clean.path());
    assert_eq!(
        metric(&clean_rep, "edge_alias_and_unowned_seams"),
        0,
        "violations: {:?}",
        clean_rep.violations
    );

    // Verify `INBOX_SUBJECT_NODE_KINDS` includes `flywheel_binding` and `cos.commitment`, and
    // matches `packages/swarm` + `packages/flywheel` source arrays when present (Cargo checkout;
    // `imp/src/builtins.rs` also asserts compile-linked slice equality hermetically).
    let expected: Vec<&str> = impromptu_services::INBOX_SUBJECT_NODE_KINDS.to_vec();
    for required in ["flywheel_binding", "cos.draft", "cos.loop_run", "cos.commitment"] {
        assert!(expected.contains(&required), "missing {required}");
    }
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for rel in [
        "packages/swarm/src/waiting_sync.rs",
        "packages/flywheel/src/triage.rs",
    ] {
        let path = repo_root.join(rel);
        if !path.is_file() {
            continue;
        }
        let src = fs::read_to_string(&path).unwrap();
        let start = src
            .find("const INBOX_SUBJECT_NODE_KINDS: &[&str] = &[")
            .unwrap_or_else(|| panic!("{rel} missing INBOX_SUBJECT_NODE_KINDS"));
        let rest = &src[start..];
        let body_start = rest.find("&[").unwrap() + 2;
        let arr_rest = &rest[body_start..];
        let arr_open = arr_rest.find("&[").unwrap() + 2;
        let arr_body = &arr_rest[arr_open..];
        let arr_end = arr_body.find("];").unwrap();
        let parsed: Vec<&str> = arr_body[..arr_end]
            .lines()
            .filter_map(|line| {
                let t = line.trim().trim_end_matches(',');
                t.strip_prefix('"').and_then(|s| s.strip_suffix('"'))
            })
            .collect();
        assert_eq!(parsed, expected, "{rel} INBOX_SUBJECT_NODE_KINDS drifted");
    }
}

#[test]
fn g1_g2_enforces_l1_permissions_substrate_purity_and_linking() {
    let dir = build_clean_fixture();
    let root = dir.path();
    let perm_manifest =
        "name = \"permissions\"\n[[groups]]\nname = \"permissions\"\nkind = \"capability\"\n";
    write(
        &root.join("packages/permissions/Cargo.toml"),
        "[package]\nname = \"impromptu_permissions\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\n",
    );
    write(&root.join("packages/permissions/plugin.toml"), perm_manifest);

    // Unlinked `impromptu_permissions` fails closed on G2.
    let unlinked = check(root);
    assert_eq!(
        metric(&unlinked, "missing_manifests_or_unbundled"),
        1,
        "unlinked permissions must fail closed on G2: {:?}",
        unlinked.violations
    );

    // Linked via a default-linked OSS crate (`impromptu_alpha`) passes G1 and G2.
    let imp_cargo_base = fs::read_to_string(root.join("imp/Cargo.toml")).unwrap();
    if !imp_cargo_base.contains("impromptu_alpha") {
        write(
            &root.join("imp/Cargo.toml"),
            &format!("{imp_cargo_base}impromptu_alpha = {{ path = \"../packages/alpha\" }}\n"),
        );
    }
    write(
        &root.join("packages/alpha/Cargo.toml"),
        "[package]\nname = \"impromptu_alpha\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_permissions = \"0.1\"\n",
    );
    let linked = check(root);
    assert_eq!(
        metric(&linked, "missing_manifests_or_unbundled"),
        0,
        "linked cmd-less permissions must pass G2: {:?}",
        linked.violations
    );
    assert_eq!(
        metric(&linked, "l2_sibling_dep_edges"),
        0,
        "alpha -> permissions L1 edge must pass G1: {:?}",
        linked.violations
    );

    // Adding an OOP `cmd` without registering in builtins.rs fails G2.
    write(
        &root.join("packages/permissions/plugin.toml"),
        &format!("cmd = [\"impromptu-permissions\"]\n{perm_manifest}"),
    );
    let with_cmd = check(root);
    assert_eq!(
        metric(&with_cmd, "missing_manifests_or_unbundled"),
        1,
        "permissions with cmd must require builtins registration: {:?}",
        with_cmd.violations
    );

    // Adding `reqwest` or a non-core workspace crate fails G1.
    write(&root.join("packages/permissions/plugin.toml"), perm_manifest);
    write(
        &root.join("packages/permissions/Cargo.toml"),
        "[package]\nname = \"impromptu_permissions\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_alpha = \"0.1\"\nreqwest = \"0.13\"\n",
    );
    let bad = check(root);
    assert_eq!(
        metric(&bad, "l2_sibling_dep_edges"),
        2,
        "permissions -> reqwest and -> alpha must both fail G1: {:?}",
        bad.violations
    );
}

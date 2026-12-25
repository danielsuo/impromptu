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
        "[workspace]\nmembers = [\"core\", \"imp\", \"ui\", \"eval\", \"plugins/alpha\", \"plugins/beta\"]\n",
    );
    write(
        &r.join("ARCHITECTURE.md"),
        "# Architecture\n- `plugins/alpha/`\n- `plugins/beta/`\n",
    );
    write(
        &r.join("plugins/README.md"),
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
        &r.join("ui/Cargo.toml"),
        "[package]\nname = \"impromptu_ui\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\n",
    );
    write(&r.join("ui/src/lib.rs"), "pub fn ui() {}\n");

    write(
        &r.join("eval/Cargo.toml"),
        "[package]\nname = \"impromptu_eval\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\n",
    );
    write(&r.join("eval/src/lib.rs"), "pub fn eval() {}\n");

    for (name, tool, table, edge) in [
        ("alpha", "alpha_ping", "alpha_items", "alpha_rel"),
        ("beta", "beta_ping", "beta_items", "beta_rel"),
    ] {
        write(
            &r.join(format!("plugins/{name}/Cargo.toml")),
            &format!(
                "[package]\nname = \"impromptu_{name}\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = {{ path = \"../../core\" }}\n"
            ),
        );
        write(
            &r.join(format!("plugins/{name}/plugin.toml")),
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
            &r.join(format!("plugins/{name}/src/lib.rs")),
            &format!(
                "pub fn {tool}() -> &'static str {{ \"{table}\" }}\npub fn edge() -> &'static str {{ \"{edge}\" }}\n"
            ),
        );
    }

    write(
        &r.join("verifiers/arch_ratchet.toml"),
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
prod_rs_files_over_2500_loc = 0
ui_plugin_dep_count = 0
ui_domain_api_loc = 0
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
        &dir.path().join("verifiers/arch_ratchet.toml"),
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
        &dir.path().join("plugins/beta/Cargo.toml"),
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
    fs::remove_file(dir.path().join("plugins/beta/plugin.toml")).unwrap();
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert!(metric(&rep, "missing_manifests_or_unbundled") >= 1);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G2"));
}

#[test]
fn g3_duplicate_tool_fails_unless_supersedes_is_declared() {
    let dir = build_clean_fixture();
    let beta_manifest = dir.path().join("plugins/beta/plugin.toml");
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
        &dir.path().join("plugins/alpha/src/lib.rs"),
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
        &dir.path().join("plugins/beta/src/lib.rs"),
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
    let beta_manifest = dir.path().join("plugins/beta/plugin.toml");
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
        &dir.path().join("ui/src/api_extra.rs"),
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
    let beta_manifest = dir.path().join("plugins/beta/plugin.toml");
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
    let alpha_manifest = dir.path().join("plugins/alpha/plugin.toml");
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
        &dir.path().join("plugins/alpha/ui/dist/index.js"),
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
    let beta_manifest = dir.path().join("plugins/beta/plugin.toml");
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
    let alpha_manifest = r.join("plugins/alpha/plugin.toml");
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
        &r.join("plugins/alpha/ui/dist/index.js"),
        "export function registerWidgets() {}\n",
    );

    let beta_manifest = r.join("plugins/beta/plugin.toml");
    let beta_orig = fs::read_to_string(&beta_manifest).unwrap();
    write(
        &r.join("plugins/beta/ui/dist/page.js"),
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
    let alpha_manifest = r.join("plugins/alpha/plugin.toml");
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

    let beta_manifest = r.join("plugins/beta/plugin.toml");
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
    write(
        &r.join("plugins/workbench/plugin.toml"),
        r#"name = "workbench"
rpc_version = 1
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
    write(&r.join("plugins/workbench/src/lib.rs"), "pub fn ok() {}\n");
    write(
        &r.join("plugins/workbench/ui/dist/index.js"),
        "export {};\n",
    );
    write(
        &r.join("plugins/workbench/ui/layouts/default.layout.json"),
        r#"{"document":{"params":{"view":{"default":""}},"root":{"id":"shell","children":[{"id":"views","children":[{"id":"settings","props":{"widget":"workbench.settings"}}]}]}}}"#,
    );
    write(
        &r.join("plugins/workbench/ui/offline_cache.ts"),
        "export const K = ['swarm.read.v1', 'swarm.feed.activeChannel', 'swarm.activeChannel', 'swarm.feed.lastReadSeq'];\n",
    );
    write(
        &r.join("plugins/workbench/ui/shell.ts"),
        "const tasks: number[] = []; tasks.push(1);\nconst RE = /[\"\\\\]/g;\nexport const ok = (p: string, ev: string) => p.startsWith('models.') || ev === 'models.refresh' || `${tasks.length}` === '0' || `workbench.view.${p}` === 'workbench.view.settings' || RE.test(p);\n",
    );
    write(
        &r.join("plugins/workbench/ui/tests/ok.test.ts"),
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
            "plugins/workbench/ui/bad.ts",
            "export const WORKBENCH_VIEW_IDS = ['settings'];\n",
            "WORKBENCH_VIEW_IDS",
        ),
        (
            "plugins/workbench/src/lib.rs",
            "pub enum WorkbenchView { Settings }\n",
            "enum WorkbenchView",
        ),
        (
            "plugins/workbench/ui/bad.ts",
            "const RE = /[\"\\\\]/g;\nexport const W = 'swarm.feed';\nexport const R = RE;\n",
            "swarm.feed",
        ),
        (
            "plugins/workbench/ui/bad.ts",
            "export const W = 'tasks.board';\n",
            "tasks.board",
        ),
        (
            "plugins/workbench/ui/bad.ts",
            "export const W = 'flywheel.dashboard';\n",
            "flywheel.dashboard",
        ),
        (
            "plugins/workbench/ui/bad.ts",
            "export const W = 'models.quota_pill';\n",
            "models.quota_pill",
        ),
        (
            "plugins/workbench/ui/offline_cache.ts",
            "export const W = 'swarm.feed';\n",
            "swarm.feed",
        ),
        (
            "plugins/workbench/ui/bad.ts",
            "export const C = 'workbench.view.tasks';\n",
            "workbench.view.tasks",
        ),
        (
            "plugins/workbench/ui/bad.ts",
            "export const f = (view: string) => view === 'chat';\n",
            "sibling view branch on `chat`",
        ),
        (
            "plugins/workbench/ui/layouts/default.layout.json",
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
        &dir.path().join("plugins/alpha/src/orphan.rs"),
        "pub fn unused() {}\n",
    );
    write(
        &dir.path().join("plugins/alpha/src/lib.rs"),
        "pub mod orphan;\npub fn alpha_ping() -> &'static str { \"alpha_items\" }\npub fn edge() -> &'static str { \"alpha_rel\" }\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert!(metric(&rep, "dead_or_unmounted_surfaces") >= 2);
    assert!(rep.violations.iter().any(|v| v.gate_id == "G9"));
}

#[test]
fn g10_monolith_and_ui_budget_regressions_fail_ratchet() {
    let dir = build_clean_fixture();
    let big = "pub fn line() {}\n".repeat(2505);
    write(&dir.path().join("plugins/alpha/src/big.rs"), &big);
    write(
        &dir.path().join("ui/Cargo.toml"),
        "[package]\nname = \"impromptu_ui\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = { path = \"../core\" }\nimpromptu_alpha = { path = \"../plugins/alpha\" }\n",
    );
    write(
        &dir.path().join("ui/src/api_domain.rs"),
        "pub fn api() {}\n",
    );
    let rep = check(dir.path());
    assert_eq!(rep.status, HealthStatus::Fail);
    assert_eq!(metric(&rep, "prod_rs_files_over_2500_loc"), 1);
    assert_eq!(metric(&rep, "ui_plugin_dep_count"), 1);
    assert_eq!(metric(&rep, "ui_domain_api_loc"), 1);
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
        &dir.path().join("plugins/alpha/src/lib.rs"),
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
        &dir.path().join("plugins/alpha/src/lib.rs"),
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
        &dir2.path().join("plugins/alpha/plugin.toml"),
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
        &dir2.path().join("plugins/beta/plugin.toml"),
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
        &dir3.path().join("plugins/alpha/plugin.toml"),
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
        &dir3.path().join("plugins/beta/plugin.toml"),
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
        &dir.path().join("plugins/beta/src/lib.rs"),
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
        &dir.path().join("plugins/beta/Cargo.toml"),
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
    // Even if mobile/ contains a plugins/ subdir (e.g. native host plugin code),
    // discover_stack_dirs must treat mobile/ as an OSS top-level dir, not a stack layer.
    write(
        &r.join("mobile/plugins/instance_view/src/lib.rs"),
        "pub fn native_bridge() {}\n",
    );
    write(
        &r.join("mobile/plugins/instance_view/Cargo.toml"),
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
            .all(|v| !v.path.starts_with("mobile/")),
        "mobile/ was misclassified as a downstream stack dir: {:?}",
        rep.violations
    );
}

#[test]
fn live_workspace_passes_oss_ratchet_when_present() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    if !repo_root.join("verifiers/arch_ratchet.toml").is_file() {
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
}

#[test]
fn g1_promotes_reqwest_free_models_to_l1_and_rejects_reqwest_telemetry_or_contracts_dir() {
    use impromptu_services::contracts::L1_SUBSTRATE_CRATES;

    assert_eq!(
        L1_SUBSTRATE_CRATES,
        &[
            "impromptu_turn",
            "impromptu_store",
            "impromptu_workspace",
            "impromptu_models",
            "impromptu_agents",
        ]
    );

    let dir = build_clean_fixture();
    let root = dir.path();

    // 1) Reqwest-free `impromptu_models` depending on `{core, turn, store}` + peer `impromptu_gemini`
    //    depending on `{core, turn, store, models}` has 0 G1 violations.
    write(
        &root.join("plugins/models/Cargo.toml"),
        "[package]\nname = \"impromptu_models\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_turn = \"0.1\"\nimpromptu_store = \"0.1\"\n",
    );
    write(
        &root.join("plugins/models/plugin.toml"),
        "name = \"models\"\ndistribution = \"external-only\"\n[[groups]]\nname = \"models\"\nkind = \"capability\"\n",
    );
    write(
        &root.join("plugins/gemini/Cargo.toml"),
        "[package]\nname = \"impromptu_gemini\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_turn = \"0.1\"\nimpromptu_models = \"0.1\"\nreqwest = \"0.12\"\n",
    );
    write(
        &root.join("plugins/gemini/plugin.toml"),
        "name = \"gemini\"\ndistribution = \"external-only\"\n[[groups]]\nname = \"gemini\"\nkind = \"capability\"\n",
    );
    write(
        &root.join("plugins/telemetry/Cargo.toml"),
        "[package]\nname = \"impromptu_telemetry\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_models = \"0.1\"\n",
    );
    write(
        &root.join("plugins/telemetry/plugin.toml"),
        "name = \"telemetry\"\ndistribution = \"external-only\"\n[[groups]]\nname = \"telemetry\"\nkind = \"capability\"\n",
    );
    let clean = check(root);
    assert_eq!(metric(&clean, "l2_sibling_dep_edges"), 0, "violations: {:?}", clean.violations);

    // 2) Adding `reqwest`, `impromptu_telemetry`, or `impromptu_gemini` to `plugins/models`,
    //    `impromptu_models` to lower L1 `plugins/turn`, a peer `gemini -> telemetry` edge, or a
    //    top-level `contracts/` directory must ALL fail G1.
    write(
        &root.join("plugins/models/Cargo.toml"),
        "[package]\nname = \"impromptu_models\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_telemetry = \"0.1\"\nimpromptu_gemini = \"0.1\"\nreqwest = \"0.12\"\n",
    );
    write(
        &root.join("plugins/turn/Cargo.toml"),
        "[package]\nname = \"impromptu_turn\"\nversion = \"0.1.0\"\n[dependencies]\nimpromptu_core = \"0.1\"\nimpromptu_models = \"0.1\"\n",
    );
    write(
        &root.join("plugins/gemini/Cargo.toml"),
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
}

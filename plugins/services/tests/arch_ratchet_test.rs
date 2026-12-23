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

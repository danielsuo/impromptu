//! Automated 3-Agent Parallel Litmus Test (`task-4382`, Wave H3c).
//!
//! Proves that 3 concurrent agents can independently add:
//! - Agent A: a new model provider plugin slice (`plugins/litmus_provider/`)
//! - Agent B: a new tool + Store table capability plugin slice (`plugins/litmus_notes/`)
//! - Agent C: a new declarative UI feature slice (`panes/litmus_board/pane.toml`)
//!
//! with **zero overlapping files**, **zero edits** to shared kernel/host/store/build
//! files, strict `grant_manifest` default-deny semantics, explicit `DoorClass` tool
//! declarations, non-`full` hot-path `StateView` callbacks, production `PaneDecl` /
//! `ModelDecl` parsing, and negative verification that `tools/verify/doctor.sh --strict`
//! rejects seeded boundary/door/state-view violations.

use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{Capability, PluginManifest, StateView, WidgetDecl, WidgetMode};
use impromptu_turn::DoorClass;
use impromptu_services::{
    discover_config_and_root_plugins_with_contracts, validate_plugin_contracts_with_producers,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write_slice_file(
    root: &Path,
    rel: &str,
    content: &str,
    touched: &mut BTreeSet<String>,
) -> PathBuf {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&full, content).unwrap();
    assert!(touched.insert(rel.to_string()), "duplicate file inside slice: {rel}");
    full
}

fn find_doctor_sh() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("IMP_DOCTOR_SH").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(mdir) = std::env::var("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(mdir).parent()?.join("tools/verify/doctor.sh");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

#[test]
fn three_agent_parallel_litmus_zero_collision() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path();

    // ── Agent A: New Model Provider Plugin Slice (`plugins/litmus_provider/`) ────────────
    let mut files_a = BTreeSet::new();
    let provider_toml = r#"name = "litmus_provider"
version = "0.1.0"
rpc_version = 1
cmd = ["sh", "-c", "exit 0"]

[capabilities]
allow = ["models", "tools"]
allow_in_subagent = true

[[models]]
name = "litmus"
schemes = ["litmus"]

[[tools]]
name = "litmus_list_models"
description = "List live models from the litmus provider"
door = "read"
"#;
    write_slice_file(root, "plugins/litmus_provider/plugin.toml", provider_toml, &mut files_a);

    // ── Agent B: New Capability Plugin Slice (`plugins/litmus_notes/`) ───────────────────
    let mut files_b = BTreeSet::new();
    write_slice_file(
        root,
        "plugins/litmus_notes/plugin.toml",
        r#"name = "litmus_notes"
version = "0.1.0"
rpc_version = 1
cmd = ["sh", "-c", "exit 0"]
emits = ["litmus_notes.saved"]
lifecycle_emits = ["litmus_notes.saved"]

[capabilities]
allow = ["tools", "tables", "events.observe", "events.emit"]
emit_allow = ["litmus_notes.saved"]
tables_allow = ["litmus_notes"]
allow_in_subagent = true

[[tables]]
name = "litmus_notes"
columns = [
  { name = "id", type = "text", primary_key = true },
  { name = "title", type = "text" },
  { name = "updated_at", type = "integer" },
]

[[tools]]
name = "litmus_save_note"
description = "Save a reversible note in the litmus_notes Store table"
door = "two_way"

[[callbacks]]
pattern = "step.done"
mode = "observe"
state = "meta"
"#,
        &mut files_b,
    );

    // ── Agent C: New Declarative UI Feature Slice (`panes/litmus_board/pane.toml`) ───────
    let mut files_c = BTreeSet::new();
    write_slice_file(
        root,
        "panes/litmus_board/pane.toml",
        r#"kind = "litmus_board"
title = "Litmus Notes Board"
mode = "spec"
tables = ["litmus_notes"]
"#,
        &mut files_c,
    );

    // 1. Zero pairwise file collisions across all 3 concurrent agents.
    assert!(
        files_a.is_disjoint(&files_b),
        "Agent A and B collided: {:?}",
        files_a.intersection(&files_b).collect::<Vec<_>>()
    );
    assert!(
        files_a.is_disjoint(&files_c),
        "Agent A and C collided: {:?}",
        files_a.intersection(&files_c).collect::<Vec<_>>()
    );
    assert!(
        files_b.is_disjoint(&files_c),
        "Agent B and C collided: {:?}",
        files_b.intersection(&files_c).collect::<Vec<_>>()
    );

    // 2. Zero edits to protected/shared kernel, host, build, store, or UI monolith files.
    let shared_prefixes = ["core/", "imp/", "Cargo.toml", "packages/store/", "clients/web/src/", "clients/web/assets/"];
    for rel in files_a.iter().chain(files_b.iter()).chain(files_c.iter()) {
        for forbidden in shared_prefixes {
            assert!(
                !rel.starts_with(forbidden),
                "Parallel slice unexpectedly touched shared path `{rel}` (prefix `{forbidden}`)"
            );
        }
    }

    // 3. Default-deny security check: untrusted discovery (without grant_manifest = true) grants 0 caps.
    let plugins_root = root.join("plugins");
    let plugin_dirs = vec![plugins_root.join("litmus_provider"), plugins_root.join("litmus_notes")];
    let cfg_default_deny = root.join("deny_config.toml");
    std::fs::write(&cfg_default_deny, "[plugins]\n").unwrap();
    let denied_report =
        discover_config_and_root_plugins_with_contracts(Some(&cfg_default_deny), &plugin_dirs);
    assert!(denied_report.issues.is_empty(), "unexpected discovery issues: {:?}", denied_report.issues);
    let denied_specs: Vec<_> = denied_report.plugins.into_iter().map(|(s, _, _)| s).collect();
    assert_eq!(denied_specs.len(), 2);
    for spec in &denied_specs {
        assert!(
            spec.allowed.as_strings().is_empty(),
            "plugin '{}' must default-deny capabilities without grant_manifest=true",
            spec.name
        );
    }

    // 4. Operator opt-in (`grant_manifest = true`) discovers & validates both slices cleanly.
    let cfg_granted = root.join("granted_config.toml");
    std::fs::write(
        &cfg_granted,
        "[plugins.litmus_provider]\ngrant_manifest = true\n\n[plugins.litmus_notes]\ngrant_manifest = true\n",
    )
    .unwrap();
    let granted_report =
        discover_config_and_root_plugins_with_contracts(Some(&cfg_granted), &plugin_dirs);
    assert!(
        granted_report.issues.is_empty(),
        "unexpected granted discovery issues: {:?}",
        granted_report.issues
    );
    let specs: Vec<_> = granted_report.plugins.into_iter().map(|(s, _, _)| s).collect();
    assert_eq!(specs.len(), 2);
    validate_plugin_contracts_with_producers(&specs, &["step.done".into()])
        .expect("parallel plugin contracts must validate cleanly");

    let provider_manifest: PluginManifest = parse_toml_str(provider_toml).unwrap();
    assert_eq!(provider_manifest.models.len(), 1);
    assert_eq!(provider_manifest.models[0].name, "litmus");
    assert_eq!(provider_manifest.models[0].schemes, vec!["litmus"]);

    let provider = specs.iter().find(|s| s.name == "litmus_provider").expect("litmus_provider");
    assert!(provider.allowed.allows(Capability::Models));
    assert!(provider.allowed.allows(Capability::Tools));
    assert_eq!(provider.tools.len(), 1);
    assert_eq!(provider.tools[0].door.as_deref(), Some(DoorClass::Read.as_str()));

    let notes = specs.iter().find(|s| s.name == "litmus_notes").expect("litmus_notes");
    assert!(notes.allowed.allows(Capability::Tables));
    assert!(notes.allowed.allows(Capability::EventsEmit));
    assert_eq!(notes.emit_allow, vec!["litmus_notes.saved"]);
    assert_eq!(notes.tables.len(), 1);
    assert_eq!(notes.tables[0].name, "litmus_notes");
    assert_eq!(notes.tools.len(), 1);
    assert_eq!(notes.tools[0].door.as_deref(), Some(DoorClass::TwoWay.as_str()));
    assert_eq!(notes.callbacks.len(), 1);
    assert_eq!(notes.callbacks[0].state, StateView::Meta);

    // 5. Discover & parse Agent C's UI `pane.toml` slice into `WidgetDecl` via `parse_toml_str`.
    fn collect_pane_decls(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            let p = entry.path();
            if p.is_dir() {
                collect_pane_decls(&p, out);
            } else if p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                let lc = n.to_ascii_lowercase();
                lc == "pane.toml" || lc.ends_with(".pane.toml")
            }) {
                out.push(p);
            }
        }
    }
    let mut discovered = Vec::new();
    collect_pane_decls(&root.join("panes"), &mut discovered);
    discovered.sort();
    assert_eq!(discovered.len(), 1, "expected 1 discovered pane.toml");
    let pane_raw = std::fs::read_to_string(&discovered[0]).unwrap();
    let mut decl: WidgetDecl = parse_toml_str(&pane_raw).unwrap();
    if decl.kind.trim().is_empty() {
        let fname = discovered[0].file_name().and_then(|n| n.to_str()).unwrap_or_default();
        decl.kind = fname
            .strip_suffix(".pane.toml")
            .or_else(|| {
                discovered[0].parent().and_then(Path::file_name).and_then(|n| n.to_str())
            })
            .unwrap_or_default()
            .to_string();
    }
    assert!(decl.entry.is_none());
    assert_eq!(decl.kind, "litmus_board");
    assert_eq!(decl.title, "Litmus Notes Board");
    assert_eq!(decl.infer_mode(), WidgetMode::Spec);
    assert!(decl.has_target());
    assert_eq!(decl.tables, vec![notes.tables[0].name.clone()]);
}

#[test]
fn doctor_gates_reject_seeded_vendor_url_missing_door_and_hot_full_state() {
    if !Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipping doctor.sh subprocess check: python3 unavailable in sandbox");
        return;
    }
    let Some(doctor_sh) = find_doctor_sh() else {
        panic!("could not locate tools/verify/doctor.sh for negative gate self-test");
    };
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path();

    // Minimal workspace skeleton accepted by doctor.sh Stage 0 preamble.
    std::fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers = [\"core\", \"imp\", \"packages/*\"]\n",
    )
    .unwrap();
    let vdir = root.join("tools/verify");
    std::fs::create_dir_all(&vdir).unwrap();
    let scratch_doctor = vdir.join("doctor.sh");
    std::fs::copy(&doctor_sh, &scratch_doctor).unwrap();
    std::fs::copy(
        doctor_sh.with_file_name("_js_minify.py"),
        vdir.join("_js_minify.py"),
    )
    .unwrap();
    for name in ["compile.sh", "test.sh", "mutants.sh", "README.md"] {
        std::fs::write(vdir.join(name), "#!/usr/bin/env bash\nexit 0\n").unwrap();
    }
    // Provide a hermetic `cargo` stub in a scratch bin dir so the test runs identically on Forge.
    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let cargo_stub = bin_dir.join("cargo");
    let cargo_tmp = bin_dir.join(format!(".cargo.tmp.{}", std::process::id()));
    std::fs::write(&cargo_tmp, "#!/usr/bin/env bash\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cargo_tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&scratch_doctor, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::rename(&cargo_tmp, &cargo_stub).unwrap();
    std::fs::create_dir_all(root.join("core/src")).unwrap();
    std::fs::write(
        root.join("core/README.md"),
        "# core\npackages/README.md imp/README.md src/lib.rs\n",
    )
    .unwrap();
    std::fs::write(root.join("core/Cargo.toml"), "[package]\nname = \"impromptu_core\"\n").unwrap();
    std::fs::write(
        root.join("core/src/lib.rs"),
        "pub trait Plugin {}\npub enum StateView { None, Full }\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("core/src/plugin")).unwrap();
    std::fs::write(
        root.join("core/src/plugin/protocol.rs"),
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("imp/src")).unwrap();
    std::fs::write(
        root.join("imp/README.md"),
        "# imp\ncore/README.md packages/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n",
    )
    .unwrap();
    std::fs::write(root.join("imp/Cargo.toml"), "[package]\nname = \"impromptu\"\n").unwrap();
    std::fs::create_dir_all(root.join("packages/bad_slice/src")).unwrap();
    std::fs::create_dir_all(root.join("packages/bad_slice/tests")).unwrap();
    std::fs::write(root.join("packages/bad_slice/tests/smoke.rs"), "#[test] fn ok() {}\n")
        .unwrap();
    std::fs::write(
        root.join("packages/README.md"),
        "# plugins\npackages/bad_slice/ Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker Skills Console Telemetry Tracing Tape\n",
    )
    .unwrap();
    std::fs::write(root.join("packages/bad_slice/README.md"), "# bad_slice\n").unwrap();
    std::fs::write(
        root.join("packages/bad_slice/Cargo.toml"),
        "[package]\nname = \"bad_slice\"\n",
    )
    .unwrap();

    // Seed violation #1 (#11b): hardcoded vendor URL inside a quoted string (proves quote-aware comment strip).
    std::fs::create_dir_all(root.join("clients/web/features/bad_vendor")).unwrap();
    std::fs::write(
        root.join("clients/web/features/bad_vendor/view.ts"),
        "export const ENDPOINT = \"https://api.openai.com/v1\"; // trailing comment\n",
    )
    .unwrap();

    // Seed violations #2 & #3 (#11d missing tool door, #11e hot-path state = "full").
    std::fs::write(
        root.join("packages/bad_slice/plugin.toml"),
        r#"name = "bad_slice"
rpc_version = 1
cmd = ["sh", "-c", "true"]

[capabilities]
allow = ["tools", "events.observe"]

[[tools]]
name = "unclassified_tool"
description = "Missing explicit door"

[[callbacks]]
pattern = "step.done"
mode = "observe"
state = "full"
"#,
    )
    .unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let test_path = format!("{}:{orig_path}", bin_dir.display());
    let out = Command::new("bash")
        .env("PATH", test_path)
        .arg(&scratch_doctor)
        .arg("--strict")
        .arg("--root")
        .arg(root)
        .output()
        .expect("failed to execute tools/verify/doctor.sh");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "doctor.sh --strict must fail on seeded violations:\n{combined}");
    assert!(
        combined.contains("[boundary-provider-neutral]"),
        "expected #11b boundary-provider-neutral violation for quoted https:// URL:\n{combined}"
    );
    assert!(
        combined.contains("[plugin-manifest-sync]"),
        "expected #11d plugin-manifest-sync violation for missing tool door:\n{combined}"
    );
    assert!(
        combined.contains("[perf-callback-state-view]"),
        "expected #11e perf-callback-state-view violation for hot-path state=\"full\":\n{combined}"
    );
}

#[test]
fn workspace_manifest_uses_plugins_glob_for_zero_collision_plugin_addition() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let Some(repo_root) = manifest_dir.parent() else {
        return;
    };
    let root_cargo = repo_root.join("Cargo.toml");
    if !root_cargo.is_file() {
        return;
    }
    let cargo_txt = std::fs::read_to_string(&root_cargo).unwrap();
    assert!(
        cargo_txt.contains("\"packages/*\""),
        "Root Cargo.toml must declare \"packages/*\" workspace glob so new plugins do not collide on Cargo.toml"
    );
}

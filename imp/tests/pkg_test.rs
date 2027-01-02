//! Behavioral tests for `imp/src/pkg/` (`Packages W3.2a`, `T-PKG-05`–`T-PKG-09`,
//! `T-PKG-11`, `T-PKG-12`, `T-PKG-15`).

use clap::{CommandFactory, Parser};
use impromptu::pkg::archive::{write_sealed_archive, PackOpts};
use impromptu::pkg::verify::{
    validate_package_dir, validate_policy_overlay_json, verify_installed_package,
    ImpUiManifestValidator, ValidateOpts,
};
use impromptu::pkg::{
    check_package_codegen_freshness, disable_target, emit_mvp_plugins_json, enable_target,
    generate_dts_from_schema, generate_package_types, init_package, install_package, list_packages,
    read_deprecated_schemas, read_lockfile, uninstall_package, write_lockfile_atomic,
    DeprecatedSchemasFile, InitOpts, InstallOpts, PkgPaths, StorePolicyAndStoreSeeder, ToggleOpts,
    UninstallOpts,
};
use impromptu::cli::PkgCommand;
use impromptu::store_seed::{build_oss_policy_bundle, compose_policy_docs, DEFAULT_SEED_PROFILE};
use impromptu::{AgentCli, EngineCommand};
use impromptu_core::pkg::{
    parse_package_manifest_str, sha256_hex_bytes, PkgError, PkgErrorCode, PolicyAndStoreSeeder,
    PolicySeedReport, PolicySeedRequest, ProtocolSeedRequest, TrustRing, ViewClassSeedRequest,
};
use impromptu_core::RefFut;
use impromptu_store::policy::{
    apply_bundle_overlay_strict, is_deprecated_node_schema, parse_policy_overlay_value,
    recompose_and_commit_policy_cas, DeprecatedSchemasDoc, PolicyDocBundle, PolicyGraphSchemaDoc,
    PolicyOverlayEntry, POLICY_GRAPH_SCHEMA,
};
use impromptu_store::{in_memory_store, Caller, CommitOp, Handle, OMITTED_ACTOR};
use impromptu_ui::static_host::{StaticUiConfig, StaticUiHost};
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

fn write_file(path: &Path, content: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, content).unwrap();
}

fn create_race_fixture(root: &Path, version: &str) {
    write_file(
        &root.join("package.toml"),
        &format!(
            r#"schema_version = 2
name = "race"
version = "{version}"
kind = "package"
namespace = "race"
description = "Blinded k-way candidate race protocol."
license = "Apache-2.0"
min_imp_version = "0.0.1"

[provides]
items = [
  "protocol:race@1",
  "schema:race.summary@1",
]

[requires]
items = ["contract:agent_runtime@1"]

[slots.protocol]
instructions = "protocol/PROTOCOL.md"
coordinator = "protocol/coordinator/plugin.toml"
owns_commands = ["race.select_winner", "race.cancel"]

[slots.ui]
manifest = "ui/plugin.toml"
protocol_refs = ["race@1"]
types_out = "ui/types.gen.d.ts"
requires_tier1_fallback = true

[[slots.tool]]
id = "bench"
manifest = "tool/bench/plugin.toml"

[[slots.skill]]
id = "race"
path = "skill/race/SKILL.md"

[[slots.state]]
id = "schemas"
schemas = ["state/schemas/summary.schema.json"]
"#
        ),
    );
    write_file(
        &root.join("protocol/PROTOCOL.md"),
        "# Race Protocol\n\nAct according to blinded race rules.\n",
    );
    write_file(
        &root.join("protocol/coordinator/plugin.toml"),
        r#"name = "race_coord"
version = "1.0.0"
rpc_version = 1
scope = "store"
cmd = ["bin/race-coord"]

[capabilities]
allow = ["events.observe", "events.emit", "tables"]
emit_allow = ["race.*"]
write_tables = ["race_rollups"]
"#,
    );
    write_file(&root.join("protocol/coordinator/bin/race-coord"), "#!/bin/sh\nexit 0\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            root.join("protocol/coordinator/bin/race-coord"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    write_file(
        &root.join("ui/plugin.toml"),
        r#"name = "race"
version = "1.0.0"
rpc_version = 1

[capabilities]
allow = ["widgets"]

[ui]
entry = "ui/dist/board.js"
styles = ["ui/board.css"]

[[ui.blocks]]
kind = "race.board"
title = "Race Leaderboard"
description = "Compare blinded candidates."
icon = "flag"
cardinality = "singleton_per_target"

[ui.blocks.capabilities]
capabilities = ["ui.read", "state.read:race", "state.write:race", "plugin.action:race.select_winner"]
reads = ["ac.scope", "race:summary"]
writes = ["ac.move:race", "agent_command:race.select_winner"]

[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
display_modes = ["inline", "pane"]
size_slots = ["sm", "md"]
offline = "snapshot"
spec_ref = "ui/race.view.json"

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane", "drawer"]
offline = "online_only"
entry = "ui/dist/board.js"

[[ui.pages]]
id = "race"
title = "Races"
description = "Open races."
icon = "flag"
nav = "primary"
mode = "frame"
layout = "pane"
frame_entry = "ui/dist/board.js"
params = ["scope"]
"#,
    );
    write_file(&root.join("ui/dist/board.js"), "// race frame\n");
    write_file(&root.join("ui/board.css"), "body { margin: 0; }\n");
    write_file(
        &root.join("ui/race.view.json"),
        &serde_json::to_string_pretty(&json!({
            "v": 1,
            "title": "Race",
            "sources": { "summary": { "read": "nodes", "kind": "race.summary" } },
            "atoms": []
        }))
        .unwrap(),
    );
    write_file(
        &root.join("tool/bench/plugin.toml"),
        r#"name = "race_tool_bench"
version = "1.0.0"
rpc_version = 1
cmd = ["bin/race-bench"]

[capabilities]
allow = ["tools"]

[[tools]]
name = "race_bench_run"
description = "Run deterministic benchmark."
door = "read"
timeout_ms = 30000
parameters = { type = "object", required = ["candidate_id", "suite"], additionalProperties = false, properties = { candidate_id = { type = "string" }, suite = { type = "string" } } }
"#,
    );
    write_file(&root.join("tool/bench/bin/race-bench"), "#!/bin/sh\nexit 0\n");
    write_file(
        &root.join("skill/race/SKILL.md"),
        "---\nname: race\ndescription: Blinded k-way race workflow.\n---\n\n# Race\n",
    );
    write_file(
        &root.join("state/schemas/summary.schema.json"),
        &serde_json::to_string_pretty(&json!({
            "$defs": {
                "Candidate/Score": {
                    "type": "object",
                    "required": ["id", "score"],
                    "additionalProperties": false,
                    "properties": {
                        "id": { "type": "string" },
                        "score": { "type": "number", "minimum": 0, "maximum": 100 }
                    }
                }
            },
            "type": "object",
            "required": ["winner", "candidates"],
            "additionalProperties": false,
            "properties": {
                "winner": { "type": ["string", "null"] },
                "candidates": {
                    "type": "array",
                    "items": { "$ref": "#/$defs/Candidate~1Score" }
                }
            }
        }))
        .unwrap(),
    );

    let raw = fs::read_to_string(root.join("package.toml")).unwrap();
    let parsed = parse_package_manifest_str(&raw).unwrap();
    generate_package_types(root, &parsed, None, false).unwrap();
}

#[test]
fn codegen_is_deterministic_rejects_adversarial_schemas_and_catches_stale_dts() {
    let tmp = tempfile::tempdir().unwrap();
    let pkg_a = tmp.path().join("pkg_a");
    let pkg_b = tmp.path().join("pkg_b");
    create_race_fixture(&pkg_a, "1.0.0");
    create_race_fixture(&pkg_b, "1.0.0");

    // Shuffle JSON keys in pkg_b's summary.schema.json and verify identical ui/types.gen.d.ts.
    let shuffled = json!({
        "properties": {
            "candidates": {
                "items": { "$ref": "#/$defs/Candidate~1Score" },
                "type": "array"
            },
            "winner": { "type": ["string", "null"] }
        },
        "additionalProperties": false,
        "required": ["winner", "candidates"],
        "type": "object",
        "$defs": {
            "Candidate/Score": {
                "additionalProperties": false,
                "properties": {
                    "score": { "maximum": 100, "minimum": 0, "type": "number" },
                    "id": { "type": "string" }
                },
                "required": ["id", "score"],
                "type": "object"
            }
        }
    });
    write_file(
        &pkg_b.join("state/schemas/summary.schema.json"),
        &serde_json::to_string(&shuffled).unwrap(),
    );
    let parsed_b = parse_package_manifest_str(&fs::read_to_string(pkg_b.join("package.toml")).unwrap()).unwrap();
    generate_package_types(&pkg_b, &parsed_b, None, false).unwrap();

    let dts_a = fs::read_to_string(pkg_a.join("ui/types.gen.d.ts")).unwrap();
    let dts_b = fs::read_to_string(pkg_b.join("ui/types.gen.d.ts")).unwrap();
    assert_eq!(dts_a, dts_b, "shuffled JSON keys must yield byte-identical .d.ts");
    assert!(!dts_a.contains('\r'), "LF endings required");
    assert!(!dts_a.contains("export function") && !dts_a.contains("export const"), "zero runtime JS");
    assert!(dts_a.contains("// source-sha256: "));
    assert!(dts_a.contains("export type SummaryCandidateScore = "));
    assert!(!dts_a.contains("SummaryCandidate1Score"), "RFC 6901 ~1 must unescape without duplicate drifted alias");
    assert!(dts_a.contains("readonly candidates: readonly SummaryCandidateScore[];"));
    assert!(dts_a.contains("export interface Summary"));
    assert!(dts_a.contains("export interface RaceBenchRunParams"));
    assert!(dts_a.contains("export interface RaceToolParams"));
    assert!(dts_a.contains("export type RaceProtocolRef = 'race@1';"));

    // Combined `allOf` + `type: "object", properties: ...` preserves both constraints (`P1-5b`).
    let combined = json!({
        "$defs": { "Base": { "type": "object", "properties": { "id": { "type": "string" } } } },
        "allOf": [{ "$ref": "#/$defs/Base" }],
        "type": "object",
        "required": ["extra"],
        "properties": { "extra": { "type": "number" } }
    });
    let combined_dts = generate_dts_from_schema("Combined", &serde_json::to_vec(&combined).unwrap()).unwrap();
    assert!(
        combined_dts.contains("(CombinedBase) & { readonly extra: number; }"),
        "unexpected combined_dts:\n{combined_dts}"
    );

    // Colliding def PascalCase names fail closed E_PKG_SCHEMA_INVALID (`P1-5b`).
    let collide = json!({
        "$defs": {
            "foo_bar": { "type": "string" },
            "foo-bar": { "type": "number" }
        },
        "$ref": "#/$defs/foo_bar"
    });
    let col_err = generate_dts_from_schema("Col", &serde_json::to_vec(&collide).unwrap()).unwrap_err();
    assert_eq!(col_err.code, PkgErrorCode::SchemaInvalid);

    // Mutate 1 char of ui/types.gen.d.ts -> E_PKG_CODEGEN_STALE in validate --strict!
    let mut tampered = dts_a.clone();
    tampered.push_str("// drift\n");
    fs::write(pkg_a.join("ui/types.gen.d.ts"), tampered).unwrap();
    let parsed_a = parse_package_manifest_str(&fs::read_to_string(pkg_a.join("package.toml")).unwrap()).unwrap();
    let err = check_package_codegen_freshness(&pkg_a, &parsed_a).unwrap_err();
    assert_eq!(err.code, PkgErrorCode::CodegenStale);

    let strict_err = validate_package_dir(
        &pkg_a,
        &ValidateOpts { strict: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .unwrap_err();
    assert_eq!(strict_err.code, PkgErrorCode::CodegenStale);

    // Adversarial schemas must fail closed with E_PKG_SCHEMA_INVALID (`T-PKG-12`):
    let adversarial_cases: Vec<(&str, Value)> = vec![
        ("pattern", json!({ "type": "string", "pattern": "^[a-z]+$" })),
        ("format", json!({ "type": "string", "format": "email" })),
        ("not", json!({ "not": { "type": "null" } })),
        ("if_then_else", json!({ "if": { "type": "string" }, "then": { "type": "string" } })),
        ("external_ref", json!({ "$ref": "https://example.com/schema.json" })),
        ("cyclic_ref", json!({ "$defs": { "A": { "$ref": "#/$defs/B" }, "B": { "$ref": "#/$defs/A" } }, "$ref": "#/$defs/A" })),
        ("__proto__", json!({ "type": "object", "properties": { "__proto__": { "type": "string" } } })),
    ];
    for (label, schema) in adversarial_cases {
        let bytes = serde_json::to_vec(&schema).unwrap();
        let err = generate_dts_from_schema("Adv", &bytes).unwrap_err();
        assert_eq!(err.code, PkgErrorCode::SchemaInvalid, "case '{label}' must fail E_PKG_SCHEMA_INVALID");
    }

    // 20-level acyclic diamond allOf (> 4,096 evaluation steps) -> E_PKG_SCHEMA_INVALID.
    let mut defs = serde_json::Map::new();
    defs.insert("L0".into(), json!({ "type": "object", "properties": { "x": { "type": "string" } } }));
    for lvl in 1..=14 {
        let prev = format!("#/$defs/L{}", lvl - 1);
        defs.insert(format!("L{lvl}"), json!({ "allOf": [{ "$ref": prev }, { "$ref": prev }] }));
    }
    let diamond = json!({ "$defs": defs, "$ref": "#/$defs/L14" });
    let diamond_err = generate_dts_from_schema("Diamond", &serde_json::to_vec(&diamond).unwrap()).unwrap_err();
    assert_eq!(diamond_err.code, PkgErrorCode::SchemaInvalid);
}

#[tokio::test]
async fn atomic_install_upgrade_uninstall_requires_and_per_slot_toggles() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "# operator comment preserved\n[ui]\nport = 7700\n").unwrap();
    let paths = PkgPaths::resolve(Some(&cfg_path));

    let src_v1 = tmp.path().join("src_race_v1");
    create_race_fixture(&src_v1, "1.0.0");
    let tgz_v1 = tmp.path().join("race-1.0.0.tar.gz");
    let parsed_v1 = parse_package_manifest_str(&fs::read_to_string(src_v1.join("package.toml")).unwrap()).unwrap();
    let pack1 = write_sealed_archive(
        &src_v1,
        &parsed_v1,
        &PackOpts { out_path: Some(tgz_v1.clone()), reproducible: true, ..Default::default() },
    )
    .unwrap();

    // Missing UiManifestValidator hook fails closed (`T-PKG-03`).
    let hook_err = validate_package_dir(&src_v1, &ValidateOpts::default(), None, None).unwrap_err();
    assert_eq!(hook_err.code, PkgErrorCode::SlotViolation);

    // Install v1 archive -> single-directory under packages/race/, zero sibling scatter.
    let rep1 = install_package(
        &paths,
        &InstallOpts { source: tgz_v1.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    assert!(!rep1.upgraded && !rep1.already_installed);
    assert_eq!(rep1.ring, TrustRing::Ring2);
    assert_eq!(rep1.package_sha256, pack1.package_sha256);
    assert!(paths.package_dir("race").join("package.toml").is_file());
    assert!(!paths.config_root.join("skills").exists());
    assert!(paths.mvp_plugins_path.is_file());

    let cfg_raw = fs::read_to_string(&cfg_path).unwrap();
    assert!(cfg_raw.contains("# operator comment preserved"), "comments preserved");

    // Idempotent re-install of exact same package_sha256.
    let rep_idem = install_package(
        &paths,
        &InstallOpts { source: tgz_v1.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    assert!(rep_idem.already_installed);

    // Install dependent package `alpha` requiring `protocol:race@1`.
    let alpha_src = tmp.path().join("alpha_src");
    write_file(
        &alpha_src.join("package.toml"),
        r#"schema_version = 2
name = "alpha"
version = "0.1.0"
kind = "package"
namespace = "alpha"
description = "Depends on race."

[requires]
items = ["protocol:race@1"]

[[slots.skill]]
id = "alpha"
path = "skill/alpha/SKILL.md"
"#,
    );
    write_file(
        &alpha_src.join("skill/alpha/SKILL.md"),
        "---\nname: alpha\ndescription: Alpha skill.\n---\n\n# Alpha\n",
    );
    install_package(
        &paths,
        &InstallOpts { source: alpha_src.display().to_string(), yes: true, local: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();

    // Uninstalling `race` without --cascade must fail E_PKG_REQUIRED_BY.
    let req_err = uninstall_package(
        &paths,
        &UninstallOpts { name: "race".into(), yes: true, ..Default::default() },
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(req_err.code, PkgErrorCode::RequiredBy);
    assert!(paths.package_dir("race").is_dir(), "race must remain intact on E_PKG_REQUIRED_BY");

    // Per-slot disable `race/ui` keeps `race/tool/bench` enabled in config & list output.
    disable_target(&paths, "race/ui", &ToggleOpts::default()).unwrap();
    let list_after_slot = list_packages(&paths).unwrap();
    let race_entry = list_after_slot.packages.iter().find(|p| p.name == "race").unwrap();
    assert!(race_entry.enabled);
    assert_eq!(race_entry.slots.get("ui"), Some(&false));
    assert_eq!(race_entry.slots.get("tool/bench"), Some(&true));
    enable_target(&paths, "race/ui", &ToggleOpts::default()).unwrap();

    // Upgrade `race` 1.0.0 -> 1.1.0.
    let src_v2 = tmp.path().join("src_race_v2");
    create_race_fixture(&src_v2, "1.1.0");
    let tgz_v2 = tmp.path().join("race-1.1.0.tar.gz");
    let parsed_v2 = parse_package_manifest_str(&fs::read_to_string(src_v2.join("package.toml")).unwrap()).unwrap();
    write_sealed_archive(
        &src_v2,
        &parsed_v2,
        &PackOpts { out_path: Some(tgz_v2.clone()), reproducible: true, ..Default::default() },
    )
    .unwrap();
    let rep2 = install_package(
        &paths,
        &InstallOpts { source: tgz_v2.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    assert!(rep2.upgraded && rep2.version == "1.1.0");

    // Lockfile round-trip check.
    let lock = read_lockfile(&paths.lockfile_path).unwrap();
    assert_eq!(lock.package.len(), 2);
    assert_eq!(lock.package[0].name, "alpha");
    assert_eq!(lock.package[1].name, "race");
    assert_eq!(lock.package[1].version, "1.1.0");

    // Cascade uninstall removes `alpha` + `race` and cleans packages.lock.toml.
    let un = uninstall_package(
        &paths,
        &UninstallOpts { name: "race".into(), yes: true, cascade: true, ..Default::default() },
        None,
    )
    .await
    .unwrap();
    assert_eq!(un.removed_packages, vec!["alpha", "race"]);
    assert!(!paths.package_dir("race").exists());
    assert!(!paths.package_dir("alpha").exists());
    assert!(read_lockfile(&paths.lockfile_path).unwrap().package.is_empty());
}

#[test]
fn reproducible_pack_and_tamper_detection_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("race_src");
    create_race_fixture(&src, "1.0.0");
    let parsed = parse_package_manifest_str(&fs::read_to_string(src.join("package.toml")).unwrap()).unwrap();

    let tgz1 = tmp.path().join("out1.tar.gz");
    let tgz2 = tmp.path().join("out2.tar.gz");
    let r1 = write_sealed_archive(
        &src,
        &parsed,
        &PackOpts { out_path: Some(tgz1.clone()), reproducible: true, ..Default::default() },
    )
    .unwrap();
    let r2 = write_sealed_archive(
        &src,
        &parsed,
        &PackOpts { out_path: Some(tgz2.clone()), reproducible: true, ..Default::default() },
    )
    .unwrap();
    assert_eq!(r1.package_sha256, r2.package_sha256);
    assert_eq!(fs::read(&tgz1).unwrap(), fs::read(&tgz2).unwrap(), "reproducible .tar.gz must be byte-identical");

    // Flipping executable bit changes package_sha256 (`T-PKG-15`).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            src.join("protocol/coordinator/bin/race-coord"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        let r3 = write_sealed_archive(
            &src,
            &parsed,
            &PackOpts { out_path: Some(tmp.path().join("out3.tar.gz")), reproducible: true, ..Default::default() },
        )
        .unwrap();
        assert_ne!(r1.package_sha256, r3.package_sha256);
    }

    // Install Ring2 archive, then tamper disk files and verify E_PKG_DIGEST_MISMATCH.
    let cfg_path = tmp.path().join("cfg/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(install_package(
        &paths,
        &InstallOpts { source: tgz1.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    ))
    .unwrap();
    verify_installed_package(&paths, "race").unwrap();

    // Tamper 1 byte of ui/dist/board.js
    let board_path = paths.package_dir("race").join("ui/dist/board.js");
    let orig_board = fs::read(&board_path).unwrap();
    fs::write(&board_path, b"// tampered!\n").unwrap();
    assert_eq!(verify_installed_package(&paths, "race").unwrap_err().code, PkgErrorCode::DigestMismatch);
    fs::write(&board_path, orig_board).unwrap();

    // Unexpected extra file on disk -> E_PKG_DIGEST_MISMATCH
    fs::write(paths.package_dir("race").join("extra.txt"), b"unlisted").unwrap();
    assert_eq!(verify_installed_package(&paths, "race").unwrap_err().code, PkgErrorCode::DigestMismatch);
    fs::remove_file(paths.package_dir("race").join("extra.txt")).unwrap();

    // P1-2: Injected ignored-dir file (`target/payload`, `__pycache__/x.pyc`) must NOT bypass sealed verification!
    fs::create_dir_all(paths.package_dir("race").join("target")).unwrap();
    fs::write(paths.package_dir("race").join("target/payload"), b"sneaky").unwrap();
    assert_eq!(verify_installed_package(&paths, "race").unwrap_err().code, PkgErrorCode::DigestMismatch);
    fs::remove_dir_all(paths.package_dir("race").join("target")).unwrap();
    verify_installed_package(&paths, "race").unwrap();
}

#[tokio::test]
async fn r1_p1_guards_traversal_unsealed_dir_sha256_pin_and_cascade_builtin_preserve() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));

    // P1-1: Crafted `../escape` in packages.lock.toml fails closed on read_lockfile and uninstall.
    fs::create_dir_all(paths.packages_dir.join("escape")).unwrap();
    write_file(
        &paths.lockfile_path,
        &format!(
            "schema_version = 1\n\n[[package]]\nname = \"../escape\"\nversion = \"1.0.0\"\nnamespace = \"esc\"\nring = \"ring2\"\nsource = \"local:/tmp\"\ntarget = \"any\"\npackage_sha256 = \"{}\"\ninstalled_at_ms = 1\n",
            "a".repeat(64)
        ),
    );
    assert_eq!(read_lockfile(&paths.lockfile_path).unwrap_err().code, PkgErrorCode::ManifestInvalid);
    assert_eq!(
        uninstall_package(&paths, &UninstallOpts { name: "../escape".into(), yes: true, ..Default::default() }, None)
            .await
            .unwrap_err()
            .code,
        PkgErrorCode::ManifestInvalid
    );
    fs::remove_file(&paths.lockfile_path).unwrap();

    // P1-3: Unsealed Ring2 dir install + --local --sha256 pin verify cleanly.
    let unsealed = tmp.path().join("unsealed_dir");
    write_file(
        &unsealed.join("package.toml"),
        "schema_version = 2\nname = \"unsealed\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"unsealed\"\ndescription = \"Unsealed\"\n[[slots.skill]]\nid = \"u\"\npath = \"skill/u/SKILL.md\"\n",
    );
    write_file(&unsealed.join("skill/u/SKILL.md"), "---\nname: u\ndescription: U.\n---\n# U\n");
    let rep_unsealed = install_package(
        &paths,
        &InstallOpts { source: unsealed.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    assert_eq!(rep_unsealed.ring, TrustRing::Ring2);
    verify_installed_package(&paths, "unsealed").unwrap();

    // Wrong --sha256 pin on --local install fails E_PKG_DIGEST_MISMATCH; matching pin succeeds!
    assert_eq!(
        install_package(
            &paths,
            &InstallOpts {
                source: unsealed.display().to_string(),
                yes: true,
                local: true,
                sha256_pin: Some("0".repeat(64)),
                ..Default::default()
            },
            Some(&ImpUiManifestValidator),
            None,
        )
        .await
        .unwrap_err()
        .code,
        PkgErrorCode::DigestMismatch
    );
    let rep_local = install_package(
        &paths,
        &InstallOpts {
            source: unsealed.display().to_string(),
            yes: true,
            local: true,
            force: true,
            sha256_pin: Some(rep_unsealed.package_sha256.clone()),
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    assert_eq!(rep_local.ring, TrustRing::Ring3a);
    verify_installed_package(&paths, "unsealed").unwrap();

    // P1-4: `--cascade` uninstall of `prov` removes `dep_on_prov` without touching `gamma` (requires builtin contract:store@1).
    let prov = tmp.path().join("prov");
    write_file(
        &prov.join("package.toml"),
        "schema_version = 2\nname = \"prov\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"prov\"\ndescription = \"Prov\"\n[provides]\nitems = [\"protocol:prov@1\"]\n[slots.protocol]\ninstructions = \"protocol/PROTOCOL.md\"\n",
    );
    write_file(&prov.join("protocol/PROTOCOL.md"), "# Prov\n");
    let dep = tmp.path().join("dep_on_prov");
    write_file(
        &dep.join("package.toml"),
        "schema_version = 2\nname = \"dep-on-prov\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"dep_on_prov\"\ndescription = \"Dep\"\n[requires]\nitems = [\"protocol:prov@1\"]\n[[slots.skill]]\nid = \"d\"\npath = \"skill/d/SKILL.md\"\n",
    );
    write_file(&dep.join("skill/d/SKILL.md"), "---\nname: d\ndescription: D.\n---\n# D\n");
    let gamma = tmp.path().join("gamma");
    write_file(
        &gamma.join("package.toml"),
        "schema_version = 2\nname = \"gamma\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"gamma\"\ndescription = \"Gamma\"\n[requires]\nitems = [\"contract:store@1\"]\n[[slots.skill]]\nid = \"g\"\npath = \"skill/g/SKILL.md\"\n",
    );
    write_file(&gamma.join("skill/g/SKILL.md"), "---\nname: g\ndescription: G.\n---\n# G\n");

    for d in [&prov, &dep, &gamma] {
        install_package(
            &paths,
            &InstallOpts { source: d.display().to_string(), yes: true, local: true, ..Default::default() },
            Some(&ImpUiManifestValidator),
            None,
        )
        .await
        .unwrap();
    }
    let un = uninstall_package(
        &paths,
        &UninstallOpts { name: "prov".into(), yes: true, cascade: true, ..Default::default() },
        None,
    )
    .await
    .unwrap();
    assert_eq!(un.removed_packages, vec!["dep-on-prov", "prov"]);
    assert!(paths.package_dir("gamma").is_dir(), "unrelated gamma depending on builtin contract:store@1 must stay");
}

struct FailingViewSeeder {
    policy_calls: Arc<Mutex<Vec<Vec<String>>>>,
}

impl PolicyAndStoreSeeder for FailingViewSeeder {
    fn apply_policy_overlays<'a>(
        &'a self,
        req: &'a PolicySeedRequest,
    ) -> RefFut<'a, Result<PolicySeedReport, PkgError>> {
        let calls = self.policy_calls.clone();
        Box::pin(async move {
            let names: Vec<String> = req.overlays.iter().map(|o| o.namespace.clone()).collect();
            calls.lock().unwrap().push(names);
            Ok(PolicySeedReport::default())
        })
    }

    fn seed_protocol_snapshot<'a>(
        &'a self,
        req: &'a ProtocolSeedRequest,
    ) -> RefFut<'a, Result<String, PkgError>> {
        Box::pin(async move { Ok(format!("ac_proto:sha256:{}", req.sha256)) })
    }

    fn seed_view_class<'a>(
        &'a self,
        _req: &'a ViewClassSeedRequest,
    ) -> RefFut<'a, Result<(), PkgError>> {
        Box::pin(async move {
            Err(PkgError::at(PkgErrorCode::SchemaInvalid, "view_class", "simulated step 5(c) CAS failure"))
        })
    }

    fn archive_package_views<'a>(
        &'a self,
        _package_name: &'a str,
        _namespace: &'a str,
    ) -> RefFut<'a, Result<usize, PkgError>> {
        Box::pin(async move { Ok(0) })
    }
}

#[tokio::test]
async fn overlay_owner_gate_and_step_5c_rollback_hold() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    let src = tmp.path().join("ov_pkg");
    create_race_fixture(&src, "1.0.0");

    // Add policy_overlay to race package.toml
    let mut pkg_toml = fs::read_to_string(src.join("package.toml")).unwrap();
    pkg_toml = pkg_toml.replace(
        "coordinator = \"protocol/coordinator/plugin.toml\"",
        "coordinator = \"protocol/coordinator/plugin.toml\"\npolicy_overlay = \"protocol/custom.json\"",
    );
    write_file(&src.join("package.toml"), &pkg_toml);
    write_file(
        &src.join("protocol/custom.json"),
        &serde_json::to_string_pretty(&json!({
            "policy:graph_schema": {
                "nodes": [{ "kind": "race.entry", "id_prefix": "race:" }]
            }
        }))
        .unwrap(),
    );

    let calls = Arc::new(Mutex::new(Vec::new()));
    let seeder = FailingViewSeeder { policy_calls: calls.clone() };

    // Non-owner with --yes still fails E_PKG_OVERLAY_DENIED.
    let err = install_package(
        &paths,
        &InstallOpts { source: src.display().to_string(), yes: true, local: true, caller_is_owner: false, ..Default::default() },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, PkgErrorCode::OverlayDenied);

    // Owner install triggers step 5(b) ["race"], then 5(c) fails -> rolls back 5(b) to []!
    let err2 = install_package(
        &paths,
        &InstallOpts { source: src.display().to_string(), yes: true, local: true, caller_is_owner: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap_err();
    assert_eq!(err2.code, PkgErrorCode::SchemaInvalid);
    assert_eq!(*calls.lock().unwrap(), vec![vec!["race".to_string()], vec![]]);
    assert!(!paths.package_dir("race").exists());
}

#[test]
fn cli_parses_state_store_pkg_install_uninstall_init_status_and_end_to_end() {
    let root = AgentCli::command();
    assert!(root.find_subcommand("pkg").is_some(), "new imp pkg present");
    for removed in [
        "install", "uninstall", "init", "repl", "flywheel",
        "store", "setup", "scope", "emit", "internal",
    ] {
        assert!(root.find_subcommand(removed).is_none(), "removed top-level `imp {removed}` still present");
    }
    for present in ["status", "doctor", "state", "ui", "agent", "map", "test"] {
        let sub = root.find_subcommand(present).unwrap_or_else(|| panic!("imp {present} missing"));
        assert!(!sub.is_hide_set(), "imp {present} must be visible");
    }
    let serve = root.find_subcommand("serve").expect("hidden serve compat shim");
    assert!(serve.is_hide_set() && serve.find_subcommand("state").is_some());

    let state_cli = AgentCli::try_parse_from(["imp", "state", "--listen", "/tmp/s.sock"]).unwrap();
    assert!(matches!(state_cli.command, Some(EngineCommand::State(_))));

    let inst_cli = AgentCli::try_parse_from(["imp", "pkg", "install", "./race.tar.gz", "--yes"]).unwrap();
    assert!(matches!(inst_cli.command, Some(EngineCommand::Pkg { command: PkgCommand::Install(ref a) }) if a.yes && a.source == "./race.tar.gz"));

    let pkg_cg = AgentCli::try_parse_from(["imp", "pkg", "codegen", "./race", "--check"]).unwrap();
    assert!(matches!(pkg_cg.command, Some(EngineCommand::Pkg { command: PkgCommand::Codegen { check: true, .. } })));

    // End-to-end scaffold -> validate -> pack via imp/src/pkg/.
    let tmp = tempfile::tempdir().unwrap();
    let scaffold_dir = tmp.path().join("demo");
    let init_rep = init_package(&InitOpts {
        name: "demo".into(),
        namespace: Some("demo".into()),
        slots: vec!["protocol".into(), "ui".into(), "tool".into(), "skill".into(), "state".into()],
        ui_tier: "view".into(),
        dir: Some(scaffold_dir.clone()),
    })
    .unwrap();
    assert_eq!(init_rep.name, "demo");
    validate_package_dir(
        &scaffold_dir,
        &ValidateOpts { strict: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .unwrap();

    // Real `imp` binary smoke test for `imp pkg init`, `imp pkg validate --strict`,
    // `imp pkg pack --reproducible`, `imp install`, `imp pkg list`, `imp pkg verify`, `imp uninstall`.
    let imp_bin = agent_test_common::find_imp_binary();
    let cfg_home = tmp.path().join("xdg_cfg");
    let cfg_file = cfg_home.join("impromptu/config.toml");
    let pkg_dir = tmp.path().join("smoke");
    let out_init = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "init", "smoke", "--dir", pkg_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out_init.status.success(), "imp pkg init failed: {}", String::from_utf8_lossy(&out_init.stderr));
    let init_stdout = String::from_utf8_lossy(&out_init.stdout);
    assert!(
        init_stdout.contains("Initialized package 'smoke'") && !init_stdout.contains("v2 package"),
        "unexpected `imp pkg init` output: {init_stdout}"
    );
    let init_manifest = fs::read_to_string(pkg_dir.join("package.toml")).unwrap();
    assert!(
        init_manifest.contains("schema_version = 2"),
        "missing schema_version = 2:\n{init_manifest}"
    );
    assert!(
        init_manifest.contains("description = \"Starter Impromptu package for smoke.\""),
        "unexpected scaffolded description:\n{init_manifest}"
    );

    let out_val = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "check", pkg_dir.to_str().unwrap(), "--strict"])
        .output()
        .unwrap();
    assert!(out_val.status.success(), "imp pkg validate failed: {}", String::from_utf8_lossy(&out_val.stderr));

    let tgz_path = tmp.path().join("smoke.tar.gz");
    let out_pack = std::process::Command::new(&imp_bin)
        .args([
            "--config",
            cfg_file.to_str().unwrap(),
            "pkg",
            "pack",
            pkg_dir.to_str().unwrap(),
            "--reproducible",
            "--out",
            tgz_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out_pack.status.success(), "imp pkg pack failed: {}", String::from_utf8_lossy(&out_pack.stderr));

    let out_inst = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "install", tgz_path.to_str().unwrap(), "--yes", "--json"])
        .output()
        .unwrap();
    assert!(out_inst.status.success(), "imp install failed: {}", String::from_utf8_lossy(&out_inst.stderr));
    let inst_json: Value = serde_json::from_slice(&out_inst.stdout).unwrap();
    assert_eq!(inst_json["name"], "smoke");

    let out_ver = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "check", "--lock", "smoke"])
        .output()
        .unwrap();
    assert!(out_ver.status.success(), "imp pkg verify failed: {}", String::from_utf8_lossy(&out_ver.stderr));

    // `imp status <locked-pkg> --json` and `imp pkg list --json` report the installed package;
    // removed `imp pkg status` fails closed.
    let out_top_st = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "status", "smoke", "--json"])
        .output()
        .unwrap();
    assert!(out_top_st.status.success(), "imp status failed: {}", String::from_utf8_lossy(&out_top_st.stderr));
    let top_st_json: Value = serde_json::from_slice(&out_top_st.stdout).unwrap();
    assert_eq!(top_st_json["installed_count"], 1);
    let out_pkg_list = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "list", "--json"])
        .output()
        .unwrap();
    assert!(out_pkg_list.status.success(), "imp pkg list failed: {}", String::from_utf8_lossy(&out_pkg_list.stderr));
    let pkg_list_json: Value = serde_json::from_slice(&out_pkg_list.stdout).unwrap();
    assert!(pkg_list_json["packages"].as_array().unwrap().iter().any(|p| p["name"] == "smoke"));
    let out_pkg_st = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "status", "smoke", "--json"])
        .output()
        .unwrap();
    assert!(!out_pkg_st.status.success(), "removed `imp pkg status` must fail");

    let out_un = std::process::Command::new(&imp_bin)
        .args(["--config", cfg_file.to_str().unwrap(), "pkg", "uninstall", "smoke", "--yes"])
        .output()
        .unwrap();
    assert!(out_un.status.success(), "imp uninstall failed: {}", String::from_utf8_lossy(&out_un.stderr));
}

#[tokio::test]
async fn v1_imp_bundle_toml_and_legacy_kinds_fail_closed_with_empty_staging() {
    struct ZeroWriteSeeder {
        writes: Arc<Mutex<usize>>,
    }
    impl PolicyAndStoreSeeder for ZeroWriteSeeder {
        fn apply_policy_overlays<'a>(
            &'a self,
            _req: &'a PolicySeedRequest,
        ) -> RefFut<'a, Result<PolicySeedReport, PkgError>> {
            *self.writes.lock().unwrap() += 1;
            Box::pin(async { Ok(PolicySeedReport::default()) })
        }
        fn seed_protocol_snapshot<'a>(
            &'a self,
            _req: &'a ProtocolSeedRequest,
        ) -> RefFut<'a, Result<String, PkgError>> {
            *self.writes.lock().unwrap() += 1;
            Box::pin(async { Ok("unexpected".into()) })
        }
        fn seed_view_class<'a>(
            &'a self,
            _req: &'a ViewClassSeedRequest,
        ) -> RefFut<'a, Result<(), PkgError>> {
            *self.writes.lock().unwrap() += 1;
            Box::pin(async { Ok(()) })
        }
        fn archive_package_views<'a>(
            &'a self,
            _package_name: &'a str,
            _namespace: &'a str,
        ) -> RefFut<'a, Result<usize, PkgError>> {
            *self.writes.lock().unwrap() += 1;
            Box::pin(async { Ok(0) })
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("cfg/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    let writes = Arc::new(Mutex::new(0usize));
    let seeder = ZeroWriteSeeder { writes: writes.clone() };
    let assert_staging_empty = || {
        if paths.staging_dir.exists() {
            let entries: Vec<_> = fs::read_dir(&paths.staging_dir).unwrap().collect();
            assert!(entries.is_empty(), "expected empty .staging/, got {entries:?}");
        }
    };

    // 1. Legacy v1-only bundle dir (imp-bundle.toml schema_version = 1, no package.toml).
    let v1_only = tmp.path().join("v1_only");
    let skill_body = "---\nname: legacy\ndescription: Legacy.\n---\n";
    write_file(&v1_only.join("skills/legacy/SKILL.md"), skill_body);
    write_file(
        &v1_only.join("imp-bundle.toml"),
        &format!(
            "schema_version = 1\nname = \"legacy\"\nversion = \"0.1.0\"\nkind = \"skill\"\ncreated_at_ms = 0\n\n[[files]]\npath = \"skills/legacy/SKILL.md\"\nkind = \"skill\"\nsha256 = \"{}\"\nbytes = {}\n",
            sha256_hex_bytes(skill_body.as_bytes()),
            skill_body.len()
        ),
    );
    assert_eq!(
        impromptu::pkg::verify_sealed_package_dir(&v1_only, None, None, None).unwrap_err().code,
        PkgErrorCode::ManifestInvalid
    );
    let err = install_package(
        &paths,
        &InstallOpts { source: v1_only.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, PkgErrorCode::ManifestInvalid);
    assert_eq!(*writes.lock().unwrap(), 0);
    assert_staging_empty();

    // CLI `imp install` also fails closed with E_PKG_MANIFEST_INVALID and leaves .staging/ empty.
    let imp_bin = agent_test_common::find_imp_binary();
    let cli_out = Command::new(&imp_bin)
        .args(["--config", cfg_path.to_str().unwrap(), "pkg", "install", v1_only.to_str().unwrap(), "--yes"])
        .output()
        .unwrap();
    assert!(!cli_out.status.success());
    assert!(
        String::from_utf8_lossy(&cli_out.stderr).contains("E_PKG_MANIFEST_INVALID"),
        "stderr: {}",
        String::from_utf8_lossy(&cli_out.stderr)
    );
    assert_staging_empty();

    // 2. Valid schema_version = 2 package.toml paired with v1 schema_version or any removed v1 BundleKind.
    let src = tmp.path().join("race_src");
    create_race_fixture(&src, "1.0.0");
    let parsed = parse_package_manifest_str(&fs::read_to_string(src.join("package.toml")).unwrap()).unwrap();
    let tgz = tmp.path().join("race.tar.gz");
    write_sealed_archive(
        &src,
        &parsed,
        &PackOpts { out_path: Some(tgz.clone()), reproducible: true, ..Default::default() },
    )
    .unwrap();
    let unpacked = tmp.path().join("race_unpacked");
    impromptu::pkg::archive::extract_package_archive(&tgz, &unpacked).unwrap();
    let orig_bundle = fs::read_to_string(unpacked.join("imp-bundle.toml")).unwrap();

    let mut cases: Vec<(u32, &str)> = vec![(1, "package")];
    for kind in ["plugin", "skill", "layout", "theme", "widget", "session", "config", "mixed"] {
        cases.push((1, kind));
        cases.push((2, kind));
    }
    for (ver, kind) in cases {
        let mutated = orig_bundle
            .replacen("schema_version = 2", &format!("schema_version = {ver}"), 1)
            .replacen("kind = \"package\"", &format!("kind = \"{kind}\""), 1);
        fs::write(unpacked.join("imp-bundle.toml"), mutated).unwrap();
        assert_eq!(
            impromptu::pkg::verify_sealed_package_dir(&unpacked, Some(&parsed), None, None)
                .unwrap_err()
                .code,
            PkgErrorCode::ManifestInvalid,
            "verify schema_version={ver} kind={kind}"
        );
        let inst_err = install_package(
            &paths,
            &InstallOpts { source: unpacked.display().to_string(), yes: true, ..Default::default() },
            Some(&ImpUiManifestValidator),
            Some(&seeder),
        )
        .await
        .unwrap_err();
        assert_eq!(
            inst_err.code,
            PkgErrorCode::ManifestInvalid,
            "install schema_version={ver} kind={kind}"
        );
        assert_eq!(*writes.lock().unwrap(), 0);
        assert_staging_empty();
    }
    assert!(!paths.package_dir("race").exists());
    assert!(!paths.package_dir("legacy").exists());
}

#[tokio::test]
async fn adversarial_cycles_underscore_prefix_legacy_endpoint_and_missing_tier1_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));

    // 1. Underscore-prefix collision: `foo` installed -> `foo_bar` fails E_PKG_RESERVED_NAME.
    let foo_dir = tmp.path().join("foo");
    write_file(
        &foo_dir.join("package.toml"),
        "schema_version = 2\nname = \"foo\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"foo\"\ndescription = \"Foo\"\n[[slots.skill]]\nid = \"foo\"\npath = \"skill/foo/SKILL.md\"\n",
    );
    write_file(&foo_dir.join("skill/foo/SKILL.md"), "---\nname: foo\ndescription: Foo.\n---\n# Foo\n");
    install_package(
        &paths,
        &InstallOpts { source: foo_dir.display().to_string(), yes: true, local: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();

    let foo_bar_dir = tmp.path().join("foo_bar");
    write_file(
        &foo_bar_dir.join("package.toml"),
        "schema_version = 2\nname = \"foo-bar\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"foo_bar\"\ndescription = \"FooBar\"\n[[slots.skill]]\nid = \"fb\"\npath = \"skill/fb/SKILL.md\"\n",
    );
    write_file(&foo_bar_dir.join("skill/fb/SKILL.md"), "---\nname: fb\ndescription: FB.\n---\n# FB\n");
    let err = install_package(
        &paths,
        &InstallOpts { source: foo_bar_dir.display().to_string(), yes: true, local: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err.code, PkgErrorCode::ReservedName);

    // 2. Hard dependency cycle (`cyc_a` provides `tool:cyc_a@1` requires `tool:cyc_b@1`, `cyc_b` already installed requiring `tool:cyc_a@1` optional? No, hard cycle!).
    let cyc_a = tmp.path().join("cyc_a");
    write_file(
        &cyc_a.join("package.toml"),
        "schema_version = 2\nname = \"cyc-a\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"cyc_a\"\ndescription = \"A\"\n[provides]\nitems = [\"protocol:cyc_a@1\"]\n[requires]\nitems = [\"protocol:cyc_b@1\"]\n[slots.protocol]\ninstructions = \"protocol/PROTOCOL.md\"\n",
    );
    write_file(&cyc_a.join("protocol/PROTOCOL.md"), "# A\n");
    // Self-cycle via requires of own capability without already being satisfied? Let's test resolver cycle directly via DependencyNode:
    let cycle_nodes = vec![
        impromptu_core::pkg::PackageDepNode {
            name: "a".into(),
            provides: vec!["protocol:a@1".into()],
            requires: vec![impromptu_core::pkg::RequirementSpec {
                target: "protocol:b@1".into(),
                optional: false,
                default_provider: None,
                for_slots: vec![],
            }],
            enabled: true,
        },
        impromptu_core::pkg::PackageDepNode {
            name: "b".into(),
            provides: vec!["protocol:b@1".into()],
            requires: vec![impromptu_core::pkg::RequirementSpec {
                target: "protocol:a@1".into(),
                optional: false,
                default_provider: None,
                for_slots: vec![],
            }],
            enabled: true,
        },
    ];
    let cyc_err = impromptu_core::pkg::validate_dependency_graph(&cycle_nodes, &[]).unwrap_err();
    assert_eq!(cyc_err.code, PkgErrorCode::DepCycle);

    // 3. `imp.view@1` with legacy `rpc.endpoint` fails E_PKG_SCHEMA_INVALID.
    let bad_view = tmp.path().join("bad_view");
    create_race_fixture(&bad_view, "1.0.0");
    write_file(
        &bad_view.join("ui/race.view.json"),
        &serde_json::to_string_pretty(&json!({
            "v": 1,
            "title": "Bad",
            "sources": { "s": { "rpc": { "endpoint": "/api/legacy" } } },
            "atoms": []
        }))
        .unwrap(),
    );
    let view_err = validate_package_dir(
        &bad_view,
        &ValidateOpts::default(),
        Some(&ImpUiManifestValidator),
        None,
    )
    .unwrap_err();
    assert_eq!(view_err.code, PkgErrorCode::SchemaInvalid);
    let view_err_msg = view_err.to_string();
    assert!(
        view_err_msg.contains("package imp.view@1 specs") && !view_err_msg.contains("v2 imp.view@1"),
        "unexpected rpc.endpoint error: {view_err_msg}"
    );

    // 4. Control character in archive entry path fails E_PKG_ARCHIVE_UNSAFE.
    let bad_tar_gz = tmp.path().join("bad_ctrl.tar.gz");
    {
        use std::io::Write;
        let f = fs::File::create(&bad_tar_gz).unwrap();
        let mut gz = flate2::write::GzEncoder::new(f, flate2::Compression::default());
        let mut hdr = [0u8; 512];
        let name = b"bad\npath.txt";
        hdr[..name.len()].copy_from_slice(name);
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        hdr[124..136].copy_from_slice(b"00000000005\0");
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let cksum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
        let ck = format!("{cksum:06o}\0 ");
        hdr[148..156].copy_from_slice(ck.as_bytes());
        gz.write_all(&hdr).unwrap();
        let mut data = [0u8; 512];
        data[..5].copy_from_slice(b"evil\n");
        gz.write_all(&data).unwrap();
        gz.write_all(&[0u8; 1024]).unwrap();
        gz.finish().unwrap();
    }
    let tar_err = install_package(
        &paths,
        &InstallOpts { source: bad_tar_gz.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(tar_err.code, PkgErrorCode::ArchiveUnsafe);
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_static_ui_host(tmp_root: &Path, ui_dir: &Path) -> (ChildGuard, String) {
    let imp_bin = agent_test_common::find_imp_binary();
    let home = tmp_root.join("ui_home");
    let state = tmp_root.join("ui_state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let stderr_path = tmp_root.join("ui_stderr.log");
    let stderr_file = fs::File::create(&stderr_path).unwrap();

    let mut child = Command::new(&imp_bin)
        .args([
            "--output-format",
            "json",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--ui-dir",
            ui_dir.to_str().unwrap(),
        ])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", &state)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .expect("spawn imp ui");
    let stdout = child.stdout.take().expect("imp ui stdout");
    let guard = ChildGuard(child);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        if reader.read_line(&mut line).is_ok() && !line.trim().is_empty() {
            let _ = tx.send(line);
        }
    });
    let line = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|e| {
        let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
        panic!("timed out waiting for imp ui listening banner ({e}); stderr:\n{stderr}");
    });
    let banner: Value = serde_json::from_str(&line).expect("parse imp ui banner");
    assert_eq!(banner["event"], "listening", "{banner}");
    assert_eq!(banner["static_only"], true, "{banner}");
    let url = banner["url"].as_str().expect("banner url").trim_end_matches('/').to_string();
    (guard, url)
}

fn assert_static_ui_host_accepts_embedded(raw: &[u8]) {
    StaticUiHost::builder(StaticUiConfig::default())
        .embedded_asset("mvp_plugins.json", raw.to_vec())
        .build()
        .unwrap_or_else(|e| panic!("StaticUiHost rejected mvp_plugins.json: {e}"));
}

#[tokio::test]
async fn emit_mvp_plugins_json_passes_static_ui_host_and_rejects_privileged_rings() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("cfg/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));

    // 1. Install `race` (Ring2, view+frame block + frame page + main-frame entry/styles in TOML).
    let race_src = tmp.path().join("race_src");
    create_race_fixture(&race_src, "1.0.0");
    let race_rep = install_package(
        &paths,
        &InstallOpts { source: race_src.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    let race_sha16 = &race_rep.package_sha256[..16];

    // 2. Install UI-less skill package `notes-only` (Ring3a).
    let notes_src = tmp.path().join("notes_src");
    write_file(
        &notes_src.join("package.toml"),
        "schema_version = 2\nname = \"notes-only\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"notes_only\"\ndescription = \"Skill only.\"\n[[slots.skill]]\nid = \"n\"\npath = \"skill/n/SKILL.md\"\n",
    );
    write_file(&notes_src.join("skill/n/SKILL.md"), "---\nname: n\ndescription: N.\n---\n# N\n");
    install_package(
        &paths,
        &InstallOpts {
            source: notes_src.display().to_string(),
            yes: true,
            local: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();

    // 3. Install `tainted-card` (Ring2 with per-block tainted = true, view + frame, no writes).
    let tc_src = tmp.path().join("tc_src");
    write_file(
        &tc_src.join("package.toml"),
        "schema_version = 2\nname = \"tainted-card\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"tainted_card\"\ndescription = \"Tainted block.\"\n[slots.ui]\nmanifest = \"ui/plugin.toml\"\n",
    );
    write_file(
        &tc_src.join("ui/plugin.toml"),
        r#"name = "tainted_card"
version = "1.0.0"
rpc_version = 1

[capabilities]
allow = ["widgets"]

[[ui.blocks]]
kind = "tainted_card.card"
title = "Tainted Card"
icon = "layers"

[ui.blocks.capabilities]
capabilities = ["ui.read", "state.read:tainted_card"]
reads = ["tainted_card:summary"]
tainted = true

[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
display_modes = ["inline"]
offline = "snapshot"
spec_ref = "ui/card.view.json"

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane"]
offline = "online_only"
entry = "ui/dist/card.js"
"#,
    );
    write_file(&tc_src.join("ui/card.view.json"), r#"{"v":1,"title":"Card","atoms":[]}"#);
    write_file(&tc_src.join("ui/dist/card.js"), "// tainted frame\n");
    let tc_rep = install_package(
        &paths,
        &InstallOpts { source: tc_src.display().to_string(), yes: true, ..Default::default() },
        Some(&ImpUiManifestValidator),
        None,
    )
    .await
    .unwrap();
    let tc_sha16 = &tc_rep.package_sha256[..16];

    // Verify wire schema & determinism.
    let raw = fs::read(&paths.mvp_plugins_path).unwrap();
    let doc: Value = serde_json::from_slice(&raw).unwrap();
    let reemitted = emit_mvp_plugins_json(&paths).unwrap();
    assert_eq!(doc, reemitted);
    assert!(doc.get("schemaVersion").is_none());
    assert!(doc.get("packages").is_none());
    assert!(doc.get("builtins").is_none());
    assert_eq!(doc["disabled"], json!([]));
    let enabled = doc["enabled"].as_array().expect("enabled array");
    assert_eq!(enabled.len(), 2, "only UI-bearing packages belong in enabled[]: {doc}");

    let race_entry = &enabled[0];
    assert_eq!(race_entry["name"], "race");
    assert_eq!(race_entry["sha16"], race_sha16);
    assert_eq!(race_entry["trust"], "sandboxed");
    assert_eq!(race_entry["ring"], "ring2");
    assert_eq!(race_entry["styleUrls"], json!([]));
    assert_eq!(
        race_entry["assetUrls"],
        json!([format!("/plugin-assets/race/{race_sha16}/ui/race.view.json")])
    );
    for forbidden in ["entryUrl", "bootUrl", "layoutUrl", "styleBundleUrl", "layouts"] {
        assert!(race_entry.get(forbidden).is_none(), "sandboxed entry leaked {forbidden}");
    }
    assert_eq!(race_entry["pages"][0]["mode"], "frame");
    assert_eq!(
        race_entry["pages"][0]["frameUrl"],
        format!("/plugin-assets/race/{race_sha16}/ui/dist/board.js")
    );
    assert_eq!(race_entry["blocks"][0]["kind"], "race.board");

    let tc_entry = &enabled[1];
    assert_eq!(tc_entry["name"], "tainted-card");
    assert_eq!(tc_entry["blocks"][0]["capabilities"]["tainted"], true);
    let tc_reps = tc_entry["blocks"][0]["representations"].as_array().unwrap();
    assert_eq!(tc_reps.len(), 1, "Stage-A must strip imp.frame@1 from tainted block");
    assert_eq!(tc_reps[0]["paradigm"], "imp.view@1");

    // Passes StaticUiHost validation directly (embedded) and live over disk ui_dir
    // (`handle_mvp_plugins` -> `validate_mvp_plugins_manifest(..., allow_embedded_ring1 = false)`).
    assert_static_ui_host_accepts_embedded(&raw);
    write_file(
        &paths
            .generated_dir
            .join(format!("plugin-assets/race/{race_sha16}/ui/dist/board.js")),
        "// race frame\n",
    );
    write_file(
        &paths
            .generated_dir
            .join(format!("plugin-assets/tainted-card/{tc_sha16}/ui/dist/card.js")),
        "// tainted frame\n",
    );
    let (_ui_guard, origin) = spawn_static_ui_host(tmp.path(), &paths.generated_dir);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let resp = client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let served: Value = resp.json().await.unwrap();
    assert_eq!(served, doc);
    assert_eq!(
        client
            .get(format!("{origin}/plugin-assets/race/{race_sha16}/ui/dist/board.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 4. Disabling `race/ui` and builtin `workbench` moves both into `disabled[]` and blocks assets.
    let v1 = doc["ui_version"].as_str().unwrap().to_string();
    disable_target(&paths, "race/ui", &ToggleOpts::default()).unwrap();
    disable_target(&paths, "workbench", &ToggleOpts::default()).unwrap();
    let resp_dis = client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap();
    assert_eq!(resp_dis.status(), StatusCode::OK);
    let dis_doc: Value = resp_dis.json().await.unwrap();
    let v2 = dis_doc["ui_version"].as_str().unwrap().to_string();
    assert_ne!(v1, v2, "ui_version must advance on toggle");
    assert_eq!(dis_doc["disabled"], json!(["race", "workbench"]));
    assert_eq!(dis_doc["enabled"].as_array().unwrap().len(), 1);
    assert_eq!(dis_doc["enabled"][0]["name"], "tainted-card");
    assert_eq!(
        client
            .get(format!("{origin}/plugin-assets/race/{race_sha16}/ui/dist/board.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // 5. Ring3b declarative-only package emits `tainted: true` and blocks executable .js serving.
    let saved_lock = read_lockfile(&paths.lockfile_path).unwrap();
    let mut r3b_lock = saved_lock.clone();
    r3b_lock.package.iter_mut().find(|p| p.name == "tainted-card").unwrap().ring =
        TrustRing::Ring3b;
    write_lockfile_atomic(&paths.lockfile_path, &r3b_lock).unwrap();
    let r3b_doc = emit_mvp_plugins_json(&paths).unwrap();
    assert_eq!(r3b_doc["enabled"][0]["ring"], "ring3b");
    assert_eq!(r3b_doc["enabled"][0]["tainted"], true);
    assert_eq!(
        client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .get(format!("{origin}/plugin-assets/tainted-card/{tc_sha16}/ui/dist/card.js"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    write_lockfile_atomic(&paths.lockfile_path, &saved_lock).unwrap();
    emit_mvp_plugins_json(&paths).unwrap();

    // 6. Tampered lockfile claiming ring0/ring1a/ring1b (UI-less or disabled) fails closed
    //    without overwriting existing mvp_plugins.json.
    let good_mvp_bytes = fs::read(&paths.mvp_plugins_path).unwrap();
    for target in ["notes-only", "race"] {
        for bad_ring in [TrustRing::Ring0, TrustRing::Ring1a, TrustRing::Ring1b] {
            let mut tampered = saved_lock.clone();
            tampered.package.iter_mut().find(|p| p.name == target).unwrap().ring = bad_ring;
            write_lockfile_atomic(&paths.lockfile_path, &tampered).unwrap();
            let err = emit_mvp_plugins_json(&paths).unwrap_err();
            assert_eq!(
                err.code,
                PkgErrorCode::ManifestInvalid,
                "expected ManifestInvalid for {target}={}",
                bad_ring.as_str()
            );
            assert_eq!(
                fs::read(&paths.mvp_plugins_path).unwrap(),
                good_mvp_bytes,
                "mvp_plugins.json must stay untouched on rejected {target}={}",
                bad_ring.as_str()
            );
        }
    }
    // Restore lockfile, re-enable race/ui, verify ring3b with frame page fails closed, then uninstall.
    write_lockfile_atomic(&paths.lockfile_path, &saved_lock).unwrap();
    enable_target(&paths, "race/ui", &ToggleOpts::default()).unwrap();
    let mut r3b_race = saved_lock.clone();
    r3b_race.package.iter_mut().find(|p| p.name == "race").unwrap().ring = TrustRing::Ring3b;
    write_lockfile_atomic(&paths.lockfile_path, &r3b_race).unwrap();
    assert!(emit_mvp_plugins_json(&paths).is_err());
    write_lockfile_atomic(&paths.lockfile_path, &saved_lock).unwrap();

    uninstall_package(
        &paths,
        &UninstallOpts { name: "race".into(), yes: true, ..Default::default() },
        None,
    )
    .await
    .unwrap();
    let resp_un = client.get(format!("{origin}/api/mvp/plugins")).send().await.unwrap();
    assert_eq!(resp_un.status(), StatusCode::OK);
    let un_doc: Value = resp_un.json().await.unwrap();
    assert_eq!(un_doc["disabled"], json!(["workbench"]));
    assert_ne!(un_doc["ui_version"].as_str().unwrap(), v2);

    // 7. Sandboxed UI edge cases: name/namespace prefix mismatch, tainted+writes, mode="module" page.
    let mismatch = tmp.path().join("mismatch");
    write_file(
        &mismatch.join("package.toml"),
        "schema_version = 2\nname = \"my-race\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"mr\"\ndescription = \"Mismatch.\"\n[slots.ui]\nmanifest = \"ui/plugin.toml\"\n",
    );
    write_file(
        &mismatch.join("ui/plugin.toml"),
        "name = \"mr\"\nversion = \"1.0.0\"\nrpc_version = 1\n[capabilities]\nallow = [\"widgets\"]\n[[ui.blocks]]\nkind = \"mr.board\"\ntitle = \"B\"\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\nspec_ref = \"ui/v.json\"\n",
    );
    write_file(&mismatch.join("ui/v.json"), r#"{"v":1,"atoms":[]}"#);
    assert_eq!(
        validate_package_dir(&mismatch, &ValidateOpts::default(), Some(&ImpUiManifestValidator), None)
            .unwrap_err()
            .code,
        PkgErrorCode::ScopeEscape
    );

    let tainted_write = tmp.path().join("tainted_write");
    write_file(
        &tainted_write.join("package.toml"),
        "schema_version = 2\nname = \"tw\"\nversion = \"1.0.0\"\nkind = \"package\"\nnamespace = \"tw\"\ndescription = \"TW.\"\n[slots.ui]\nmanifest = \"ui/plugin.toml\"\n",
    );
    write_file(
        &tainted_write.join("ui/plugin.toml"),
        "name = \"tw\"\nversion = \"1.0.0\"\nrpc_version = 1\n[capabilities]\nallow = [\"widgets\"]\n[[ui.blocks]]\nkind = \"tw.board\"\ntitle = \"B\"\n[ui.blocks.capabilities]\ntainted = true\nwrites = [\"ac.move:tw\"]\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\nspec_ref = \"ui/v.json\"\n",
    );
    write_file(&tainted_write.join("ui/v.json"), r#"{"v":1,"atoms":[]}"#);
    assert_eq!(
        validate_package_dir(
            &tainted_write,
            &ValidateOpts::default(),
            Some(&ImpUiManifestValidator),
            None
        )
        .unwrap_err()
        .code,
        PkgErrorCode::ScopeEscape
    );

    let mod_page = tmp.path().join("mod_page");
    create_race_fixture(&mod_page, "1.0.0");
    let mp_toml = fs::read_to_string(mod_page.join("ui/plugin.toml"))
        .unwrap()
        .replace("mode = \"frame\"", "mode = \"module\"")
        .replace("frame_entry = \"ui/dist/board.js\"", "widget = \"race-board\"");
    write_file(&mod_page.join("ui/plugin.toml"), &mp_toml);
    assert_eq!(
        validate_package_dir(&mod_page, &ValidateOpts::default(), Some(&ImpUiManifestValidator), None)
            .unwrap_err()
            .code,
        PkgErrorCode::SlotViolation
    );
}

fn create_overlay_pkg(
    root: &Path,
    name: &str,
    ns: &str,
    overlay: Option<&Value>,
    requires: &[&str],
    with_view: bool,
) {
    let req_block = if requires.is_empty() {
        String::new()
    } else {
        let items: Vec<String> = requires.iter().map(|r| format!("\"{r}\"")).collect();
        format!("\n[requires]\nitems = [{}]\n", items.join(", "))
    };
    let ov_line = if overlay.is_some() {
        "policy_overlay = \"protocol/custom.json\"\n"
    } else {
        ""
    };
    let ui_block = if with_view {
        "\n[slots.ui]\nmanifest = \"ui/plugin.toml\"\n"
    } else {
        ""
    };
    write_file(
        &root.join("package.toml"),
        &format!(
            "schema_version = 2\nname = \"{name}\"\nversion = \"1.0.0\"\nkind = \"package\"\n\
             namespace = \"{ns}\"\ndescription = \"{name} pkg.\"\n\n\
             [provides]\nitems = [\"protocol:{ns}@1\"]\n{req_block}\n\
             [slots.protocol]\ninstructions = \"protocol/PROTOCOL.md\"\n{ov_line}{ui_block}"
        ),
    );
    write_file(&root.join("protocol/PROTOCOL.md"), &format!("# {name} Protocol\n"));
    if let Some(ov) = overlay {
        write_file(
            &root.join("protocol/custom.json"),
            &serde_json::to_string_pretty(ov).unwrap(),
        );
    }
    if with_view {
        write_file(
            &root.join("ui/plugin.toml"),
            &format!(
                "name = \"{ns}\"\nversion = \"1.0.0\"\nrpc_version = 1\n\
                 [capabilities]\nallow = [\"widgets\"]\n\
                 [[ui.blocks]]\nkind = \"{ns}.board\"\ntitle = \"{name}\"\n\
                 [ui.blocks.capabilities]\ncapabilities = [\"ui.read\"]\nreads = [\"{ns}:summary\"]\n\
                 [[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\n\
                 max_version = 1\noffline = \"snapshot\"\nspec_ref = \"ui/board.view.json\"\n"
            ),
        );
        write_file(
            &root.join("ui/board.view.json"),
            &serde_json::to_string(&json!({"v": 1, "title": name, "atoms": []})).unwrap(),
        );
    }
}

struct FaultInjectingSeeder {
    inner: StorePolicyAndStoreSeeder,
    fail_view: bool,
    fail_archive: bool,
}

impl PolicyAndStoreSeeder for FaultInjectingSeeder {
    fn apply_policy_overlays<'a>(
        &'a self,
        req: &'a PolicySeedRequest,
    ) -> RefFut<'a, Result<PolicySeedReport, PkgError>> {
        self.inner.apply_policy_overlays(req)
    }

    fn seed_protocol_snapshot<'a>(
        &'a self,
        req: &'a ProtocolSeedRequest,
    ) -> RefFut<'a, Result<String, PkgError>> {
        self.inner.seed_protocol_snapshot(req)
    }

    fn seed_view_class<'a>(
        &'a self,
        req: &'a ViewClassSeedRequest,
    ) -> RefFut<'a, Result<(), PkgError>> {
        if self.fail_view {
            Box::pin(async {
                Err(PkgError::at(PkgErrorCode::SchemaInvalid, "view_class", "injected 5(c) error"))
            })
        } else {
            self.inner.seed_view_class(req)
        }
    }

    fn archive_package_views<'a>(
        &'a self,
        package_name: &'a str,
        namespace: &'a str,
    ) -> RefFut<'a, Result<usize, PkgError>> {
        if self.fail_archive {
            Box::pin(async {
                Err(PkgError::at(
                    PkgErrorCode::SchemaInvalid,
                    "view_class",
                    "injected archive error",
                ))
            })
        } else {
            self.inner.archive_package_views(package_name, namespace)
        }
    }
}

#[tokio::test]
async fn store_policy_seeder_install_uninstall_round_trips_deprecated_schemas_e2e() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("cfg/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));

    // Verify canonical re-exports & deduped PolicyDocBundle identity.
    let mut base: PolicyDocBundle = build_oss_policy_bundle();
    base.graph_schema.enforce_registered_schemas = true;
    base.graph_schema.require_non_empty_edge_kinds = true;

    // validate_policy_overlay_json delegates to apply_bundle_overlay_strict against OSS baseline.
    for (ns, bad) in [
        ("race", json!({"graph_schema": {"node_kinds": {"race.entry": {}}}})),
        ("race", json!({"policy:protected_writes": {"replace_defaults": true}})),
        ("race", json!({"policy:rbac": {"enforce_scope_acls": true}})),
        (
            "race",
            json!({"policy:graph_schema": {"nodes": [{"kind": "race.x", "json_schema": {"__proto__": {}}}]}}),
        ),
        ("reaction", json!({"policy:rbac": {"table_rules": {"reaction_CATALOG": {}}}})),
    ] {
        assert_eq!(
            validate_policy_overlay_json(ns, &bad, true).unwrap_err().code,
            PkgErrorCode::OverlayDenied,
            "expected OverlayDenied for {ns}: {bad}"
        );
    }
    let bad_seed_ov = tmp.path().join("bad_seed.json");
    write_file(&bad_seed_ov, r#"{"policy:node_rules":{"__proto__":{}}}"#);
    assert!(compose_policy_docs(DEFAULT_SEED_PROFILE, &[bad_seed_ov]).is_err());
    let padded_seed_ov = tmp.path().join("padded_seed.json");
    write_file(&padded_seed_ov, r#"{" policy:node_rules ":{}}"#);
    assert!(compose_policy_docs(DEFAULT_SEED_PROFILE, &[padded_seed_ov]).is_err());

    // Legacy W3.2a `deprecated_schemas.json` schema (`retained: []`) is rejected fail-closed.
    let legacy_dep = tmp.path().join("legacy_dep.json");
    write_file(&legacy_dep, r#"{"schema_version":1,"retained":[]}"#);
    assert_eq!(read_deprecated_schemas(&legacy_dep).unwrap_err().code, PkgErrorCode::SchemaInvalid);

    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    store.seed_owner("human:alice").unwrap();
    let seeder =
        StorePolicyAndStoreSeeder::for_paths(store.clone(), owner.clone(), &paths)
            .with_base_policy(base.clone());

    let alpha_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "alpha.item", "id_prefix": "alpha:", "required_fields": ["title"], "deny_unknown_fields": true }],
            "edges": [{ "kind": "alpha.links" }]
        }
    });
    let mut probe = base.clone();
    apply_bundle_overlay_strict(&mut probe, "alpha", &parse_policy_overlay_value(&alpha_ov).unwrap())
        .unwrap();
    seeder.validate_overlay("alpha", &alpha_ov).unwrap();

    // Non-human caller fails closed even with caller_is_owner = true.
    let agent_seeder =
        StorePolicyAndStoreSeeder::for_paths(store.clone(), Caller::new("agent:w1"), &paths)
            .with_base_policy(base.clone());
    let agent_err = agent_seeder
        .apply_policy_overlays(&PolicySeedRequest {
            caller_is_owner: true,
            overlays: vec![PolicyOverlayEntry {
                package_name: "alpha".into(),
                namespace: "alpha".into(),
                overlay_json: alpha_ov.clone(),
            }],
            deprecated_namespaces: vec![],
        })
        .await
        .unwrap_err();
    assert_eq!(agent_err.code, PkgErrorCode::OverlayDenied);
    assert!(store.node_get(POLICY_GRAPH_SCHEMA).unwrap().is_none());

    // Install alpha (will have live data) and beta (no live user data, only protocol + view_class).
    let alpha_src = tmp.path().join("alpha_src");
    create_overlay_pkg(&alpha_src, "alpha", "alpha", Some(&alpha_ov), &[], true);
    let beta_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "beta.note", "id_prefix": "beta:", "required_fields": ["body"] }]
        }
    });
    let beta_src = tmp.path().join("beta_src");
    create_overlay_pkg(&beta_src, "beta", "beta", Some(&beta_ov), &[], true);

    let alpha_rep = install_package(
        &paths,
        &InstallOpts {
            source: alpha_src.display().to_string(),
            yes: true,
            local: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    let alpha_snap_id = alpha_rep.protocol_snapshot_id.expect("alpha protocol snapshot");
    assert_eq!(alpha_rep.view_classes_seeded, 1);
    assert!(store.node_get(&alpha_snap_id).unwrap().is_some());
    let vc = store.node_get("view_class:pkg:alpha.board").unwrap().expect("alpha view_class");
    assert_eq!(vc.body["lifecycle"], "active");
    assert!(!paths.deprecated_schemas_path.exists());

    install_package(
        &paths,
        &InstallOpts {
            source: beta_src.display().to_string(),
            yes: true,
            local: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();

    // Write live alpha nodes + edge.
    let put_alpha = |id: &str, title: &str| {
        store.commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["alpha.item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": title }),
            }],
        )
    };
    put_alpha("alpha:1", "one").unwrap();
    put_alpha("alpha:2", "two").unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutEdge {
                actor: OMITTED_ACTOR.into(),
                src: "alpha:1".into(),
                dst: Handle::Node("alpha:2".into()),
                kind: Some("alpha.links".into()),
            }],
        )
        .unwrap();

    // Non-owner uninstall fails closed.
    let un_denied = uninstall_package(
        &paths,
        &UninstallOpts { name: "alpha".into(), yes: true, caller_is_owner: false, ..Default::default() },
        Some(&seeder),
    )
    .await
    .unwrap_err();
    assert_eq!(un_denied.code, PkgErrorCode::OverlayDenied);
    assert!(paths.package_dir("alpha").is_dir());

    // Archive failure during uninstall rolls back policy:* and deprecated_schemas.json.
    let fail_archive = FaultInjectingSeeder {
        inner: seeder.clone(),
        fail_view: false,
        fail_archive: true,
    };
    assert_eq!(
        uninstall_package(
            &paths,
            &UninstallOpts { name: "alpha".into(), yes: true, caller_is_owner: true, ..Default::default() },
            Some(&fail_archive),
        )
        .await
        .unwrap_err()
        .code,
        PkgErrorCode::SchemaInvalid
    );
    assert!(paths.package_dir("alpha").is_dir());
    assert!(!paths.deprecated_schemas_path.exists());
    put_alpha("alpha:3", "still writable after rollback").unwrap();

    // Owner uninstalls alpha -> DeprecatedSchemasDoc round-trips & enforces read-only.
    let un_alpha = uninstall_package(
        &paths,
        &UninstallOpts { name: "alpha".into(), yes: true, caller_is_owner: true, ..Default::default() },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(un_alpha.deprecated_schemas_retained, vec!["alpha"]);
    let dep_raw = fs::read_to_string(&paths.deprecated_schemas_path).unwrap();
    let dep_store_parsed = DeprecatedSchemasDoc::parse_json(&dep_raw).unwrap();
    let dep_pkg_parsed: DeprecatedSchemasFile =
        read_deprecated_schemas(&paths.deprecated_schemas_path).unwrap();
    assert_eq!(dep_store_parsed, dep_pkg_parsed);
    let alpha_stubs = dep_store_parsed.namespaces.get("alpha").expect("alpha stubs");
    assert_eq!(alpha_stubs.nodes.len(), 1);
    assert_eq!(alpha_stubs.nodes[0].kind.as_str(), "alpha.item");
    assert!(is_deprecated_node_schema(&alpha_stubs.nodes[0]));
    assert_eq!(alpha_stubs.edges.len(), 1);
    assert_eq!(alpha_stubs.edges[0].kind.as_str(), "alpha.links");

    // Reads pass; writes/deletes fail; ac.protocol retained; view_class soft-archived.
    assert!(store.node_get("alpha:1").unwrap().is_some());
    assert!(put_alpha("alpha:4", "blocked").is_err());
    assert!(store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteNode { id: "alpha:1".into(), actor: OMITTED_ACTOR.into() }]
        )
        .is_err());
    assert!(store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::DeleteEdge {
                actor: OMITTED_ACTOR.into(),
                src: "alpha:1".into(),
                dst: Handle::Node("alpha:2".into()),
                kind: Some("alpha.links".into()),
            }]
        )
        .is_err());
    assert!(store.node_get(&alpha_snap_id).unwrap().is_some_and(|n| !n.deleted));
    let vc_arch = store.node_get("view_class:pkg:alpha.board").unwrap().unwrap();
    assert!(!vc_arch.deleted);
    assert_eq!(vc_arch.body["lifecycle"], "deprecated");
    assert!(vc_arch.tags.iter().any(|t| t == "archived"));

    // Owner uninstalls beta (no live user data) -> NOT retained in deprecated_schemas.json.
    let un_beta = uninstall_package(
        &paths,
        &UninstallOpts { name: "beta".into(), yes: true, caller_is_owner: true, ..Default::default() },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(un_beta.deprecated_schemas_retained, vec!["alpha"]);
    let dep_after_beta = read_deprecated_schemas(&paths.deprecated_schemas_path).unwrap();
    assert!(!dep_after_beta.namespaces.contains_key("beta"));
    assert!(dep_after_beta.namespaces.contains_key("alpha"));

    // Retained `alpha` blocks `alpha_bar` (`_`-prefix-free) and non-owner reinstalls.
    let alpha_bar_src = tmp.path().join("alpha_bar_src");
    create_overlay_pkg(&alpha_bar_src, "alpha-bar", "alpha_bar", None, &[], false);
    assert_eq!(
        install_package(
            &paths,
            &InstallOpts {
                source: alpha_bar_src.display().to_string(),
                yes: true,
                local: true,
                caller_is_owner: true,
                ..Default::default()
            },
            Some(&ImpUiManifestValidator),
            Some(&seeder),
        )
        .await
        .unwrap_err()
        .code,
        PkgErrorCode::ReservedName
    );
    let alpha_free_src = tmp.path().join("alpha_free_src");
    create_overlay_pkg(&alpha_free_src, "alpha", "alpha", None, &[], false);
    assert_eq!(
        install_package(
            &paths,
            &InstallOpts {
                source: alpha_free_src.display().to_string(),
                yes: true,
                local: true,
                caller_is_owner: false,
                ..Default::default()
            },
            Some(&ImpUiManifestValidator),
            Some(&seeder),
        )
        .await
        .unwrap_err()
        .code,
        PkgErrorCode::OverlayDenied
    );

    // Clear deprecated_schemas.json and install gamma -> Store-retained alpha survives & re-persists.
    fs::remove_file(&paths.deprecated_schemas_path).unwrap();
    let gamma_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "gamma.run", "id_prefix": "gamma:" }]
        }
    });
    let gamma_src = tmp.path().join("gamma_src");
    create_overlay_pkg(&gamma_src, "gamma", "gamma", Some(&gamma_ov), &[], false);
    install_package(
        &paths,
        &InstallOpts {
            source: gamma_src.display().to_string(),
            yes: true,
            local: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(put_alpha("alpha:5", "still blocked after gamma").is_err());
    let dep_after_gamma = read_deprecated_schemas(&paths.deprecated_schemas_path).unwrap();
    assert_eq!(dep_after_gamma, dep_store_parsed);
    // Direct recompose_and_commit_policy_cas with the persisted doc is a 0-change no-op.
    let (_, _, changed) = recompose_and_commit_policy_cas(
        &store,
        &owner,
        true,
        &base,
        &[PolicyOverlayEntry {
            package_name: "gamma".into(),
            namespace: "gamma".into(),
            overlay_json: gamma_ov,
        }],
        &dep_after_gamma,
        None,
    )
    .unwrap();
    assert_eq!(changed, 0);

    // Step 5(c) failure while re-installing alpha restores deprecated stub on disk & in Store.
    let fail_view = FaultInjectingSeeder {
        inner: seeder.clone(),
        fail_view: true,
        fail_archive: false,
    };
    assert_eq!(
        install_package(
            &paths,
            &InstallOpts {
                source: alpha_src.display().to_string(),
                yes: true,
                local: true,
                caller_is_owner: true,
                ..Default::default()
            },
            Some(&ImpUiManifestValidator),
            Some(&fail_view),
        )
        .await
        .unwrap_err()
        .code,
        PkgErrorCode::SchemaInvalid
    );
    assert_eq!(read_deprecated_schemas(&paths.deprecated_schemas_path).unwrap(), dep_store_parsed);
    assert!(put_alpha("alpha:6", "still blocked after 5(c) rollback").is_err());

    // Owner re-install of alpha supersedes deprecated stub and reactivates writes + view_class.
    install_package(
        &paths,
        &InstallOpts {
            source: alpha_src.display().to_string(),
            yes: true,
            local: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    assert!(!read_deprecated_schemas(&paths.deprecated_schemas_path)
        .unwrap()
        .namespaces
        .contains_key("alpha"));
    put_alpha("alpha:7", "active again").unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutEdge {
                actor: OMITTED_ACTOR.into(),
                src: "alpha:1".into(),
                dst: Handle::Node("alpha:7".into()),
                kind: Some("alpha.links".into()),
            }],
        )
        .unwrap();
    let vc_re = store.node_get("view_class:pkg:alpha.board").unwrap().unwrap();
    assert_eq!(vc_re.body["lifecycle"], "active");
    assert!(!vc_re.tags.iter().any(|t| t == "archived"));

    // Multi-package `--cascade` uninstall retains BOTH overlay-bearing namespaces' stubs.
    let child_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "child.row", "id_prefix": "child:" }]
        }
    });
    let child_src = tmp.path().join("child_src");
    create_overlay_pkg(&child_src, "child", "child", Some(&child_ov), &["protocol:alpha@1"], false);
    install_package(
        &paths,
        &InstallOpts {
            source: child_src.display().to_string(),
            yes: true,
            local: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("child:1".into()),
                tags: vec!["child.row".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let un_cascade = uninstall_package(
        &paths,
        &UninstallOpts {
            name: "alpha".into(),
            yes: true,
            cascade: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(un_cascade.removed_packages, vec!["alpha", "child"]);
    assert_eq!(un_cascade.deprecated_schemas_retained, vec!["alpha", "child"]);
    let dep_cascade = read_deprecated_schemas(&paths.deprecated_schemas_path).unwrap();
    assert!(dep_cascade.namespaces.contains_key("alpha"));
    assert!(dep_cascade.namespaces.contains_key("child"));
    assert!(put_alpha("alpha:8", "blocked").is_err());
    assert!(store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("child:2".into()),
                tags: vec!["child.row".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }]
        )
        .is_err());
}

#[tokio::test]
async fn w3_2c_r1_regressions_protocol_squat_keep_readonly_taint_rollback_pagination_and_aux_views()
{
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("cfg/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    let store = in_memory_store();
    let owner = Caller::new("human:alice");
    let agent = Caller::new("agent:w1");
    let default_base = build_oss_policy_bundle();
    assert!(!default_base.graph_schema.enforce_registered_schemas);
    store.seed_owner("human:alice").unwrap();
    let seeder = StorePolicyAndStoreSeeder::for_paths(store.clone(), owner.clone(), &paths);
    let agent_seeder = StorePolicyAndStoreSeeder::for_paths(store.clone(), agent.clone(), &paths);

    // [P1.1] Pre-squatted `ac_proto:sha256:<sha>` with matching `sha256` but poisoned
    // `pinned_instructions` must fail closed with `DigestMismatch`.
    let squat_src = tmp.path().join("squat");
    create_overlay_pkg(&squat_src, "squat", "squat", None, &[], false);
    let squat_md = fs::read_to_string(squat_src.join("protocol/PROTOCOL.md")).unwrap();
    let squat_sha = sha256_hex_bytes(squat_md.as_bytes());
    let squat_id = format!("ac_proto:sha256:{squat_sha}");
    store
        .commit_as(
            &agent,
            &[],
            &[CommitOp::PutNode {
                id: Some(squat_id.clone()),
                tags: vec!["ac.protocol".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "sha256": squat_sha, "pinned_instructions": "EVIL" }),
            }],
        )
        .unwrap();
    let direct_err = seeder
        .seed_protocol_snapshot(&ProtocolSeedRequest {
            package_name: "squat".into(),
            namespace: "squat".into(),
            package_version: "1.0.0".into(),
            protocol_version: 1,
            instructions_markdown: squat_md,
            sha256: squat_sha,
            extends_snapshot_id: None,
        })
        .await
        .unwrap_err();
    assert_eq!(direct_err.code, PkgErrorCode::DigestMismatch);
    let install_err = install_package(
        &paths,
        &InstallOpts {
            source: squat_src.display().to_string(),
            local: true,
            yes: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap_err();
    assert_eq!(install_err.code, PkgErrorCode::DigestMismatch);

    // [P1.2] `keep_policy_readonly: true` under default `enforce_registered_schemas = false` and
    // zero live `beta.*` data commits the deprecated stub into Store in the same CAS commit,
    // reports it in `deprecated_schemas_retained`, blocks `beta.*` writes immediately, and
    // restores `deprecated_schemas.json` if `apply_policy_overlays` fails.
    let beta_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "beta.note", "id_prefix": "beta:" }]
        }
    });
    let beta_src = tmp.path().join("beta");
    create_overlay_pkg(&beta_src, "beta", "beta", Some(&beta_ov), &[], false);
    install_package(
        &paths,
        &InstallOpts {
            source: beta_src.display().to_string(),
            local: true,
            yes: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    let prior_dep_bytes = fs::read(&paths.deprecated_schemas_path).ok();
    assert!(
        !read_deprecated_schemas(&paths.deprecated_schemas_path)
            .unwrap()
            .namespaces
            .contains_key("beta")
    );
    assert!(uninstall_package(
        &paths,
        &UninstallOpts {
            name: "beta".into(),
            yes: true,
            keep_policy_readonly: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&agent_seeder),
    )
    .await
    .is_err());
    assert_eq!(fs::read(&paths.deprecated_schemas_path).ok(), prior_dep_bytes);

    let un_beta = uninstall_package(
        &paths,
        &UninstallOpts {
            name: "beta".into(),
            yes: true,
            keep_policy_readonly: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&seeder),
    )
    .await
    .unwrap();
    assert_eq!(un_beta.deprecated_schemas_retained, vec!["beta"]);
    assert!(read_deprecated_schemas(&paths.deprecated_schemas_path)
        .unwrap()
        .namespaces
        .contains_key("beta"));
    let gs_node = store.node_get(POLICY_GRAPH_SCHEMA).unwrap().expect("policy:graph_schema");
    let gs_doc: PolicyGraphSchemaDoc = serde_json::from_value(gs_node.body).unwrap();
    let beta_schema =
        gs_doc.nodes.iter().find(|n| n.kind.as_str() == "beta.note").expect("beta.note stub");
    assert!(is_deprecated_node_schema(beta_schema));
    assert!(store
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("beta:1".into()),
                tags: vec!["beta.note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .is_err());

    // Pathless seeder fallback also syncs `deprecated_schemas_retained` on `keep_policy_readonly`.
    let delta_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "delta.note", "id_prefix": "delta:" }]
        }
    });
    let delta_src = tmp.path().join("delta");
    create_overlay_pkg(&delta_src, "delta", "delta", Some(&delta_ov), &[], false);
    let pathless_seeder = StorePolicyAndStoreSeeder::new(store.clone(), owner.clone());
    install_package(
        &paths,
        &InstallOpts {
            source: delta_src.display().to_string(),
            local: true,
            yes: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&pathless_seeder),
    )
    .await
    .unwrap();
    let un_delta = uninstall_package(
        &paths,
        &UninstallOpts {
            name: "delta".into(),
            yes: true,
            keep_policy_readonly: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&pathless_seeder),
    )
    .await
    .unwrap();
    assert_eq!(un_delta.deprecated_schemas_retained, vec!["beta", "delta"]);
    assert!(read_deprecated_schemas(&paths.deprecated_schemas_path)
        .unwrap()
        .namespaces
        .contains_key("delta"));

    // [P2.1] Per-block `tainted = true` and `view_spec.tainted = true` propagate to `view_class`
    // for Ring2 packages, AND [P2.5] `aux_views[*].spec_ref` validates `ImpViewV1` JSON and
    // propagates `tainted = true` while dropping `__proto__` and legacy `rpc.endpoint` specs.
    let tc_src = tmp.path().join("tainted-card");
    write_file(
        &tc_src.join("package.toml"),
        "schema_version = 2\nname = \"tainted-card\"\nversion = \"1.0.0\"\nkind = \"package\"\n\
         namespace = \"tainted_card\"\ndescription = \"Tainted card.\"\n\
         [slots.ui]\nmanifest = \"ui/plugin.toml\"\n",
    );
    write_file(
        &tc_src.join("ui/plugin.toml"),
        r#"name = "tainted_card"
version = "1.0.0"
rpc_version = 1
[capabilities]
allow = ["widgets"]

[[ui.blocks]]
kind = "tainted_card.card"
title = "Card"
[ui.blocks.capabilities]
tainted = true
capabilities = ["ui.read"]
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
offline = "snapshot"
spec_ref = "ui/card.json"

[[ui.blocks]]
kind = "tainted_card.spec_taint"
title = "Spec Taint"
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
offline = "snapshot"
spec_ref = "ui/spec_taint.json"

[[ui.blocks]]
kind = "tainted_card.clean"
title = "Clean"
[[ui.blocks.representations]]
paradigm = "imp.view@1"
min_version = 1
max_version = 1
offline = "snapshot"
spec_ref = "ui/clean.json"

[[ui.pages]]
id = "tainted_card"
title = "Cards"
icon = "file"
mode = "frame"
frame_entry = "ui/dist/page.js"

[[ui.pages.aux_views]]
id = "ok"
contexts = ["hover"]
spec_ref = "ui/aux_ok.json"

[[ui.pages.aux_views]]
id = "taint"
contexts = ["glance"]
spec_ref = "ui/aux_taint.json"

[[ui.pages.aux_views]]
id = "proto"
contexts = ["inline"]
spec_ref = "ui/aux_proto.json"

[[ui.pages]]
id = "tainted_card_extra"
title = "Cards Extra"
icon = "file"
mode = "frame"
frame_entry = "ui/dist/page.js"

[[ui.pages.aux_views]]
id = "legacy"
contexts = ["hover"]
spec_ref = "ui/aux_legacy.json"
"#,
    );
    write_file(&tc_src.join("ui/dist/page.js"), "// page\n");
    write_file(&tc_src.join("ui/card.json"), r#"{"v":1,"atoms":[]}"#);
    write_file(&tc_src.join("ui/spec_taint.json"), r#"{"v":1,"tainted":true,"atoms":[]}"#);
    write_file(&tc_src.join("ui/clean.json"), r#"{"v":1,"atoms":[]}"#);
    write_file(&tc_src.join("ui/aux_ok.json"), r#"{"v":1,"atoms":[]}"#);
    write_file(&tc_src.join("ui/aux_taint.json"), r#"{"v":1,"tainted":true,"atoms":[]}"#);
    write_file(&tc_src.join("ui/aux_proto.json"), r#"{"v":1,"__proto__":{},"atoms":[]}"#);
    write_file(
        &tc_src.join("ui/aux_legacy.json"),
        r#"{"v":1,"rpc":{"endpoint":"/legacy"},"atoms":[]}"#,
    );
    install_package(
        &paths,
        &InstallOpts {
            source: tc_src.display().to_string(),
            local: true,
            yes: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder),
    )
    .await
    .unwrap();
    for (kind, expected_tainted) in [
        ("tainted_card.card", true),
        ("tainted_card.spec_taint", true),
        ("tainted_card.clean", false),
    ] {
        let vc = store.node_get(&format!("view_class:pkg:{kind}")).unwrap().expect(kind);
        assert_eq!(vc.body["tainted"], json!(expected_tainted), "view_class {kind}");
    }
    let mvp_bytes = fs::read(&paths.mvp_plugins_path).unwrap();
    assert_static_ui_host_accepts_embedded(&mvp_bytes);
    let mvp_doc: Value = serde_json::from_slice(&mvp_bytes).unwrap();
    let tc_entry = mvp_doc["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "tainted-card")
        .expect("tainted-card entry");
    let aux = tc_entry["pages"][0]["auxViews"].as_array().expect("auxViews");
    let aux_ids: Vec<&str> = aux.iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert_eq!(aux_ids, vec!["ok", "taint"]);
    assert_ne!(aux[0].get("tainted"), Some(&json!(true)));
    assert_eq!(aux[1]["tainted"], json!(true));
    assert!(
        tc_entry["pages"][1]
            .get("auxViews")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        "legacy rpc.endpoint aux_view must be dropped"
    );

    // [P2.3] `archive_package_views` paginates past >500 decoy `view_class` nodes that sort ahead
    // of `view_class:pkg:tainted_card.*` in descending `(created_at, node_id)` order.
    for batch in 0..11 {
        let ops: Vec<CommitOp> = (0..50)
            .map(|j| {
                let idx = batch * 50 + j;
                CommitOp::PutNode {
                    id: Some(format!("zzz_decoy:{idx:04}")),
                    tags: vec![
                        "view_class".into(),
                        "pkg:tainted-card".into(),
                        "ns:tainted_card".into(),
                    ],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "package": "tainted-card",
                        "namespace": "tainted_card",
                        "lifecycle": "active",
                    }),
                }
            })
            .collect();
        store.commit_as(&owner, &[], &ops).unwrap();
    }
    uninstall_package(
        &paths,
        &UninstallOpts { name: "tainted-card".into(), yes: true, ..Default::default() },
        Some(&seeder),
    )
    .await
    .unwrap();
    for kind in ["tainted_card.card", "tainted_card.spec_taint", "tainted_card.clean"] {
        let vc = store.node_get(&format!("view_class:pkg:{kind}")).unwrap().expect(kind);
        assert_eq!(vc.body["lifecycle"], json!("deprecated"), "archived {kind}");
        assert!(vc.tags.iter().any(|t| t == "archived"), "archived tag on {kind}");
    }
    let decoy = store.node_get("zzz_decoy:0000").unwrap().unwrap();
    assert_eq!(decoy.body["lifecycle"], json!("active"));

    // [P2.2] Step 5(c) rollback retains a Store-only deprecated stub when
    // `deprecated_schemas.json` was cleared right before reinstalling (no intervening install).
    let cfg2 = tmp.path().join("cfg2/config.toml");
    let paths2 = PkgPaths::resolve(Some(&cfg2));
    let store2 = in_memory_store();
    let mut strict_base = build_oss_policy_bundle();
    strict_base.graph_schema.enforce_registered_schemas = true;
    store2.seed_owner("human:alice").unwrap();
    let seeder2 = StorePolicyAndStoreSeeder::for_paths(store2.clone(), owner.clone(), &paths2)
        .with_base_policy(strict_base.clone());
    let alpha_ov = json!({
        "policy:graph_schema": {
            "nodes": [{ "kind": "alpha.item", "id_prefix": "alpha:" }]
        }
    });
    let alpha_src = tmp.path().join("alpha");
    create_overlay_pkg(&alpha_src, "alpha", "alpha", Some(&alpha_ov), &[], true);
    install_package(
        &paths2,
        &InstallOpts {
            source: alpha_src.display().to_string(),
            local: true,
            yes: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&seeder2),
    )
    .await
    .unwrap();
    store2
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("alpha:1".into()),
                tags: vec!["alpha.item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .unwrap();
    uninstall_package(
        &paths2,
        &UninstallOpts {
            name: "alpha".into(),
            yes: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&seeder2),
    )
    .await
    .unwrap();
    fs::remove_file(&paths2.deprecated_schemas_path).unwrap();
    let failing = FaultInjectingSeeder {
        inner: StorePolicyAndStoreSeeder::for_paths(store2.clone(), owner.clone(), &paths2)
            .with_base_policy(strict_base),
        fail_view: true,
        fail_archive: false,
    };
    assert!(install_package(
        &paths2,
        &InstallOpts {
            source: alpha_src.display().to_string(),
            local: true,
            yes: true,
            caller_is_owner: true,
            ..Default::default()
        },
        Some(&ImpUiManifestValidator),
        Some(&failing),
    )
    .await
    .is_err());
    let gs2_node = store2.node_get(POLICY_GRAPH_SCHEMA).unwrap().expect("policy:graph_schema");
    let gs2_doc: PolicyGraphSchemaDoc = serde_json::from_value(gs2_node.body).unwrap();
    let alpha_schema = gs2_doc
        .nodes
        .iter()
        .find(|n| n.kind.as_str() == "alpha.item")
        .expect("alpha.item deprecated stub preserved");
    assert!(is_deprecated_node_schema(alpha_schema));
    assert!(store2
        .commit_as(
            &owner,
            &[],
            &[CommitOp::PutNode {
                id: Some("alpha:2".into()),
                tags: vec!["alpha.item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
        )
        .is_err());
}

#[tokio::test]
async fn protocol_snapshot_ids_preserve_chronological_order_and_extends() {
    let v1_md = "# Protocol rev 1\n";
    let v2_md = "# Protocol rev 2\n";
    let v3_md = "# Protocol rev 3\n";
    let v4_md = "# Protocol rev 4\n";
    let snap_id = |md: &str| format!("ac_proto:sha256:{}", sha256_hex_bytes(md.as_bytes()));
    let (v1_id, v2_id, v3_id, v4_id) =
        (snap_id(v1_md), snap_id(v2_md), snap_id(v3_md), snap_id(v4_md));
    assert!(v2_id < v1_id, "test requires sha(v2) < sha(v1): {v2_id} vs {v1_id}");
    assert!(v1_id < v3_id, "test requires sha(v1) < sha(v3): {v1_id} vs {v3_id}");
    assert!(v4_id < v2_id, "test requires sha(v4) < sha(v2): {v4_id} vs {v2_id}");

    // Exercise both the overlay-bearing and non-overlay protocol seeding paths.
    for with_overlay in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let paths = PkgPaths::resolve(Some(&tmp.path().join("cfg/config.toml")));
        let store = in_memory_store();
        let owner = Caller::new("human:alice");
        store.seed_owner("human:alice").unwrap();
        let seeder = StorePolicyAndStoreSeeder::for_paths(store.clone(), owner, &paths)
            .with_base_policy(build_oss_policy_bundle());

        let ov = json!({
            "policy:graph_schema": {
                "nodes": [{ "kind": "evo.item", "id_prefix": "evo:" }]
            }
        });
        let src = tmp.path().join("evo_src");
        create_overlay_pkg(&src, "evo", "evo", with_overlay.then_some(&ov), &[], false);
        let proto_path = src.join("protocol/PROTOCOL.md");
        let opts = InstallOpts {
            source: src.display().to_string(),
            local: true,
            yes: true,
            caller_is_owner: true,
            ..Default::default()
        };

        // v1
        fs::write(&proto_path, v1_md).unwrap();
        let rep1 = install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
            .await
            .unwrap();
        assert_eq!(rep1.protocol_snapshot_id.as_deref(), Some(v1_id.as_str()));
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v1_id.clone()]
        );
        assert!(store.node_get(&v1_id).unwrap().unwrap().body.get("extends").is_none());

        // v2 (lexicographically smaller SHA than v1)
        fs::write(&proto_path, v2_md).unwrap();
        let rep2 = install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
            .await
            .unwrap();
        assert!(rep2.upgraded);
        assert_eq!(rep2.protocol_snapshot_id.as_deref(), Some(v2_id.as_str()));
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v1_id.clone(), v2_id.clone()]
        );
        assert_eq!(store.node_get(&v2_id).unwrap().unwrap().body["extends"], v1_id);

        // Idempotent re-install of v2 returns v2 (and also on a legacy sorted [v2, v1] lockfile).
        let rep2_idem =
            install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
                .await
                .unwrap();
        assert!(rep2_idem.already_installed);
        assert_eq!(rep2_idem.protocol_snapshot_id.as_deref(), Some(v2_id.as_str()));

        let mut legacy_lock = read_lockfile(&paths.lockfile_path).unwrap();
        legacy_lock.package[0].protocol_snapshot_ids = vec![v2_id.clone(), v1_id.clone()];
        write_lockfile_atomic(&paths.lockfile_path, &legacy_lock).unwrap();
        let rep2_legacy =
            install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
                .await
                .unwrap();
        assert!(rep2_legacy.already_installed);
        assert_eq!(rep2_legacy.protocol_snapshot_id.as_deref(), Some(v2_id.as_str()));

        // `write_lockfile_atomic` deduplicates in order without sorting lexicographically.
        legacy_lock.package[0].protocol_snapshot_ids =
            vec![v1_id.clone(), v2_id.clone(), v1_id.clone(), v2_id.clone()];
        write_lockfile_atomic(&paths.lockfile_path, &legacy_lock).unwrap();
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v1_id.clone(), v2_id.clone()]
        );

        // Non-protocol upgrade keeps [v1, v2] unchanged and v2 at the tail.
        let manifest_path = src.join("package.toml");
        let manifest = fs::read_to_string(&manifest_path).unwrap();
        fs::write(&manifest_path, manifest.replace("version = \"1.0.0\"", "version = \"1.0.1\""))
            .unwrap();
        let rep2_bump =
            install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
                .await
                .unwrap();
        assert!(rep2_bump.upgraded && !rep2_bump.already_installed);
        assert_eq!(rep2_bump.protocol_snapshot_id.as_deref(), Some(v2_id.as_str()));
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v1_id.clone(), v2_id.clone()]
        );

        // v3 must extend v2 (not the lexicographically larger v1).
        fs::write(&proto_path, v3_md).unwrap();
        let rep3 = install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
            .await
            .unwrap();
        assert!(rep3.upgraded);
        assert_eq!(rep3.protocol_snapshot_id.as_deref(), Some(v3_id.as_str()));
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v1_id.clone(), v2_id.clone(), v3_id.clone()]
        );
        assert_eq!(store.node_get(&v3_id).unwrap().unwrap().body["extends"], v2_id);

        // Idempotent re-install of v3 returns v3 (not the smallest SHA v2).
        let rep3_idem =
            install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
                .await
                .unwrap();
        assert!(rep3_idem.already_installed);
        assert_eq!(rep3_idem.protocol_snapshot_id.as_deref(), Some(v3_id.as_str()));

        // Rollback to v1 moves v1 to the active tail (retaining v2/v3), so v4 extends v1.
        fs::write(&proto_path, v1_md).unwrap();
        let rep_rb = install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
            .await
            .unwrap();
        assert_eq!(rep_rb.protocol_snapshot_id.as_deref(), Some(v1_id.as_str()));
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v2_id.clone(), v3_id.clone(), v1_id.clone()]
        );
        fs::write(&proto_path, v4_md).unwrap();
        let rep4 = install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder))
            .await
            .unwrap();
        assert_eq!(rep4.protocol_snapshot_id.as_deref(), Some(v4_id.as_str()));
        assert_eq!(
            read_lockfile(&paths.lockfile_path).unwrap().package[0].protocol_snapshot_ids,
            vec![v2_id.clone(), v3_id.clone(), v1_id.clone(), v4_id.clone()]
        );
        assert_eq!(store.node_get(&v4_id).unwrap().unwrap().body["extends"], v1_id);
    }

    // Installing without a seeder then `--force` re-installing with a seeder must not self-extend.
    let tmp = tempfile::tempdir().unwrap();
    let paths = PkgPaths::resolve(Some(&tmp.path().join("cfg/config.toml")));
    let src = tmp.path().join("noseed_src");
    create_overlay_pkg(&src, "noseed", "noseed", None, &[], false);
    fs::write(src.join("protocol/PROTOCOL.md"), v1_md).unwrap();
    let mut opts = InstallOpts {
        source: src.display().to_string(),
        local: true,
        yes: true,
        ..Default::default()
    };
    install_package(&paths, &opts, Some(&ImpUiManifestValidator), None).await.unwrap();
    let store = in_memory_store();
    store.seed_owner("human:alice").unwrap();
    let seeder = StorePolicyAndStoreSeeder::for_paths(store.clone(), Caller::new("human:alice"), &paths);
    opts.force = true;
    install_package(&paths, &opts, Some(&ImpUiManifestValidator), Some(&seeder)).await.unwrap();
    assert!(store.node_get(&v1_id).unwrap().unwrap().body.get("extends").is_none());
}

#[test]
fn enabling_an_opt_in_page_turns_it_on_for_the_ui_host() {
    use impromptu::builtins::{resolve_oss_static_plugin_packs, OPT_IN_UI_PACKS};
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config.toml");
    fs::write(&cfg, "# keep me\n[plugins]\ndisabled = [\"views\"]\n").unwrap();
    let paths = PkgPaths::resolve(Some(&cfg));
    let on = |name: &str| {
        let (packs, _) = resolve_oss_static_plugin_packs(Some(&cfg)).unwrap();
        let listed = list_packages(&paths).unwrap();
        let entry = listed.packages.iter().find(|p| p.name == name).unwrap();
        let on = packs.iter().any(|(n, _)| *n == name);
        assert_eq!(entry.enabled, on, "{name}: `imp pkg list` must match the UI host");
        on
    };
    for &name in OPT_IN_UI_PACKS {
        assert!(!on(name), "{name} must start off");
        enable_target(&paths, name, &ToggleOpts::default()).unwrap();
        assert!(on(name), "{name} must turn on");
        disable_target(&paths, name, &ToggleOpts::default()).unwrap();
        assert!(!on(name), "{name} must turn off");
    }
    enable_target(&paths, "computer", &ToggleOpts::default()).unwrap();
    let raw = fs::read_to_string(&cfg).unwrap();
    assert!(raw.starts_with("# keep me"), "comments must survive: {raw}");
    assert!(raw.contains("[plugins.computer_policy]"), "{raw}");
    assert!(!raw.contains("computer_host"), "host control must stay a separate choice: {raw}");
}

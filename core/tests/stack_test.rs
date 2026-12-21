use impromptu_core::stack::{
    canonical_root_check, discover_assets_from_paths, enforce_stack_mutation_policy,
    filter_stack_by_labels, find_node_bin, is_pane_iframe_file, is_pinned_policy_group,
    merge_config_leaf_keys, parse_stack_entries, resolve_bootstrap_stack, resolve_stack,
    rewrite_relative_ts_imports, strip_typescript_cached, ts_cache_key, validate_pinned_policies_unmodified,
    validate_stack_entries, validate_stack_label, EmbeddedBaseManifest, InferredPluginKind,
    PolicyMutationRequest, StackEntry,
};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

#[test]
fn label_validation_and_duplicate_rejection() {
    assert!(validate_stack_label("base").is_ok());
    assert!(validate_stack_label("org-1_alpha").is_ok());
    assert!(validate_stack_label("").is_err());
    assert!(validate_stack_label("Upper").is_err());
    assert!(validate_stack_label("-bad").is_err());
    assert!(validate_stack_label("a/b").is_err());

    let dup = vec![
        StackEntry::on_disk("base", "/tmp/a"),
        StackEntry::on_disk("base", "/tmp/b"),
    ];
    let err = validate_stack_entries(&dup).unwrap_err();
    assert!(err.contains("duplicate"), "unexpected error: {err}");

    let raw = json!({
        "stack": [
            { "label": "base", "path": "/tmp/one" },
            { "label": "user", "path": "~/custom" }
        ]
    });
    let parsed = parse_stack_entries(&raw, Some(Path::new("/cfg"))).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].label, "base");
    assert_eq!(parsed[1].label, "user");
    assert!(!parsed[1].path.as_ref().unwrap().to_string_lossy().contains('~') || std::env::var_os("HOME").is_none());

    let rel_raw = json!({
        "stack": [{ "label": "local", "path": "./layer" }]
    });
    let rel_parsed = parse_stack_entries(&rel_raw, Some(Path::new("/cfg"))).unwrap();
    assert_eq!(rel_parsed[0].path.as_deref(), Some(Path::new("/cfg/./layer")));
}

#[test]
fn two_layer_three_layer_and_four_layer_resolution_plus_fallback() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("base");
    let org = tmp.path().join("org");
    let team = tmp.path().join("team");
    let scratch = tmp.path().join("scratch");

    // Base config + plugins.
    write_file(
        &base.join("config.toml"),
        "default_timeout = 30\n[ui]\ntheme = \"light\"\nfont = \"mono\"\ntags = [\"a\"]\n",
    );
    write_file(
        &base.join("plugins/alpha/plugin.toml"),
        "name = \"alpha\"\ncmd = [\"impromptu-alpha\"]\n",
    );
    write_file(
        &base.join("plugins/my-skill/SKILL.md"),
        "# Base skill\n",
    );

    // Org layer (neutral OSS label).
    write_file(
        &org.join("config.toml"),
        "[[stack]]\nlabel = \"nested\"\npath = \"/ignored\"\n[ui]\ntheme = \"dark\"\ntags = [\"b\"]\n",
    );
    write_file(
        &org.join("plugins/alpha/plugin.toml"),
        "name = \"alpha\"\n# UI-only override omits cmd\n",
    );
    write_file(
        &org.join("plugins/org-theme/ui/theme.css"),
        ":root { --accent: blue; }\n",
    );

    // 2-layer [base, org]
    let two = resolve_stack(
        &[
            StackEntry {
                base_rev: Some("r1".into()),
                ..StackEntry::on_disk("base", &base)
            },
            StackEntry::on_disk("org", &org),
        ],
        &[],
    )
    .unwrap();
    assert_eq!(two.config["default_timeout"], json!(30));
    assert_eq!(two.config["ui"]["theme"], json!("dark"));
    assert_eq!(two.config["ui"]["font"], json!("mono"));
    assert_eq!(two.config["ui"]["tags"], json!(["b"]));
    assert!(two.config.get("stack").is_none());
    assert!(two.diagnostics.iter().any(|d| d.code == "nested_stack_ignored"));

    let alpha2 = two.plugins.get("alpha").unwrap();
    assert_eq!(alpha2.provenance.winning_label, "org");
    assert_eq!(alpha2.provenance.shadowed_labels, vec!["base"]);
    assert!(!alpha2.provenance.cmd_overridden);
    assert_eq!(alpha2.provenance.base_rev.as_deref(), Some("r1"));
    assert_eq!(two.plugins.get("my-skill").unwrap().kind, InferredPluginKind::Skill);
    assert_eq!(two.plugins.get("org-theme").unwrap().kind, InferredPluginKind::Theme);

    // Team layer adds layout + overrides alpha cmd (OOP shadow).
    write_file(
        &team.join("plugins/team-layout/ui/layouts/default.json"),
        "{\"panes\":[]}\n",
    );
    write_file(
        &team.join("plugins/alpha/plugin.toml"),
        "name = \"alpha\"\ncmd = [\"./custom-alpha\"]\n",
    );
    // Scratch layer overrides alpha again with UI-only + disables my-skill.
    write_file(
        &scratch.join("config.toml"),
        "[plugins.my-skill]\nenabled = false\n",
    );
    write_file(
        &scratch.join("plugins/alpha/plugin.toml"),
        "name = \"alpha\"\ncmd = [\"./scratch-alpha\"]\n",
    );

    let four_entries = vec![
        StackEntry::on_disk("base", &base),
        StackEntry::on_disk("org", &org),
        StackEntry::on_disk("team", &team),
        StackEntry::on_disk("scratch", &scratch),
    ];
    let four = resolve_stack(&four_entries, &[]).unwrap();
    let alpha4 = four.plugins.get("alpha").unwrap();
    assert_eq!(alpha4.provenance.winning_label, "scratch");
    assert_eq!(alpha4.provenance.shadowed_labels, vec!["base", "org", "team"]);
    assert!(alpha4.provenance.cmd_overridden);
    assert!(!four.plugins.get("my-skill").unwrap().enabled);
    assert_eq!(four.plugins.get("team-layout").unwrap().kind, InferredPluginKind::Layout);

    // Removing the scratch override falls back cleanly to team.
    std::fs::remove_dir_all(scratch.join("plugins/alpha")).unwrap();
    let fallback = resolve_stack(&four_entries, &[]).unwrap();
    assert_eq!(fallback.plugins.get("alpha").unwrap().provenance.winning_label, "team");

    // Safe mode `--stack base` and subset `--stack base,team` preserve stack order.
    let safe = filter_stack_by_labels(&four_entries, "base").unwrap();
    assert_eq!(safe.len(), 1);
    assert_eq!(safe[0].label, "base");

    let subset = filter_stack_by_labels(&four_entries, "team,base").unwrap();
    let labels: Vec<&str> = subset.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(labels, vec!["base", "team"]);

    let unknown = filter_stack_by_labels(&four_entries, "nope").unwrap_err();
    assert!(unknown.contains("unknown stack label 'nope'"));
    assert!(unknown.contains("base, org, team, scratch"));
}

#[test]
fn bootstrap_precedence_and_embedded_base_hydration() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let base_dir = tmp.path().join("base");
    let user_dir = tmp.path().join("user");
    std::fs::create_dir_all(&base_dir).unwrap();
    std::fs::create_dir_all(&user_dir).unwrap();
    write_file(
        &cfg,
        &format!(
            "[[stack]]\nlabel = \"base\"\npath = \"{}\"\n[[stack]]\nlabel = \"user\"\npath = \"{}\"\n",
            base_dir.display(),
            user_dir.display()
        ),
    );
    let defaults = vec![StackEntry::embedded("base", Some("v0".into()))];

    // Config overrides defaults.
    let from_cfg = resolve_bootstrap_stack(None, None, Some(&cfg), &defaults).unwrap();
    assert_eq!(from_cfg.len(), 2);
    assert_eq!(from_cfg[1].label, "user");

    // Env overrides config.
    let from_env = resolve_bootstrap_stack(None, Some("base"), Some(&cfg), &defaults).unwrap();
    assert_eq!(from_env.len(), 1);
    assert_eq!(from_env[0].label, "base");

    // CLI overrides env.
    let from_cli = resolve_bootstrap_stack(Some("user"), Some("base"), Some(&cfg), &defaults).unwrap();
    assert_eq!(from_cli.len(), 1);
    assert_eq!(from_cli[0].label, "user");

    // Embedded fallback hydrates when path is omitted.
    let embedded = [EmbeddedBaseManifest {
        name: "compaction".into(),
        manifest_toml: "name = \"compaction\"\n",
        base_rev: Some("emb-1".into()),
    }];
    let resolved = resolve_stack(&defaults, &embedded).unwrap();
    let unit = resolved.plugins.get("compaction").unwrap();
    assert!(unit.embedded_fallback);
    assert_eq!(unit.provenance.winning_label, "base");
    assert_eq!(unit.provenance.base_rev.as_deref(), Some("v0"));

    let resolved_no_entry_rev =
        resolve_stack(&[StackEntry::embedded("base", None)], &embedded).unwrap();
    assert_eq!(
        resolved_no_entry_rev.plugins.get("compaction").unwrap().provenance.base_rev.as_deref(),
        Some("emb-1")
    );
}

#[test]
fn dir_name_mismatch_rejected() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("base");
    write_file(
        &base.join("plugins/wrong_dir/plugin.toml"),
        "name = \"real_name\"\n",
    );
    let err = resolve_stack(&[StackEntry::on_disk("base", &base)], &[]).unwrap_err();
    assert!(err.contains("does not match manifest name"), "got: {err}");
}

#[test]
fn pinned_policy_survives_shadowing_and_blocks_unprivileged_mutation() {
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("base");
    let user = tmp.path().join("user");

    write_file(
        &base.join("plugins/fs/plugin.toml"),
        "name = \"fs\"\n[[groups]]\nname = \"fs\"\nkind = \"capability\"\n[[groups]]\nname = \"safe_fs\"\nkind = \"policy\"\n",
    );
    // User shadows `fs` with a capability-only + custom cmd override.
    write_file(
        &user.join("plugins/fs/plugin.toml"),
        "name = \"fs\"\ncmd = [\"./my-fs\"]\n[[groups]]\nname = \"fs\"\nkind = \"capability\"\n",
    );
    let resolved = resolve_stack(
        &[
            StackEntry::on_disk("base", &base),
            StackEntry::on_disk("user", &user),
        ],
        &[],
    )
    .unwrap();
    assert!(is_pinned_policy_group(&resolved, "safe_fs"));
    let fs_unit = resolved.plugins.get("fs").unwrap();
    assert_eq!(fs_unit.provenance.winning_label, "user");
    assert!(fs_unit.provenance.cmd_overridden);
    assert_eq!(fs_unit.pinned_policies.len(), 1);
    assert_eq!(fs_unit.pinned_policies[0].group, "safe_fs");
    assert_eq!(fs_unit.pinned_policies[0].label, "base");

    // Unprivileged mutations must be refused.
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            modifies_stack: true,
            ..Default::default()
        }
    )
    .is_err());
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            disabled_groups: &["safe_fs".into()],
            ..Default::default()
        }
    )
    .is_err());
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            modified_config_keys: &["safe_fs.allow_write".into()],
            ..Default::default()
        }
    )
    .is_err());
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            spawned_cmd_plugins: &[("fs".into(), false)],
            ..Default::default()
        }
    )
    .is_err());
    // Operator-approved cmd spawn & privileged operator mutations succeed.
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            spawned_cmd_plugins: &[("fs".into(), true)],
            ..Default::default()
        }
    )
    .is_ok());
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            privileged_operator: true,
            modifies_stack: true,
            disabled_groups: &["safe_fs".into()],
            ..Default::default()
        }
    )
    .is_ok());

    // Config-diff policy guard.
    let lower = json!({ "safe_fs": { "enabled": true } });
    let tamper_disable = json!({ "plugins": { "disabled": ["safe_fs"] } });
    let tamper_key = json!({ "safe_fs": { "enabled": false } });
    let tamper_stack = json!({ "stack": [{ "label": "evil", "path": "/tmp" }] });
    let tamper_owner_list = json!({ "plugins": { "disabled": ["fs"] } });
    let tamper_owner_table = json!({ "plugins": { "fs": { "enabled": false } } });
    let tamper_owner_top = json!({ "fs": { "enabled": false } });
    let allow_owner_cap_key = json!({ "plugins": { "fs": { "max_bytes": 1024 } } });
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &tamper_disable, false).is_err());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &tamper_key, false).is_err());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &tamper_stack, false).is_err());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &tamper_owner_list, false).is_err());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &tamper_owner_table, false).is_err());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &tamper_owner_top, false).is_err());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &allow_owner_cap_key, false).is_ok());
    assert!(validate_pinned_policies_unmodified(&resolved, &lower, &lower, false).is_ok());

    // Enforce helper also rejects disabling the owning plugin or toggling its enabled key.
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            disabled_groups: &["fs".into()],
            ..Default::default()
        }
    )
    .is_err());
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            modified_config_keys: &["plugins.fs.enabled".into()],
            ..Default::default()
        }
    )
    .is_err());
    assert!(enforce_stack_mutation_policy(
        &resolved,
        &PolicyMutationRequest {
            modified_config_keys: &["plugins.disabled".into()],
            ..Default::default()
        }
    )
    .is_err());
}

#[test]
fn leaf_merge_and_asset_discovery_helpers() {
    let mut base = json!({ "a": 1, "nested": { "x": true, "y": "old" }, "list": [1, 2] });
    merge_config_leaf_keys(&mut base, &json!({ "nested": { "y": "new", "z": 3 }, "list": [9] }));
    assert_eq!(base, json!({ "a": 1, "nested": { "x": true, "y": "new", "z": 3 }, "list": [9] }));

    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("assets");
    write_file(&root.join("a.html"), "<h1>ok</h1>");
    write_file(&root.join("b.js"), "export const x = 1;");
    let discovered = discover_assets_from_paths(
        &[root.to_string_lossy().into_owned()],
        None,
        &[],
        "widgets",
        &canonical_root_check,
        &|p| p.extension().is_some(),
    )
    .unwrap();
    assert_eq!(discovered.len(), 2);
    assert!(is_pane_iframe_file(Path::new("pane.HTML")));
    assert!(!is_pane_iframe_file(Path::new("pane.ts")));
}

#[test]
fn typescript_import_rewrite_and_node22_strip_cache() {
    let src = "import { a } from './helper.ts';\nimport { b } from '../shared/mod.mts';\nconst note = 'file.ts';\n";
    let rewritten = rewrite_relative_ts_imports(src);
    assert!(rewritten.contains("'./helper.js'"), "got: {rewritten}");
    assert!(rewritten.contains("'../shared/mod.mjs'"), "got: {rewritten}");
    assert!(rewritten.contains("'file.ts'"), "must not rewrite unrelated string: {rewritten}");

    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("cache");
    let js_file = tmp.path().join("plain.js");
    let css_file = tmp.path().join("theme.css");
    let ts_file = tmp.path().join("widget.ts");
    let bad_ts = tmp.path().join("bad.ts");
    write_file(&js_file, "export const ok = 1;\n");
    write_file(&css_file, ":root { color: red; }\n");
    let ts_src = "import { x } from './dep.ts';\nexport const answer: number = 42;\nexport function greet(name: string): string { return name + String(x); }\n";
    write_file(&ts_file, ts_src);
    write_file(&bad_ts, "const a = 1;\nexport const broken: = 2;\n");

    // Traversal rejected & .js/.css passthrough.
    assert!(strip_typescript_cached(Path::new("../escape.ts"), &cache_dir, None).is_err());
    assert_eq!(strip_typescript_cached(&js_file, &cache_dir, None).unwrap(), js_file);
    assert_eq!(strip_typescript_cached(&css_file, &cache_dir, None).unwrap(), css_file);

    let Ok(node_bin) = find_node_bin(None) else {
        eprintln!("skipping live node >= 22 stripTypeScriptTypes test: node not on PATH / IMPROMPTU_NODE");
        return;
    };

    let expected_cached = cache_dir.join(format!("{}.js", ts_cache_key(ts_src)));
    let out1 = strip_typescript_cached(&ts_file, &cache_dir, Some(&node_bin)).unwrap();
    assert_eq!(out1, expected_cached);
    let content = std::fs::read_to_string(&out1).unwrap();
    assert!(content.contains("'./dep.js'"), "got: {content}");
    assert!(!content.contains(": number"), "types must be stripped: {content}");

    // Cache hit preserves existing file without rewrite.
    let mtime1 = std::fs::metadata(&out1).unwrap().modified().unwrap();
    let out2 = strip_typescript_cached(&ts_file, &cache_dir, Some(&node_bin)).unwrap();
    assert_eq!(out2, out1);
    assert_eq!(std::fs::metadata(&out2).unwrap().modified().unwrap(), mtime1);

    // Concurrent compiles are atomic and consistent.
    let ts_shared = Arc::new(ts_file);
    let cache_shared = Arc::new(tmp.path().join("concurrent_cache"));
    let node_shared = Arc::new(node_bin.clone());
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let t = Arc::clone(&ts_shared);
            let c = Arc::clone(&cache_shared);
            let n = Arc::clone(&node_shared);
            std::thread::spawn(move || strip_typescript_cached(&t, &c, Some(&n)).unwrap())
        })
        .collect();
    for h in handles {
        let p = h.join().unwrap();
        assert!(std::fs::read_to_string(p).unwrap().contains("export const answer"));
    }

    // Invalid TS reports source file and line info across Node/amaro formats:
    // Node 24+ emits `bad.ts:2` (or `bad.ts:2:<col>`), while Node 22/23 amaro
    // emits a miette span header (`,-[2:1]` or `╭─[2:1]`) after the `bad.ts` prefix.
    let err = strip_typescript_cached(&bad_ts, &cache_dir, Some(&node_bin)).unwrap_err();
    let has_file_line_2 = err
        .match_indices("bad.ts:2")
        .any(|(idx, m)| !err[idx + m.len()..].starts_with(|c: char| c.is_ascii_digit()));
    let has_span_line_2 = err.contains("-[2:") || err.contains("─[2:");
    assert!(
        err.contains("bad.ts") && (has_file_line_2 || has_span_line_2),
        "expected bad.ts line 2 in error, got: {err}"
    );
    let _: Value = json!({ "ok": true });
}

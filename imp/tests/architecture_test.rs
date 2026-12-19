//! Mechanical architectural invariants for `core/`, `plugins/agent/`, and thin `imp/` CLI.

use std::fs;
use std::path::{Path, PathBuf};

fn find_root_under(dir: &Path, depth: usize) -> Option<PathBuf> {
    if dir.join("core/src/lib.rs").is_file()
        && dir.join("imp/src/lib.rs").is_file()
        && dir.join("imp/src/bin/imp.rs").is_file()
    {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_root_under(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn workspace_root() -> PathBuf {
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(manifest).parent().expect("imp manifest parent");
        if p.join("core/src/lib.rs").is_file() && p.join("imp/src/lib.rs").is_file() {
            return p.to_path_buf();
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_root_under(Path::new(&srcdir), 8) {
            return found;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_root_under(&cwd, 6) {
            return found;
        }
    }
    panic!("could not locate impromptu workspace root");
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|e| e.expect("dir entry").path())
        .collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_rs_files(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

fn strip_line_comment(line: &str) -> &str {
    line.split("//").next().unwrap_or("")
}

fn contains_impl_for(code: &str, trait_name: &str) -> bool {
    let tokens: Vec<&str> = code
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .collect();
    tokens.contains(&"impl") && tokens.windows(2).any(|w| w[0] == trait_name && w[1] == "for")
}

#[test] // allow_core_test
fn imp_cli_src_must_stay_thin_and_only_wrap_agent() {
    let root = workspace_root();
    let imp_rs = root.join("imp/src/bin/imp.rs");
    let raw = fs::read_to_string(&imp_rs).unwrap();
    let loc = raw.lines().count();
    assert!(loc <= 30, "imp/src/bin/imp.rs grew to {loc} LOC (cap 30; keep imp CLI thin)");
    let mut violations = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let code = strip_line_comment(line);
        for trait_name in ["Model", "NativePlugin", "Func", "Source"] {
            if contains_impl_for(code, trait_name) {
                violations.push(format!(
                    "imp/src/bin/imp.rs:{}: forbidden `impl {trait_name} for`",
                    idx + 1
                ));
            }
        }
        for hook in [".on(", ".observe(", ".source(", ".tool("] {
            if code.contains(hook) {
                violations.push(format!("imp/src/bin/imp.rs:{}: forbidden `{hook}`", idx + 1));
            }
        }
    }
    assert!(violations.is_empty(), "thin imp CLI violations:\n{}", violations.join("\n"));
}

#[test] // allow_core_test
fn plugins_agent_lib_must_stay_composition_focused() {
    let root = workspace_root();
    for rel in [
        "imp/src/lib.rs",
        "imp/src/wiring.rs",
        "imp/src/wiring/oop.rs",
        "imp/src/wiring/setup.rs",
        "imp/src/wiring/store_swarm.rs",
    ] {
        let raw = fs::read_to_string(root.join(rel)).unwrap();
        if rel == "imp/src/lib.rs" {
            let loc = raw.lines().count();
            assert!(loc <= 465, "{rel} grew to {loc} LOC (cap 465)");
        }
        for (idx, line) in raw.lines().enumerate() {
            let code = strip_line_comment(line);
            for trait_name in ["Model", "NativePlugin", "Func", "Source"] {
                assert!(
                    !contains_impl_for(code, trait_name),
                    "{rel}:{}: forbidden `impl {trait_name} for`",
                    idx + 1
                );
            }
        }
    }
}

#[test] // allow_core_test
fn core_src_must_stay_trimmed() {
    let root = workspace_root();
    let mut files = Vec::new();
    collect_rs_files(&root.join("core/src"), &mut files);
    assert!(!files.is_empty(), "expected .rs files under core/src");
    let allowed_core_files =
        ["core/src/emit.rs", "core/src/kernel.rs", "core/src/lib.rs", "core/src/types.rs"];

    let mut total_core_loc = 0usize;
    let mut violations = Vec::new();
    for path in &files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        if !allowed_core_files.contains(&rel.as_str()) {
            violations.push(format!(
                "{rel}: unexpected module in core/src (host/plugin/rpc/config/policy belong in host/)"
            ));
        }
        let raw = fs::read_to_string(path).unwrap();
        let loc = raw.lines().count();
        total_core_loc += loc;
        if rel == "core/src/lib.rs" {
            assert!(loc <= 650, "core/src/lib.rs grew to {loc} LOC (cap 650; keep core minimal)");
        }
        for (idx, line) in raw.lines().enumerate() {
            let code = strip_line_comment(line);
            for banned in [
                "impromptu_host",
                "crate::plugin",
                "crate::config",
                "crate::rpc",
                "crate::process",
                "crate::policy",
                "crate::input",
                "NoopModel",
                "has_model",
                "RecordPolicy",
                "#[serde(alias",
                "set_tap",
                "clear_tap",
                "observe",
                "as_observer",
                "drain_observers",
            ] {
                if code.contains(banned) {
                    violations.push(format!("{rel}:{}: banned `{banned}` in core/src", idx + 1));
                }
            }
        }
    }
    assert!(
        total_core_loc <= 2000,
        "core/src/ grew to {total_core_loc} LOC (cap 2000; host concerns belong in host/)"
    );
    if root.join("host/src").is_dir() {
        let mut host_files = Vec::new();
        collect_rs_files(&root.join("host/src"), &mut host_files);
        for path in &host_files {
            let rel = path.strip_prefix(&root).unwrap().display().to_string();
            let raw = fs::read_to_string(path).unwrap();
            for (idx, line) in raw.lines().enumerate() {
                let code = strip_line_comment(line);
                for banned in [
                    "NoopModel",
                    "has_model",
                    "RecordPolicy",
                    "#[serde(alias",
                    "set_tap",
                    "clear_tap",
                    "observe",
                    "as_observer",
                    "drain_observers",
                ] {
                    if code.contains(banned)
                        && !(banned == "observe" && rel.starts_with("host/src/plugin/"))
                    {
                        violations
                            .push(format!("{rel}:{}: banned `{banned}` in host/src", idx + 1));
                    }
                }
            }
        }
    }
    assert!(violations.is_empty(), "core/host trim violations:\n{}", violations.join("\n"));
}

#[test] // allow_core_test
fn zero_native_plugin_anywhere() {
    let root = workspace_root();
    let mut files = Vec::new();
    for dir in ["core", "host", "plugins", "imp", "google", "ui", "eval"] {
        let p = root.join(dir);
        if p.exists() {
            collect_rs_files(&p, &mut files);
        }
    }
    let mut violations = Vec::new();
    for path in &files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        if rel == "imp/tests/architecture_test.rs" {
            continue;
        }
        let raw = fs::read_to_string(path).unwrap();
        for (idx, line) in raw.lines().enumerate() {
            let code = strip_line_comment(line);
            if code.contains("trait NativePlugin") || contains_impl_for(code, "NativePlugin") {
                violations.push(format!("{rel}:{}: forbidden `NativePlugin`", idx + 1));
            }
            if let Some(rest) = code.trim_start().strip_prefix("pub struct ") {
                let ident: String =
                    rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                if ident.ends_with("Plugin") {
                    violations.push(format!("{rel}:{}: forbidden `pub struct {ident}`", idx + 1));
                }
            }
            for legacy in [
                concat!("Turn", "Plugin"),
                concat!("Fs", "Tools"),
                concat!("Shell", "Tools"),
            ] {
                if code
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|tok| tok == legacy)
                {
                    violations.push(format!("{rel}:{}: forbidden legacy `{legacy}`", idx + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "NativePlugin / *Plugin / legacy names must remain deleted:\n{}",
        violations.join("\n")
    );
}

#[test] // allow_core_test
fn core_src_purity_four_files_four_deps_and_loc_budget() {
    let root = workspace_root();
    let mut core_files = Vec::new();
    collect_rs_files(&root.join("core/src"), &mut core_files);
    assert_eq!(core_files.len(), 4, "core/src/ must have exactly 4 files: {core_files:?}");
    let mut total_loc = 0usize;
    let forbidden = [
        "Model",
        "Message",
        "Part",
        "ToolCall",
        "ToolResult",
        "ModelReply",
        "StreamChunk",
        "DoorClass",
        "StatePatch",
        "TurnDriver",
        "ToolAuthorizer",
        "schema_for",
        "schemars",
        "async_trait",
    ];
    for path in &core_files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        let raw = fs::read_to_string(path).unwrap();
        total_loc += raw.lines().count();
        for (idx, line) in raw.lines().enumerate() {
            let code = strip_line_comment(line);
            for sym in forbidden {
                assert!(
                    !code
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .any(|tok| tok == sym),
                    "{rel}:{}: forbidden LLM/tool-policy symbol `{sym}` in core/src/",
                    idx + 1
                );
            }
        }
    }
    assert!(total_loc <= 1050, "core/src/ exceeded 1,050 LOC budget: {total_loc} LOC");
    let manifest = fs::read_to_string(root.join("core/Cargo.toml")).unwrap();
    for banned_dep in ["schemars", "async-trait", "impromptu_host"] {
        assert!(!manifest.contains(banned_dep), "core/Cargo.toml must not depend on {banned_dep}");
    }
}

#[test] // allow_core_test
fn imp_links_builtin_plugins_only_through_builtins_module() {
    let root = workspace_root();
    let mut manifests = vec!["imp/Cargo.toml"];
    // `imp/BUILD` is omitted in stripped OSS exports (`BUILD` files excluded),
    // while monorepo builds (`BUILD` at root or `imp/BUILD` in test data) keep it enforced.
    if root.join("imp/BUILD").exists() || root.join("BUILD").exists() {
        manifests.push("imp/BUILD");
    }
    for rel in manifests {
        let raw = fs::read_to_string(root.join(rel)).unwrap();
        let tokens: Vec<&str> = raw
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|s| !s.is_empty())
            .collect();
        for crate_name in ["impromptu_store_proto", "impromptu_tags", "rusqlite"] {
            assert!(
                !tokens.contains(&crate_name),
                "{rel} must not depend on {crate_name} at compile time"
            );
        }
        // Cargo forbids listing `impromptu_store` twice under different names and unifies
        // `features = ["sqlite"]` onto `impromptu_store` directly, while non-unifying
        // `imp/BUILD` keeps `impromptu_store` zero-SQLite and links `impromptu_store_sqlite`
        // separately. In both graphs, SQLite symbols stay isolated to `imp/src/builtins.rs`.
        if rel == "imp/Cargo.toml" {
            assert!(
                !tokens.contains(&"impromptu_store_sqlite"),
                "imp/Cargo.toml must not declare a duplicate impromptu_store_sqlite alias"
            );
        } else {
            for line in raw.lines() {
                let trimmed = line.trim();
                if (trimmed.starts_with("impromptu_store ")
                    || trimmed.starts_with("impromptu_store=")
                    || trimmed.starts_with("impromptu_store."))
                    && trimmed.contains("sqlite")
                {
                    panic!("{rel} must not enable sqlite directly on impromptu_store: {trimmed}");
                }
            }
        }
    }
    // Headless `impromptu` rust_library stays free of `impromptu_ui`.
    if root.join("imp/BUILD").exists() {
        let build_raw = fs::read_to_string(root.join("imp/BUILD")).unwrap();
        let lib_stanza = build_raw.split("rust_binary(").next().unwrap_or("");
        assert!(
            !lib_stanza.contains("impromptu_ui"),
            "imp/BUILD headless `impromptu` rust_library must not depend on `impromptu_ui`"
        );
    }
    // Linked 1P OSS runtime plugins are wired strictly via `imp/src/builtins.rs`
    // over `host::rpc` (in-process duplex), never imported across the rest of `imp/src/`.
    let builtins_only = [
        "impromptu_compaction",
        "impromptu_cron",
        "impromptu_feedback",
        "impromptu_fs",
        "impromptu_knowledge",
        "impromptu_mcp",
        "impromptu_models",
        "impromptu_net",
        "impromptu_shell",
        "impromptu_skills",
        "impromptu_speech2text",
        "impromptu_store_sqlite",
        "SqliteStoreOpener",
        "SqliteBackend",
        "DefaultStoreOpener",
        "open_sqlite_store",
        "open_sqlite_in_memory",
        "compact_sqlite_store",
        "temp_sqlite",
        "impromptu_tape",
        "impromptu_telemetry",
        "impromptu_workbench",
        "impromptu_workspace",
    ];
    let mut imp_files = Vec::new();
    collect_rs_files(&root.join("imp/src"), &mut imp_files);
    for path in imp_files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        if rel == "imp/src/builtins.rs" {
            continue;
        }
        let raw = fs::read_to_string(&path).unwrap();
        for (idx, line) in raw.lines().enumerate() {
            let code = strip_line_comment(line);
            let has_sqlite_mod = code.match_indices("impromptu_store::sqlite").any(|(pos, m)| {
                !code[pos + m.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            });
            assert!(
                !has_sqlite_mod,
                "{rel}:{}: `impromptu_store::sqlite` may only be referenced from imp/src/builtins.rs",
                idx + 1
            );
            for tok in code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                assert!(
                    !builtins_only.contains(&tok),
                    "{rel}:{}: `{tok}` may only be referenced from imp/src/builtins.rs",
                    idx + 1
                );
            }
        }
    }
}

#[test] // allow_core_test
fn imp_must_not_reintroduce_supervisor_lifecycle_or_nix() {
    let root = workspace_root();
    for retired in [
        "imp/src/supervisor.rs",
        "imp/src/lifecycle.rs",
        "imp/src/lifecycle",
        "imp/tests/supervisor_test.rs",
        "imp/tests/lifecycle_test.rs",
        "imp/tests/node_watch_test.rs",
    ] {
        assert!(
            !root.join(retired).exists(),
            "{retired} was extracted into plugins/swarm/ in Wave 3 and must not be re-introduced"
        );
    }
    let cargo_raw = fs::read_to_string(root.join("imp/Cargo.toml")).unwrap();
    for line in cargo_raw.lines() {
        let t = line.trim();
        assert!(
            !(t.starts_with("nix.") || t.starts_with("nix ") || t.starts_with("nix=")),
            "imp/Cargo.toml must not depend on `nix` (PGID process supervision lives in host/ & plugins/swarm/): {t}"
        );
    }
    if root.join("imp/BUILD").exists() {
        let build_raw = fs::read_to_string(root.join("imp/BUILD")).unwrap();
        let lib_stanza = build_raw.split("rust_binary(").next().unwrap_or("");
        assert!(
            !lib_stanza.contains("/rust/nix/"),
            "imp/BUILD `impromptu` rust_library must not depend on `nix`"
        );
    }
}


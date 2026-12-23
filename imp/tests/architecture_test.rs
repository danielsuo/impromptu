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
    let allowed_core_files = [
        "core/src/child.rs",
        "core/src/config.rs",
        "core/src/contracts.rs",
        "core/src/emit.rs",
        "core/src/kernel.rs",
        "core/src/lib.rs",
        "core/src/plugin/lifecycle.rs",
        "core/src/plugin/mod.rs",
        "core/src/plugin/peer.rs",
        "core/src/plugin/protocol.rs",
        "core/src/plugin/validate.rs",
        "core/src/redact.rs",
        "core/src/rpc/mod.rs",
        "core/src/rpc/schema.rs",
        "core/src/rpc/transport/loop_io.rs",
        "core/src/rpc/transport/mod.rs",
        "core/src/rpc/transport/registry.rs",
        "core/src/types.rs",
        "core/src/watch.rs",
    ];

    let mut total_core_loc = 0usize;
    let mut violations = Vec::new();
    for path in &files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        if !allowed_core_files.contains(&rel.as_str())
            && !rel.starts_with("core/src/plugin/")
            && rel != "core/src/stack.rs"
        {
            violations.push(format!(
                "{rel}: unexpected module in core/src (domain/turn/model/policy belong in plugins/)"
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
                "impromptu_store",
                "impromptu_ui",
                "crate::process",
                "crate::policy",
                "crate::input",
                "crate::turn",
                "crate::model",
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
                    && !(banned == "observe"
                        && (rel.starts_with("core/src/plugin/") || rel == "core/src/contracts.rs"))
                {
                    violations.push(format!("{rel}:{}: banned `{banned}` in core/src", idx + 1));
                }
            }
        }
    }
    assert!(
        total_core_loc <= 16000,
        "core/src/ grew to {total_core_loc} LOC (ratified Option A substrate budget <= 16000)"
    );
    assert!(
        !root.join("host").exists(),
        "retired host/ directory must remain permanently deleted (0 files, 0 LOC)"
    );
    assert!(violations.is_empty(), "core trim violations:\n{}", violations.join("\n"));
}

#[test] // allow_core_test
fn zero_native_plugin_anywhere() {
    let root = workspace_root();
    assert!(!root.join("host").exists(), "retired host/ directory must remain deleted");
    let mut files = Vec::new();
    for dir in ["core", "plugins", "imp", "google", "ui", "eval"] {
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
            if code.contains("impromptu_host") {
                violations.push(format!("{rel}:{}: forbidden `impromptu_host` reference", idx + 1));
            }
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
            for legacy in
                [concat!("Turn", "Plugin"), concat!("Fs", "Tools"), concat!("Shell", "Tools")]
            {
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
fn core_src_purity_substrate_deps_and_loc_budget() {
    let root = workspace_root();
    let mut core_files = Vec::new();
    collect_rs_files(&root.join("core/src"), &mut core_files);
    assert!(
        core_files.len() >= 4 && core_files.len() <= 32,
        "core/src/ file count out of bounds: {}",
        core_files.len()
    );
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
        "DoorVerdict",
        "Llm",
        "Token",
        "Prompt",
        "Completion",
        "StatePatch",
        "TurnDriver",
        "ToolAuthorizer",
        "StoreBackend",
        "rusqlite",
        "async_trait",
    ];
    for path in &core_files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        let raw = fs::read_to_string(path).unwrap();
        total_loc += raw.lines().count();
        let stripped = strip_rust_strings_and_comments(&raw);
        for (idx, code) in stripped.lines().enumerate() {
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
    assert!(
        total_loc <= 16000,
        "core/src/ exceeded 16,000 LOC ratified Option A substrate budget: {total_loc} LOC"
    );
    let manifest = fs::read_to_string(root.join("core/Cargo.toml")).unwrap();
    for banned_dep in ["async-trait", "toml_edit", "rusqlite"] {
        assert!(!manifest.contains(banned_dep), "core/Cargo.toml must not depend on {banned_dep}");
    }
    let mut in_deps = false;
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps =
                matches!(trimmed, "[dependencies]" | "[dev-dependencies]" | "[build-dependencies]");
            continue;
        }
        if !in_deps {
            continue;
        }
        for tok in trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            assert!(
                !tok.starts_with("impromptu_") || tok == "impromptu_core",
                "core/Cargo.toml must not depend on sibling crate `{tok}`"
            );
        }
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
        "impromptu_codemode",
        "impromptu_compaction",
        "impromptu_cron",
        "impromptu_feedback",
        "impromptu_flywheel",
        "impromptu_fs",
        "impromptu_github",
        "impromptu_knowledge",
        "impromptu_mcp",
        "impromptu_net",
        "impromptu_shell",
        "impromptu_skills",
        "impromptu_speech2text",
        "impromptu_store_sqlite",
        "impromptu_tasks",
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
    let mut imp_files = Vec::new();
    collect_rs_files(&root.join("imp/src"), &mut imp_files);
    for path in imp_files {
        let rel = path.strip_prefix(&root).unwrap().display().to_string();
        let raw = fs::read_to_string(&path).unwrap();
        for (idx, line) in raw.lines().enumerate() {
            let code = strip_line_comment(line);
            for forbidden in
                ["nix::sys::signal", "killpg", "setpgid", "setsid", "nix::unistd::fork"]
            {
                assert!(
                    !code.contains(forbidden),
                    "{rel}:{}: imp/src must not use process-supervision/signal `nix` API `{forbidden}` (termios/poll only in imp/src/repl/tty.rs)",
                    idx + 1
                );
            }
            if rel != "imp/src/repl/tty.rs" {
                let uses_nix = code.match_indices("nix::").any(|(pos, _)| {
                    pos == 0
                        || !code.as_bytes()[pos - 1].is_ascii_alphanumeric()
                            && code.as_bytes()[pos - 1] != b'_'
                });
                assert!(
                    !uses_nix,
                    "{rel}:{}: `nix::` in imp/src is restricted to termios/poll in imp/src/repl/tty.rs",
                    idx + 1
                );
            }
        }
    }
}

/// Masks Rust comments and double-quoted / raw string literals while preserving newlines so
/// identifier purity checks ignore literal header names such as `"X-CSRF-Token"`.
fn strip_rust_strings_and_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < n && depth > 0 {
                if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else if bytes[i] == b'r'
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
            && i + 1 < n
            && (bytes[i + 1] == b'"' || bytes[i + 1] == b'#')
        {
            let mut j = i + 1;
            while j < n && bytes[j] == b'#' {
                j += 1;
            }
            if j < n && bytes[j] == b'"' {
                let hashes = j - (i + 1);
                i = j + 1;
                out.push(' ');
                while i < n {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    } else if bytes[i] == b'"'
                        && i + hashes < n
                        && bytes[i + 1..=i + hashes].iter().all(|&b| b == b'#')
                    {
                        i += hashes + 1;
                        break;
                    }
                    i += 1;
                }
            } else {
                out.push('r');
                i += 1;
            }
        } else if bytes[i] == b'\'' {
            // Skip char/byte literals (`'"'`, `'\''`, `'\\'`) without consuming lifetimes (`'a`).
            if i + 2 < n && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                out.push(' ');
                i += 3;
            } else if i + 2 < n && bytes[i + 1] == b'\\' {
                let mut j = i + 3;
                while j < n && bytes[j] != b'\'' && bytes[j] != b'\n' {
                    j += 1;
                }
                if j < n && bytes[j] == b'\'' {
                    out.push(' ');
                    i = j + 1;
                } else {
                    out.push('\'');
                    i += 1;
                }
            } else {
                out.push('\'');
                i += 1;
            }
        } else if bytes[i] == b'"' {
            i += 1;
            out.push(' ');
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    if bytes[i + 1] == b'\n' {
                        out.push('\n');
                    }
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_cargo_pkg_and_deps(
    path: &Path,
) -> (String, std::collections::BTreeSet<String>, std::collections::BTreeSet<String>) {
    let raw = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let mut section = String::new();
    let mut name = None;
    let mut deps = std::collections::BTreeSet::new();
    let mut all_deps = std::collections::BTreeSet::new();
    for line in raw.lines() {
        let s = line.split('#').next().unwrap_or("").trim();
        if s.is_empty() {
            continue;
        }
        if s.starts_with('[') && s.ends_with(']') {
            section = s[1..s.len() - 1].trim().to_string();
            continue;
        }
        let Some((lhs, rhs)) = s.split_once('=') else { continue };
        let key = lhs.split('.').next().unwrap_or("").trim();
        if section == "package" && key == "name" {
            name = Some(rhs.trim().trim_matches('"').to_string());
        } else if section == "dependencies" {
            deps.insert(key.to_string());
            all_deps.insert(key.to_string());
        } else if matches!(section.as_str(), "dev-dependencies" | "build-dependencies") {
            all_deps.insert(key.to_string());
        }
    }
    (name.unwrap_or_else(|| panic!("missing [package].name in {}", path.display())), deps, all_deps)
}

#[test] // allow_core_test
fn workspace_crate_dag_is_acyclic_and_host_is_deleted() {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    let root = workspace_root();
    assert!(!root.join("host").exists(), "retired host/ directory must remain permanently deleted");
    let mut manifests = Vec::new();
    for rel in ["core", "imp", "ui", "ui/embedded_assets", "eval"] {
        let p = root.join(rel).join("Cargo.toml");
        if p.is_file() {
            manifests.push(p);
        }
    }
    let plugins_dir = root.join("plugins");
    assert!(plugins_dir.is_dir(), "expected plugins/ directory in test workspace");
    let mut plugin_count = 0usize;
    for entry in fs::read_dir(&plugins_dir).unwrap().flatten() {
        let p = entry.path().join("Cargo.toml");
        if p.is_file() {
            plugin_count += 1;
            manifests.push(p);
        }
    }
    assert!(plugin_count >= 15, "expected all plugins/*/Cargo.toml, found {plugin_count}");

    for root_manifest in ["Cargo.toml", "BUILD", "imp/BUILD"] {
        let p = root.join(root_manifest);
        if p.is_file() {
            let txt = fs::read_to_string(&p).unwrap();
            assert!(
                !txt.contains("impromptu_host") && !txt.contains("impromptu/host"),
                "{root_manifest} must not reference deleted impromptu_host / host/"
            );
        }
    }

    let mut raw_deps: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for path in &manifests {
        let (name, deps, all_deps) = parse_cargo_pkg_and_deps(path);
        assert!(
            name != "impromptu_host" && !all_deps.contains("impromptu_host"),
            "workspace crate `{name}` ({}) must not depend on deleted impromptu_host",
            path.display()
        );
        raw_deps.insert(name, deps);
    }

    let nodes: BTreeSet<String> = raw_deps.keys().cloned().collect();
    let adj: BTreeMap<String, BTreeSet<String>> =
        raw_deps.into_iter().map(|(k, v)| (k, v.intersection(&nodes).cloned().collect())).collect();

    assert!(
        adj.get("impromptu_core").is_some_and(BTreeSet::is_empty),
        "impromptu_core must depend on 0 workspace crates: {:?}",
        adj.get("impromptu_core")
    );
    let turn_extra: Vec<_> = adj
        .get("impromptu_turn")
        .into_iter()
        .flatten()
        .filter(|d| d.as_str() != "impromptu_core")
        .collect();
    assert!(
        turn_extra.is_empty(),
        "impromptu_turn may only depend on impromptu_core among workspace crates: {turn_extra:?}"
    );

    // Kahn's topological sort over workspace `[dependencies]`.
    let mut indeg: BTreeMap<String, usize> = nodes.iter().map(|n| (n.clone(), 0)).collect();
    for deps in adj.values() {
        for d in deps {
            *indeg.get_mut(d).unwrap() += 1;
        }
    }
    let mut q: VecDeque<String> =
        indeg.iter().filter(|(_, &deg)| deg == 0).map(|(n, _)| n.clone()).collect();
    let mut visited = 0usize;
    while let Some(cur) = q.pop_front() {
        visited += 1;
        for d in &adj[&cur] {
            let entry = indeg.get_mut(d).unwrap();
            *entry -= 1;
            if *entry == 0 {
                q.push_back(d.clone());
            }
        }
    }
    let cycle_nodes: Vec<_> =
        indeg.into_iter().filter(|(_, deg)| *deg > 0).map(|(n, _)| n).collect();
    assert_eq!(
        visited,
        nodes.len(),
        "workspace Cargo [dependencies] cycle detected: {cycle_nodes:?}"
    );
}

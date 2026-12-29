//! Embedded plugin UI pack completeness, relative ESM import closure, byte-for-byte disk parity,
//! and `StaticUiHost` enable/disable modularity isolation tests.

#[allow(dead_code)]
mod common;

use common::{StaticUi, Value};
use impromptu_ui::EmbeddedPluginAssetPack;

fn strip_js_comments_preserving_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                out.push(b' ');
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                out.push(b' ');
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            q @ (b'\'' | b'"' | b'`') => {
                out.push(q);
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    out.push(c);
                    i += 1;
                    if c == b'\\' && i < bytes.len() {
                        out.push(bytes[i]);
                        i += 1;
                    } else if c == q {
                        break;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_relative_esm_imports(src: &str) -> Vec<String> {
    let clean = strip_js_comments_preserving_strings(src);
    let bytes = clean.as_bytes();
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'\'' || c == b'"' || c == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == c {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(clean[start..i].to_string());
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            tokens.push(clean[start..i].to_string());
            continue;
        }
        tokens.push((c as char).to_string());
        i += 1;
    }

    let unquote = |tok: &str| -> Option<String> {
        if tok.len() >= 2 && (tok.starts_with('\'') || tok.starts_with('"')) {
            Some(tok[1..tok.len() - 1].to_string())
        } else {
            None
        }
    };

    let mut specs = Vec::new();
    let mut idx = 0;
    while idx < tokens.len() {
        let prev = idx.checked_sub(1).map(|p| tokens[p].as_str()).unwrap_or("");
        if tokens[idx] == "import" && prev != "." {
            if let Some(s) = tokens.get(idx + 1).and_then(|t| unquote(t)) {
                specs.push(s);
                idx += 2;
                continue;
            }
            if tokens.get(idx + 1).map(String::as_str) == Some("(") {
                if let Some(s) = tokens.get(idx + 2).and_then(|t| unquote(t)) {
                    specs.push(s);
                    idx += 3;
                    continue;
                }
            }
            let mut j = idx + 1;
            while j < tokens.len() && tokens[j] != ";" {
                if tokens[j] == "from" {
                    if let Some(s) = tokens.get(j + 1).and_then(|t| unquote(t)) {
                        specs.push(s);
                        j += 2;
                        break;
                    }
                }
                j += 1;
            }
            idx = j;
            continue;
        }
        if tokens[idx] == "export" && prev != "." {
            let mut j = idx + 1;
            if tokens.get(j).map(String::as_str) == Some("type") {
                j += 1;
            }
            if matches!(tokens.get(j).map(String::as_str), Some("{" | "*")) {
                let mut depth = 0usize;
                while j < tokens.len() && tokens[j] != ";" {
                    match tokens[j].as_str() {
                        "{" => depth += 1,
                        "}" => depth = depth.saturating_sub(1),
                        "from" if depth == 0 => {
                            if let Some(s) = tokens.get(j + 1).and_then(|t| unquote(t)) {
                                specs.push(s);
                            }
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }
            }
        }
        idx += 1;
    }

    specs
        .into_iter()
        .filter(|s| s.starts_with("./") || s.starts_with("../"))
        .collect()
}

fn resolve_rel_asset_path(from_asset: &str, spec: &str) -> Result<String, String> {
    let clean = spec.split(['?', '#']).next().unwrap_or("");
    let mut parts: Vec<&str> = from_asset.split('/').collect();
    parts.pop();
    for seg in clean.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(format!("escaping import `{spec}` in `{from_asset}`"));
                }
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

fn find_embedded_asset_gaps(
    plugin: &str,
    assets: &[(&str, &[u8])],
    disk_dist_files: &[String],
) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut gaps = Vec::new();
    for (k, bytes) in assets {
        if !seen.insert(*k) {
            gaps.push(format!("{plugin}: duplicate EMBEDDED_UI_ASSETS key `{k}`"));
        }
        if bytes.is_empty() {
            gaps.push(format!("{plugin}: empty EMBEDDED_UI_ASSETS entry `{k}`"));
        }
    }
    for rel in disk_dist_files {
        if !seen.contains(rel.as_str()) {
            gaps.push(format!("{plugin}: missing ui/dist file `{rel}`"));
        }
    }
    for (k, bytes) in assets {
        if !k.ends_with(".js") {
            continue;
        }
        let src = std::str::from_utf8(bytes).expect("embedded JS must be UTF-8");
        for spec in extract_relative_esm_imports(src) {
            match resolve_rel_asset_path(k, &spec) {
                Ok(target) => {
                    if !seen.contains(target.as_str()) {
                        gaps.push(format!(
                            "{plugin}: `{k}` imports `{spec}` -> `{target}` missing from EMBEDDED_UI_ASSETS"
                        ));
                    }
                }
                Err(err) => gaps.push(format!("{plugin}: {err}")),
            }
        }
    }
    gaps
}

fn plugins_root_dir() -> std::path::PathBuf {
    let cargo_plugins = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("packages");
    if cargo_plugins.join("swarm/ui/dist").is_dir() {
        return cargo_plugins;
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
        let mut stack = vec![std::path::Path::new(&srcdir).join(ws)];
        while let Some(dir) = stack.pop() {
            if dir.join("packages/swarm/ui/dist").is_dir() {
                return dir.join("packages");
            }
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for entry in rd.flatten() {
                    if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                        stack.push(entry.path());
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/*/ui/dist directory");
}

#[tokio::test]
async fn all_embedded_plugin_ui_assets_cover_dist_and_relative_imports_and_serve_http_200() {
    let plugins_dir = plugins_root_dir();
    const FLYWHEEL_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack("flywheel");
    const MODELS_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack("models");
    const SPEECH2TEXT_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack("speech2text");
    const SWARM_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack("swarm");
    const TASKS_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack("tasks");
    const WORKBENCH_UI_ASSETS: &[(&str, &[u8])] =
        impromptu_ui_assets::require_plugin_pack("workbench");
    type AssetSlice = &'static [(&'static str, &'static [u8])];
    let packs: &[(&str, AssetSlice)] = &[
        ("flywheel", FLYWHEEL_UI_ASSETS),
        ("models", MODELS_UI_ASSETS),
        ("speech2text", SPEECH2TEXT_UI_ASSETS),
        ("swarm", SWARM_UI_ASSETS),
        ("tasks", TASKS_UI_ASSETS),
        ("workbench", WORKBENCH_UI_ASSETS),
    ];

    // Verify the centralized `swarm` pack remains sorted and embeds `ui/dist/channels.js`.
    let swarm_keys: Vec<&str> = SWARM_UI_ASSETS
        .iter()
        .map(|(k, _)| *k)
        .collect();
    assert!(
        swarm_keys.contains(&"ui/dist/channels.js"),
        "swarm EMBEDDED_UI_ASSETS must include ui/dist/channels.js"
    );
    let mut swarm_sorted = swarm_keys.clone();
    swarm_sorted.sort_unstable();
    assert_eq!(
        swarm_keys, swarm_sorted,
        "swarm EMBEDDED_UI_ASSETS keys must remain sorted"
    );

    let mut per_plugin_dist: std::collections::BTreeMap<&str, Vec<String>> =
        std::collections::BTreeMap::new();
    for (plugin, assets) in packs {
        let dist_dir = plugins_dir.join(plugin).join("ui/dist");
        let mut disk_dist: Vec<String> = std::fs::read_dir(&dist_dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dist_dir.display()))
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && matches!(p.extension().and_then(|s| s.to_str()), Some("js" | "css"))
            })
            .map(|p| {
                format!(
                    "ui/dist/{}",
                    p.file_name().and_then(|n| n.to_str()).expect("utf8 name")
                )
            })
            .collect();
        disk_dist.sort();
        assert!(
            !disk_dist.is_empty(),
            "{plugin}: expected non-empty ui/dist/*.{{js,css}}"
        );
        let gaps = find_embedded_asset_gaps(plugin, assets, &disk_dist);
        assert!(
            gaps.is_empty(),
            "{plugin} EMBEDDED_UI_ASSETS drift detected:\n{}",
            gaps.join("\n")
        );
        per_plugin_dist.insert(*plugin, disk_dist);
    }

    // Fail-closed self-check: omitting `ui/dist/channels.js` catches both dist and ESM-import gaps.
    let without_channels: Vec<(&str, &[u8])> = SWARM_UI_ASSETS
        .iter()
        .copied()
        .filter(|(k, _)| *k != "ui/dist/channels.js")
        .collect();
    let simulated_gaps =
        find_embedded_asset_gaps("swarm", &without_channels, &per_plugin_dist["swarm"]);
    assert!(
        simulated_gaps
            .iter()
            .any(|g| g.contains("missing ui/dist file `ui/dist/channels.js`"))
            && simulated_gaps
                .iter()
                .any(|g| g.contains("imports `./channels.js` -> `ui/dist/channels.js`")),
        "expected fail-closed detection for missing channels.js, got {simulated_gaps:?}"
    );

    // Serve strictly from `embedded_plugin_packs` on `StaticUiHost` with zero on-disk fallback.
    let ui = StaticUi::start_with(
        |_| {},
        packs
            .iter()
            .map(|(plugin, assets)| EmbeddedPluginAssetPack { plugin, assets })
            .collect(),
        Vec::new(),
    )
    .await;
    let mvp = ui.get_json("/api/mvp/plugins", 200).await;
    let enabled = mvp["enabled"].as_array().expect("enabled array");
    for (plugin, assets) in packs {
        let entry = enabled
            .iter()
            .find(|p| p["name"] == *plugin)
            .unwrap_or_else(|| panic!("embedded `{plugin}` missing from /api/mvp/plugins: {mvp}"));
        let entry_url = entry["entryUrl"].as_str().expect("entryUrl");
        let idx = entry_url.find("ui/").unwrap_or_else(|| panic!("entryUrl={entry_url}"));
        let prefix = &entry_url[..idx];
        for &(rel, expected) in *assets {
            if rel.starts_with("ui/dist/") && (rel.ends_with(".js") || rel.ends_with(".css")) {
                let r = ui.http("GET", &format!("{prefix}{rel}"), &[], None).await;
                assert_eq!(r.status, 200, "{plugin}: GET {prefix}{rel} returned {}", r.status);
                assert_eq!(r.bytes.as_slice(), expected, "{plugin}: {rel} bytes mismatch");
            }
        }
        assert_eq!(
            ui.http("GET", &format!("{prefix}plugin.toml"), &[], None).await.status,
            404,
            "{plugin}: plugin.toml must never be served"
        );
    }
    ui.end().await;
}

fn collect_manifest_declared_ui_paths(manifest_toml: &str) -> Vec<String> {
    let parsed: Value = impromptu_core::pkg::runtime::parse_toml_str(manifest_toml)
        .expect("parse embedded plugin.toml");
    let mut out = std::collections::BTreeSet::new();
    let mut push_path = |v: Option<&Value>| {
        if let Some(s) = v.and_then(Value::as_str) {
            let trimmed = s.trim();
            if trimmed.starts_with("ui/") {
                out.insert(trimmed.to_string());
            }
        }
    };
    if let Some(ui) = parsed.get("ui") {
        for key in ["boot", "entry", "layout", "script", "style", "spec"] {
            push_path(ui.get(key));
        }
        if let Some(styles) = ui.get("styles").and_then(Value::as_array) {
            for s in styles {
                push_path(Some(s));
            }
        }
        for section in ["pages", "blocks", "views"] {
            if let Some(items) = ui.get(section).and_then(Value::as_array) {
                for item in items {
                    for key in ["entry", "script", "style", "spec", "layout"] {
                        push_path(item.get(key));
                    }
                    if let Some(styles) = item.get("styles").and_then(Value::as_array) {
                        for s in styles {
                            push_path(Some(s));
                        }
                    }
                    if let Some(aux) = item.get("aux_views").and_then(Value::as_array) {
                        for av in aux {
                            for key in ["entry", "script", "style", "spec"] {
                                push_path(av.get(key));
                            }
                            if let Some(styles) = av.get("styles").and_then(Value::as_array) {
                                for s in styles {
                                    push_path(Some(s));
                                }
                            }
                        }
                    }
                    if let Some(reps) = item.get("representations").and_then(Value::as_array) {
                        for rep in reps {
                            for key in ["entry", "script", "style", "spec"] {
                                push_path(rep.get(key));
                            }
                            if let Some(styles) = rep.get("styles").and_then(Value::as_array) {
                                for s in styles {
                                    push_path(Some(s));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out.into_iter().collect()
}

#[tokio::test]
async fn centralized_ui_assets_plugin_packs_parity_disk_first_and_external_only_isolation() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let plugins_dir = plugins_root_dir();

    // 1. Shift-left parity for every pack in `impromptu_ui_assets::PLUGIN_UI_PACKS`: sorted/unique
    //    keys, byte-for-byte disk match (including `plugin.toml` + non-`dist/` CSS/specs), complete
    //    `ui/dist/*.{js,css}` + manifest-declared UI paths + relative ESM imports, and exact lookup.
    assert_eq!(impromptu_ui_assets::plugin_pack_count(), 10);
    let expected_packs = [
        "agents",
        "computer",
        "diff",
        "flywheel",
        "models",
        "speech2text",
        "swarm",
        "tasks",
        "views",
        "workbench",
    ];
    let actual_packs: Vec<&str> = impromptu_ui_assets::PLUGIN_UI_PACKS
        .iter()
        .map(|p| p.plugin)
        .collect();
    assert_eq!(actual_packs, expected_packs);
    for expected in expected_packs {
        assert!(
            impromptu_ui_assets::lookup_plugin_pack(expected).is_some(),
            "missing `{expected}` in impromptu_ui_assets::PLUGIN_UI_PACKS"
        );
    }
    for rejected in [
        "",
        "AGENTS",
        "Computer",
        "DIFF",
        "Flywheel",
        "Models",
        "Swarm",
        "SWARM",
        "Tasks",
        "VIEWS",
        "WORKBENCH",
        "../agents",
        "../computer",
        "../diff",
        "../flywheel",
        "../models",
        "../swarm",
        "../tasks",
        "../views",
        "../workbench",
        "agents/ui",
        "flywheel/ui",
        "flywheel\0",
        "swarm ",
        "swarm/ui",
        "swarm\0",
        "tasks ",
        "views\0",
        "__proto__",
        "nonexistent",
    ] {
        assert_eq!(impromptu_ui_assets::lookup_plugin_pack(rejected), None);
        assert_eq!(impromptu_ui::EmbeddedPluginAssetPack::lookup_registered_assets(rejected), None);
    }
    for pack in impromptu_ui_assets::PLUGIN_UI_PACKS {
        let plugin = pack.plugin;
        let assets = pack.assets;
        assert_eq!(
            impromptu_ui::EmbeddedPluginAssetPack::lookup_registered_assets(plugin),
            Some(assets),
            "{plugin}: registered lookup must match PLUGIN_UI_PACKS"
        );
        let keys: Vec<&str> = assets.iter().map(|(k, _)| *k).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(keys, sorted, "{plugin}: keys must remain strictly sorted and unique");
        assert!(keys.contains(&"plugin.toml"), "{plugin}: missing plugin.toml");

        let pdir = plugins_dir.join(plugin);
        for &(rel, bytes) in assets {
            let disk_path = pdir.join(rel);
            let disk_bytes = std::fs::read(&disk_path)
                .unwrap_or_else(|e| panic!("{plugin}: read {}: {e}", disk_path.display()));
            assert_eq!(
                bytes,
                disk_bytes.as_slice(),
                "{plugin}: embedded `{rel}` drifted from disk"
            );
        }

        let raw_toml = std::str::from_utf8(
            assets.iter().find_map(|&(k, b)| (k == "plugin.toml").then_some(b)).unwrap(),
        )
        .expect("utf-8 plugin.toml");
        let declared_ui = collect_manifest_declared_ui_paths(raw_toml);
        assert!(!declared_ui.is_empty(), "{plugin}: expected >= 1 manifest-declared ui/* path");
        for decl in &declared_ui {
            assert!(
                keys.contains(&decl.as_str()),
                "{plugin}: manifest-declared UI asset `{decl}` missing from pack"
            );
        }

        let dist_dir = pdir.join("ui/dist");
        let mut disk_dist: Vec<String> = std::fs::read_dir(&dist_dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dist_dir.display()))
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && matches!(p.extension().and_then(|s| s.to_str()), Some("js" | "css"))
            })
            .map(|p| {
                format!(
                    "ui/dist/{}",
                    p.file_name().and_then(|n| n.to_str()).expect("utf8 name")
                )
            })
            .collect();
        disk_dist.sort();
        let gaps = find_embedded_asset_gaps(plugin, assets, &disk_dist);
        assert!(gaps.is_empty(), "{plugin} centralized UI pack gaps:\n{}", gaps.join("\n"));

        // Also enforce completeness across non-`dist/` `ui/*.css`, `ui/*.view.json`,
        // `ui/views/*.view.json`, and `ui/layouts/*.json` files so adding a stylesheet,
        // declarative view, or layout on disk fails closed if omitted from the pack.
        for (subdir, suffixes) in [
            ("ui", &[".css", ".view.json"][..]),
            ("ui/layouts", &[".json"][..]),
            ("ui/views", &[".view.json"][..]),
        ] {
            let dir = pdir.join(subdir);
            if !dir.is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(&dir)
                .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
                .filter_map(Result::ok)
            {
                let path = entry.path();
                let fname = path.file_name().and_then(|n| n.to_str()).expect("utf8 name");
                if path.is_file() && suffixes.iter().any(|sfx| fname.ends_with(sfx)) {
                    let rel = format!("{subdir}/{fname}");
                    let dist_css = format!("ui/dist/{fname}");
                    if subdir == "ui"
                        && fname.ends_with(".css")
                        && !keys.contains(&rel.as_str())
                        && keys.contains(&dist_css.as_str())
                    {
                        // `swarm` stages compiled stylesheets into `ui/dist/*.css`; require exact
                        // byte parity with source `ui/*.css` whenever present on disk.
                        let src_bytes = std::fs::read(&path)
                            .unwrap_or_else(|e| panic!("{plugin}: read {}: {e}", path.display()));
                        let emb_bytes = assets
                            .iter()
                            .find_map(|&(k, b)| (k == dist_css).then_some(b))
                            .unwrap();
                        assert_eq!(
                            emb_bytes,
                            src_bytes.as_slice(),
                            "{plugin}: source `{rel}` drifted from embedded `{dist_css}`"
                        );
                    } else {
                        assert!(
                            keys.contains(&rel.as_str()),
                            "{plugin}: non-dist UI asset `{rel}` missing from centralized pack"
                        );
                    }
                }
            }
        }
    }

    // 2. Zero-disk StaticUiHost serving & disable isolation across all centralized packs.
    let all_packs: Vec<EmbeddedPluginAssetPack> = impromptu_ui_assets::PLUGIN_UI_PACKS
        .iter()
        .map(|p| EmbeddedPluginAssetPack { plugin: p.plugin, assets: p.assets })
        .collect();
    let ui_on = StaticUi::start_with(|_| {}, all_packs.clone(), Vec::new()).await;
    let mvp_on = ui_on.get_json("/api/mvp/plugins", 200).await;
    let enabled_on = mvp_on["enabled"].as_array().expect("enabled");
    let disabled_on = mvp_on["disabled"].as_array().expect("disabled");
    assert!(
        disabled_on.iter().any(|v| v == "computer"),
        "default_enabled = false computer pack must stay disabled: {mvp_on}"
    );
    let mut entry_urls = std::collections::BTreeMap::new();
    for name in ["agents", "diff", "flywheel", "models", "speech2text", "tasks", "views", "workbench"] {
        let entry = enabled_on
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("{name} missing from StaticUiHost /api/mvp/plugins: {mvp_on}"));
        let url = entry["entryUrl"].as_str().expect("entryUrl").to_string();
        let r = ui_on.http("GET", &url, &[], None).await;
        assert_eq!(r.status, 200, "{name}: GET {url}");
        entry_urls.insert(name, url);
    }
    ui_on.end().await;

    let to_disable = ["diff", "models", "workbench"];
    let ui_off = StaticUi::start_with(
        |_| {},
        all_packs,
        to_disable.iter().map(|s| (*s).to_string()).collect(),
    )
    .await;
    let mvp_off = ui_off.get_json("/api/mvp/plugins", 200).await;
    let enabled_off = mvp_off["enabled"].as_array().expect("enabled");
    let disabled_off = mvp_off["disabled"].as_array().expect("disabled");
    for name in to_disable {
        assert!(!enabled_off.iter().any(|p| p["name"] == name), "{name} must be omitted");
        assert!(disabled_off.iter().any(|v| v == name), "{name} must be listed disabled");
        let r = ui_off.http("GET", &entry_urls[name], &[], None).await;
        assert_eq!(r.status, 403, "disabled {name} asset must return 403");
    }
    assert_eq!(ui_off.http("GET", &entry_urls["speech2text"], &[], None).await.status, 200);
    assert_eq!(ui_off.http("GET", "/healthz", &[], None).await.status, 200);
    ui_off.end().await;
}

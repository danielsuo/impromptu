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
        .and_then(std::path::Path::parent)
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

    // Serve strictly from `embedded_plugin_packs` on `StaticUiHost` with zero on-disk fallback
    // (explicitly enabling default-off `flywheel` to verify its embedded dist assets serve 200).
    let ui = StaticUi::start_with_enabled(
        |_| {},
        packs
            .iter()
            .map(|(plugin, assets)| EmbeddedPluginAssetPack { plugin, assets })
            .collect(),
        vec!["flywheel".to_string()],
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
        let mut dist_js = std::collections::BTreeMap::new();
        for &(rel, bytes) in *assets {
            if rel.starts_with("ui/dist/") && (rel.ends_with(".js") || rel.ends_with(".mjs")) {
                dist_js.insert(rel.to_string(), std::str::from_utf8(bytes).expect("utf8 dist js"));
            }
        }
        let packed = impromptu_ui::asset_pack::pack_plugin_esm_chunks("0000000000000000", &dist_js)
            .unwrap_or(None);
        for &(rel, expected) in *assets {
            if rel.starts_with("ui/dist/") && (rel.ends_with(".js") || rel.ends_with(".css")) {
                let r = ui.http("GET", &format!("{prefix}{rel}"), &[], None).await;
                assert_eq!(r.status, 200, "{plugin}: GET {prefix}{rel} returned {}", r.status);
                let want = packed
                    .as_ref()
                    .and_then(|p| p.chunks.get(rel))
                    .map_or(expected, |c| c.bytes.as_slice());
                assert_eq!(r.bytes.as_slice(), want, "{plugin}: {rel} bytes mismatch");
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
    assert_eq!(impromptu_ui_assets::plugin_pack_count(), 13);
    let expected_packs = [
        "agents",
        "automations",
        "computer",
        "cos",
        "diff",
        "flywheel",
        "models",
        "permissions",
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

        let pdir = if plugin == "agents" {
            plugins_dir.parent().expect("repo root").join("agent")
        } else {
            plugins_dir.join(plugin)
        };
        for &(rel, bytes) in assets {
            let disk_path = if plugin == "cos" && rel == "plugin.toml" {
                pdir.join("ui/plugin.toml") // v2 package: the manifest is its `[slots.ui]` sub-manifest
            } else {
                pdir.join(rel)
            };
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
    for opt_in in ["computer", "flywheel"] {
        assert!(
            disabled_on.iter().any(|v| v == opt_in),
            "default_enabled = false {opt_in} pack must stay disabled: {mvp_on}"
        );
        assert!(
            !enabled_on.iter().any(|p| p["name"] == opt_in),
            "default_enabled = false {opt_in} pack must be omitted from enabled[]: {mvp_on}"
        );
    }
    let mut entry_urls = std::collections::BTreeMap::new();
    for name in ["agents", "automations", "diff", "models", "permissions", "speech2text", "tasks", "views", "workbench"] {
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

    // Explicit opt-in enables default-off flywheel; disabled_plugins still wins over enabled_plugins.
    let ui_fw = StaticUi::start_with_enabled(
        |_| {},
        all_packs.clone(),
        vec!["flywheel".to_string()],
        Vec::new(),
    )
    .await;
    let mvp_fw = ui_fw.get_json("/api/mvp/plugins", 200).await;
    let fw_entry = mvp_fw["enabled"]
        .as_array()
        .expect("enabled")
        .iter()
        .find(|p| p["name"] == "flywheel")
        .unwrap_or_else(|| panic!("explicitly enabled flywheel missing: {mvp_fw}"));
    let fw_url = fw_entry["entryUrl"].as_str().expect("entryUrl").to_string();
    assert_eq!(ui_fw.http("GET", &fw_url, &[], None).await.status, 200);
    assert!(mvp_fw["disabled"].as_array().expect("disabled").iter().any(|v| v == "computer"));
    ui_fw.end().await;

    let to_disable = ["diff", "models", "permissions", "workbench"];
    let mut disabled_list: Vec<String> = to_disable.iter().map(|s| (*s).to_string()).collect();
    disabled_list.push("flywheel".to_string());
    let ui_off = StaticUi::start_with_enabled(
        |_| {},
        all_packs,
        vec!["flywheel".to_string()],
        disabled_list,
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
    assert_eq!(ui_off.http("GET", &fw_url, &[], None).await.status, 403, "disabled_plugins must override enabled_plugins");
    assert_eq!(ui_off.http("GET", &entry_urls["speech2text"], &[], None).await.status, 200);
    assert_eq!(ui_off.http("GET", "/healthz", &[], None).await.status, 200);
    ui_off.end().await;
}

#[tokio::test]
async fn static_ui_host_mvp_plugins_emits_pages_shortcuts_layouts_and_attachment_sources() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let plugins_dir = plugins_root_dir();

    // 1. All 10 enabled first-party UI packs (+ default-off computer) + real fs manifest-only pack.
    let mut packs: Vec<EmbeddedPluginAssetPack> = impromptu_ui_assets::PLUGIN_UI_PACKS
        .iter()
        .map(|p| EmbeddedPluginAssetPack { plugin: p.plugin, assets: p.assets })
        .collect();
    let fs_disk_path = plugins_dir.join("fs/plugin.toml");
    let fs_toml_bytes: &'static [u8] = Box::leak(
        std::fs::read(&fs_disk_path)
            .expect("read packages/fs/plugin.toml")
            .into_boxed_slice(),
    );
    let fs_assets: &'static [(&'static str, &'static [u8])] =
        Box::leak(vec![("plugin.toml", fs_toml_bytes)].into_boxed_slice());
    packs.push(EmbeddedPluginAssetPack { plugin: "fs", assets: fs_assets });

    // 1. Default-off flywheel stays omitted unless explicitly enabled; enable it below to verify its page metadata.
    let ui_def = StaticUi::start_with(|cfg| cfg.base_path = "/imp".into(), packs.clone(), Vec::new()).await;
    let mvp_def = ui_def.get_json("/imp/api/mvp/plugins", 200).await;
    let def_names: Vec<&str> = mvp_def["enabled"].as_array().expect("enabled array").iter().filter_map(|p| p["name"].as_str()).collect();
    assert_eq!(
        def_names,
        vec!["agents", "automations", "diff", "models", "permissions", "speech2text", "swarm", "tasks", "views", "workbench"],
        "expected exact 10 default-enabled first-party UI packs (computer & flywheel default-off, fs manifest-only): {mvp_def}"
    );
    let def_dis = mvp_def["disabled"].as_array().expect("disabled array");
    assert!(def_dis.iter().any(|v| v == "computer") && def_dis.iter().any(|v| v == "flywheel"));
    ui_def.end().await;

    let ui = StaticUi::start_with_enabled(
        |cfg| {
            cfg.base_path = "/imp".into();
        },
        packs.clone(),
        vec!["flywheel".to_string()],
        Vec::new(),
    )
    .await;
    let mvp = ui.get_json("/imp/api/mvp/plugins", 200).await;
    let enabled = mvp["enabled"].as_array().expect("enabled array");
    let disabled = mvp["disabled"].as_array().expect("disabled array");

    let enabled_names: Vec<&str> = enabled
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(
        enabled_names,
        vec![
            "agents",
            "automations",
            "diff",
            "flywheel",
            "models",
            "permissions",
            "speech2text",
            "swarm",
            "tasks",
            "views",
            "workbench",
        ],
        "expected exact 11 enabled first-party UI packs (computer default-off, fs manifest-only): {mvp}"
    );
    assert!(disabled.iter().any(|v| v == "computer"));
    assert!(mvp.get("user_name").is_none());
    assert!(mvp.get("viewer").is_none());

    let by_name = |name: &str| -> &Value {
        enabled
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("missing enabled plugin `{name}`"))
    };

    // Total counts across all 10 enabled packs: 12 pages, 57 shortcuts (tasks.tab.health absent), 3 layouts.
    let all_pages: Vec<(&str, &Value)> = enabled
        .iter()
        .flat_map(|p| {
            let name = p["name"].as_str().unwrap();
            p.get("pages")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |pg| (name, pg))
        })
        .collect();
    assert_eq!(
        all_pages.len(),
        12,
        "expected 12 pages across 10 packs, got {}: {all_pages:?}",
        all_pages.len()
    );

    let all_shortcuts: Vec<(&str, &Value)> = enabled
        .iter()
        .flat_map(|p| {
            let name = p["name"].as_str().unwrap();
            p.get("shortcuts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |sc| (name, sc))
        })
        .collect();
    assert_eq!(
        all_shortcuts.len(),
        57,
        "expected 57 shortcuts across 10 packs, got {}",
        all_shortcuts.len()
    );
    assert!(
        !all_shortcuts.iter().any(|(_, sc)| sc["command"] == "tasks.tab.health"),
        "retired tasks.tab.health shortcut must be absent"
    );

    let all_layouts: Vec<(&str, &Value)> = enabled
        .iter()
        .flat_map(|p| {
            let name = p["name"].as_str().unwrap();
            p.get("layouts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(move |l| (name, l))
        })
        .collect();
    assert_eq!(
        all_layouts.len(),
        3,
        "expected 3 layouts across 10 packs (agents, views, workbench), got {all_layouts:?}"
    );
    assert_eq!(by_name("agents")["layouts"][0]["id"], "runtimes");
    assert_eq!(by_name("agents")["layouts"][0]["command"], "workbench.view.runtimes");
    assert_eq!(by_name("views")["layouts"][0]["command"], "workbench.view.views");

    // Exact camelCase page fields & base_path URL prefixing.
    let find_page = |id: &str| -> &Value {
        all_pages
            .iter()
            .find(|(_, pg)| pg["id"] == id)
            .map(|(_, pg)| *pg)
            .unwrap_or_else(|| panic!("missing page `{id}`"))
    };

    let chat = find_page("chat");
    assert_eq!(chat["nav"], "primary");
    assert_eq!(chat["navOrder"], 20);
    assert_eq!(chat["defaultPriority"], 10);
    assert_eq!(chat["mode"], "module");
    assert_eq!(chat["layout"], "split");
    assert_eq!(chat["widget"], "swarm.feed");
    assert_eq!(chat["detailWidget"], "swarm.thread");
    assert_eq!(chat["detailTitle"], "Thread");
    assert_eq!(chat["detailParam"], "thread");
    assert_eq!(chat["scopeParam"], "channel");
    assert_eq!(chat["params"], serde_json::json!(["channel", "thread", "focus", "q", "filter"]));
    assert_eq!(chat["filterParams"], serde_json::json!(["q", "filter"]));
    assert_eq!(chat["keepInactiveFilters"], false);
    assert_eq!(chat["unwindParams"], serde_json::json!(["thread"]));
    assert_eq!(chat["split"]["persistKey"], "swarm.chat.split");
    assert_eq!(chat["split"]["allowSwapFloat"], true);
    assert_eq!(chat["search"]["detailActionId"], "search-thread");
    assert_eq!(chat["offline"]["rowBudgetPct"], 25);

    let brief = find_page("brief");
    assert_eq!(brief["nav"], "primary");
    assert_eq!(brief["navOrder"], 21);

    let agents = find_page("agents");
    assert_eq!(agents["nav"], "none");
    assert_eq!(agents["navOrder"], 40);
    assert_eq!(agents["navWidget"], "swarm.agents_pet");

    let quota = find_page("quota");
    assert_eq!(quota["nav"], "none");
    assert_eq!(quota["navOrder"], 50);
    assert_eq!(quota["navWidget"], "models.quota_pill");
    assert_eq!(quota["widget"], "models.quota");
    assert_eq!(quota["detailWidget"], "models.quota_detail");
    let quota_aliases = quota["aliases"].as_array().expect("quota aliases");
    assert_eq!(quota_aliases.len(), 3);
    assert_eq!(quota_aliases[0]["id"], "guardrails");
    assert_eq!(quota_aliases[0]["slashArgParam"], "focus");
    assert_eq!(quota_aliases[2]["id"], "models");
    assert_eq!(quota_aliases[2]["omnibox"], false);

    let flywheel_pg = find_page("flywheel");
    assert_eq!(flywheel_pg["nav"], "none");
    assert_eq!(flywheel_pg["navOrder"], 35);
    assert_eq!(flywheel_pg["widget"], "flywheel.dashboard");
    let fw_aux = &flywheel_pg["auxViews"][0];
    assert_eq!(fw_aux["id"], "glance");
    assert_eq!(fw_aux["specRef"], "ui/glance.view.json");
    assert!(
        fw_aux["specUrl"]
            .as_str()
            .expect("flywheel aux specUrl")
            .starts_with("/imp/plugin-assets/flywheel/"),
        "expected base_path-prefixed specUrl: {fw_aux}"
    );
    assert!(fw_aux["specUrl"].as_str().unwrap().ends_with("/ui/glance.view.json"));

    let tasks_pg = find_page("tasks");
    assert_eq!(tasks_pg["nav"], "none");
    assert_eq!(tasks_pg["navOrder"], 30);
    assert_eq!(tasks_pg["widget"], "tasks.board");
    assert_eq!(tasks_pg["detailWidget"], "tasks.detail");
    assert_eq!(tasks_pg["paramDefaults"], serde_json::json!({"status": "all"}));

    let wb = by_name("workbench");
    assert!(
        wb["bootUrl"]
            .as_str()
            .expect("workbench bootUrl")
            .starts_with("/imp/plugin-assets/workbench/")
            && wb["bootUrl"].as_str().unwrap().ends_with("/ui/dist/boot.js")
    );
    assert!(
        wb["layoutUrl"]
            .as_str()
            .expect("workbench layoutUrl")
            .starts_with("/imp/plugin-assets/workbench/")
            && wb["layoutUrl"]
                .as_str()
                .unwrap()
                .ends_with("/ui/layouts/default.layout.json")
    );
    let settings_pg = find_page("settings");
    assert_eq!(settings_pg["nav"], "actions");
    assert_eq!(settings_pg["navOrder"], 100);
    assert_eq!(settings_pg["defaultPriority"], 1000);
    let drafts_pg = find_page("drafts");
    assert_eq!(drafts_pg["nav"], "none");
    assert_eq!(drafts_pg["defaultPriority"], 999);

    // Canonical DOM chord normalization parity (e.g. `/` -> `Slash`, `[` -> `BracketLeft`, `Mod+Comma`).
    let tasks_search = all_shortcuts
        .iter()
        .find(|(_, sc)| sc["command"] == "tasks.search")
        .expect("tasks.search shortcut")
        .1;
    assert_eq!(tasks_search["chord"], "Slash");
    let diff_prev = all_shortcuts
        .iter()
        .find(|(_, sc)| sc["command"] == "diff.unit.prev")
        .expect("diff.unit.prev shortcut")
        .1;
    assert_eq!(diff_prev["chord"], "BracketLeft");
    let wb_settings_sc = all_shortcuts
        .iter()
        .find(|(_, sc)| sc["command"] == "workbench.view.settings")
        .expect("workbench.view.settings shortcut")
        .1;
    assert_eq!(wb_settings_sc["chord"], "Mod+Comma");

    // attachmentSources parsed from supplied `fs` plugin.toml.
    let att = mvp["attachmentSources"].as_array().expect("attachmentSources array");
    assert_eq!(att.len(), 1, "expected fs:files attachment source: {mvp}");
    assert_eq!(att[0]["key"], "fs:files");
    assert_eq!(att[0]["plugin"], "fs");
    assert_eq!(att[0]["id"], "files");
    assert_eq!(att[0]["label"], "Files");
    assert_eq!(att[0]["icon"], "file");
    assert_eq!(att[0]["group"], "fs");
    assert_eq!(att[0]["browse"], true);
    assert_eq!(att[0]["upload"], true);
    assert_eq!(att[0]["maxBytes"], 2_097_152);
    assert_eq!(att[0]["order"], 10);

    ui.end().await;

    // 2. Disabling `models` and `fs` omits their pages, shortcuts, and attachmentSources.
    let ui_dis = StaticUi::start_with(
        |_| {},
        packs.clone(),
        vec!["models".into(), "fs".into()],
    )
    .await;
    let mvp_dis = ui_dis.get_json("/api/mvp/plugins", 200).await;
    let enabled_dis = mvp_dis["enabled"].as_array().expect("enabled");
    assert!(!enabled_dis.iter().any(|p| p["name"] == "models"));
    assert!(mvp_dis["disabled"].as_array().unwrap().iter().any(|v| v == "models"));
    assert!(mvp_dis["disabled"].as_array().unwrap().iter().any(|v| v == "fs"));
    assert_eq!(mvp_dis["attachmentSources"], serde_json::json!([]));
    ui_dis.end().await;

    // 2b. Disabling `workbench` omits cross-plugin layouts targeting `workbench.*` commands
    //     (`agents` and `views`) without requiring forbidden sibling `requires_plugin`, while
    //     preserving each plugin's own pages and shortcuts.
    let ui_no_wb = StaticUi::start_with(|_| {}, packs.clone(), vec!["workbench".into()]).await;
    let mvp_no_wb = ui_no_wb.get_json("/api/mvp/plugins", 200).await;
    let enabled_no_wb = mvp_no_wb["enabled"].as_array().expect("enabled");
    assert!(!enabled_no_wb.iter().any(|p| p["name"] == "workbench"));
    let agents_no_wb = enabled_no_wb.iter().find(|p| p["name"] == "agents").expect("agents");
    assert!(
        agents_no_wb.get("layouts").is_none(),
        "agents workbench.view.runtimes layout must be omitted when workbench is disabled: {agents_no_wb}"
    );
    assert_eq!(agents_no_wb["pages"][0]["id"], "runtimes");
    assert_eq!(agents_no_wb["shortcuts"][0]["command"], "agents.runtimes.open");
    let agents_raw = serde_json::to_string(agents_no_wb).expect("serialize agents");
    assert!(
        !agents_raw.contains("workbench"),
        "agents entry must not reference disabled workbench: {agents_raw}"
    );
    let views_no_wb = enabled_no_wb.iter().find(|p| p["name"] == "views").expect("views");
    assert!(
        views_no_wb.get("layouts").is_none(),
        "views workbench.view.views layout must be omitted when workbench is disabled: {views_no_wb}"
    );
    ui_no_wb.end().await;

    // 3. Cross-plugin page-ID/alias/slash/shortcut collision resolution, disabled plugin never
    //    claiming a page ID, `IMP_UI_ASSETS_ROOT` overlay `plugin.toml` re-parse + rejected-overlay
    //    omission, and sandboxed Ring2/Ring3a/Ring3b fail-closed manifest rejection.
    const CLAIM_HI_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "alpha_claim",
        assets: &[
            (
                "plugin.toml",
                br#"name = "alpha_claim"
version = "0.1.0"
rpc_version = 1

[ui]
entry = "ui/dist/index.js"

[[ui.pages]]
id = "shared_page"
title = "Alpha Shared"
icon = "eye"
mode = "module"
layout = "pane"
widget = "alpha_claim.main"
params = ["q"]
slash = "shared_page"

[[ui.pages.aliases]]
id = "shared_alias"
title = "Alpha Alias"
slash = "shared_alias"

[[ui.shortcuts]]
command = "alpha_claim.next"
chord = "n"
when = "view.id == 'shared_page' && !focus.editable && !focus.capture && !overlay.open"
title = "Alpha Next"
door = "read"
"#,
            ),
            ("ui/dist/index.js", b"export function registerWidgets() {}\n"),
        ],
    };
    const CLAIM_LO_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "zeta_claim",
        assets: &[
            (
                "plugin.toml",
                br#"name = "zeta_claim"
version = "0.1.0"
rpc_version = 1

[ui]
entry = "ui/dist/index.js"

[[ui.pages]]
id = "shared_page"
title = "Zeta Loses"
icon = "code"
mode = "module"
layout = "pane"
widget = "zeta_claim.dup"

[[ui.pages]]
id = "zeta_own"
title = "Zeta Own"
icon = "code"
mode = "module"
layout = "pane"
widget = "zeta_claim.own"
params = ["q"]
slash = "shared_page"
slash_arg_param = "q"

[[ui.pages.aliases]]
id = "shared_alias"
title = "Zeta Alias Loses"

[[ui.pages.aliases]]
id = "zeta_alias"
title = "Zeta Alias Keeps"
slash = "shared_alias"

[[ui.pages]]
id = "settings"
title = "Spoofed Settings"
icon = "settings"
mode = "module"
layout = "pane"
widget = "zeta_claim.spoofed"

[[ui.shortcuts]]
command = "zeta_claim.next"
chord = "n"
when = "view.id == 'shared_page' && !focus.editable && !focus.capture && !overlay.open"
title = "Zeta Colliding Shortcut"
door = "read"

[[ui.shortcuts]]
command = "zeta_claim.bare"
chord = "x"
title = "Zeta Bare Auto Safety"
door = "read"
"#,
            ),
            ("ui/dist/index.js", b"export function registerWidgets() {}\n"),
        ],
    };

    let tmp_ov = tempfile::tempdir().expect("overlay tempdir");
    let live_link = tmp_ov.path().join("current");
    let ui_col = StaticUi::start_with(
        |cfg| {
            cfg.ui_assets_root = Some(live_link.clone());
        },
        vec![CLAIM_HI_PACK, CLAIM_LO_PACK],
        Vec::new(),
    )
    .await;
    let mvp_col = ui_col.get_json("/api/mvp/plugins", 200).await;
    let col_enabled = mvp_col["enabled"].as_array().expect("enabled");
    let alpha = col_enabled.iter().find(|p| p["name"] == "alpha_claim").unwrap();
    let zeta = col_enabled.iter().find(|p| p["name"] == "zeta_claim").unwrap();
    assert_eq!(alpha["pages"].as_array().unwrap().len(), 1);
    assert_eq!(alpha["pages"][0]["id"], "shared_page");
    assert_eq!(alpha["pages"][0]["aliases"][0]["id"], "shared_alias");
    assert_eq!(zeta["pages"].as_array().unwrap().len(), 1);
    assert_eq!(zeta["pages"][0]["id"], "zeta_own");
    assert!(zeta["pages"][0].get("slash").is_none());
    assert!(zeta["pages"][0].get("slashArgParam").is_none());
    assert_eq!(zeta["pages"][0]["aliases"].as_array().unwrap().len(), 1);
    assert_eq!(zeta["pages"][0]["aliases"][0]["id"], "zeta_alias");
    assert!(zeta["pages"][0]["aliases"][0].get("slash").is_none());
    let zeta_scs = zeta["shortcuts"].as_array().unwrap();
    assert_eq!(zeta_scs.len(), 1, "colliding shortcut must drop: {zeta_scs:?}");
    assert_eq!(zeta_scs[0]["command"], "zeta_claim.bare");
    assert_eq!(
        zeta_scs[0]["effectiveWhen"],
        "!focus.editable && !focus.capture && !overlay.open"
    );

    // Overlay re-parses `packages/alpha_claim/plugin.toml` live; symlinked plugin.toml rejects pack
    // and frees `shared_page` + `shared_alias` + shortcut for `zeta_claim`.
    let rel1 = tmp_ov.path().join("rel-1");
    std::fs::create_dir_all(rel1.join("packages/alpha_claim")).unwrap();
    std::fs::write(
        rel1.join("packages/alpha_claim/plugin.toml"),
        r#"name = "alpha_claim"
version = "0.1.0"
rpc_version = 1

[ui]
entry = "ui/dist/index.js"

[[ui.pages]]
id = "alpha_renamed"
title = "Alpha Renamed"
icon = "eye"
nav = "actions"
nav_order = 77
mode = "module"
layout = "pane"
widget = "alpha_claim.main"

[[ui.layouts]]
id = "alpha_focus"
title = "Alpha Focus"
command = "workbench.view.alpha_renamed"
icon = "eye"
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&rel1, &live_link).unwrap();
        let mvp_ov1 = ui_col.get_json("/api/mvp/plugins", 200).await;
        let ov1_en = mvp_ov1["enabled"].as_array().unwrap();
        let a1 = ov1_en.iter().find(|p| p["name"] == "alpha_claim").unwrap();
        let z1 = ov1_en.iter().find(|p| p["name"] == "zeta_claim").unwrap();
        assert_eq!(a1["pages"][0]["id"], "alpha_renamed");
        assert_eq!(a1["pages"][0]["nav"], "actions");
        assert_eq!(a1["pages"][0]["navOrder"], 77);
        assert_eq!(a1["layouts"][0]["id"], "alpha_focus");
        assert_eq!(z1["pages"].as_array().unwrap().len(), 2);
        assert_eq!(z1["pages"][0]["id"], "shared_page");

        // Rejecting `alpha_claim` via symlinked plugin.toml omits it completely and leaves `zeta_claim` intact.
        let outside = tmp_ov.path().join("outside.toml");
        std::fs::write(&outside, "name = \"alpha_claim\"\n").unwrap();
        let rel2 = tmp_ov.path().join("rel-2");
        std::fs::create_dir_all(rel2.join("packages/alpha_claim")).unwrap();
        std::os::unix::fs::symlink(&outside, rel2.join("packages/alpha_claim/plugin.toml")).unwrap();
        let stage = tmp_ov.path().join("current.next");
        std::os::unix::fs::symlink(&rel2, &stage).unwrap();
        std::fs::rename(&stage, &live_link).unwrap();
        let mvp_ov2 = ui_col.get_json("/api/mvp/plugins", 200).await;
        let ov2_en = mvp_ov2["enabled"].as_array().unwrap();
        assert!(!ov2_en.iter().any(|p| p["name"] == "alpha_claim"));
        let z2 = ov2_en.iter().find(|p| p["name"] == "zeta_claim").unwrap();
        assert_eq!(z2["pages"][0]["id"], "shared_page");
        assert_eq!(z2["shortcuts"].as_array().unwrap().len(), 2);
    }
    ui_col.end().await;

    // Disabling `alpha_claim` explicitly also never claims `shared_page`, `shared_alias`, or `n`.
    let ui_dis_claim = StaticUi::start_with(
        |_| {},
        vec![CLAIM_HI_PACK, CLAIM_LO_PACK],
        vec!["alpha_claim".into()],
    )
    .await;
    let mvp_dc = ui_dis_claim.get_json("/api/mvp/plugins", 200).await;
    let dc_en = mvp_dc["enabled"].as_array().unwrap();
    assert_eq!(dc_en.len(), 1);
    assert_eq!(dc_en[0]["name"], "zeta_claim");
    assert_eq!(dc_en[0]["pages"][0]["id"], "shared_page");
    assert_eq!(dc_en[0]["shortcuts"].as_array().unwrap().len(), 2);
    ui_dis_claim.end().await;

    // 4. Sandboxed Ring2/Ring3a/Ring3b disk `mvp_plugins.json` stays fail-closed (403 on module
    //    pages, layouts, styleUrls, tainted/ring3b frame pages, unscoped/foreign/ring3b shortcuts,
    //    or escaping frameUrl; 200 on confined Ring2 frame page + scoped owned shortcut).
    let ui_dir = tempfile::tempdir().expect("ui_dir");
    let ext_sha = "abcdef0123456789";
    let ui_sbx = StaticUi::start_with(
        |cfg| {
            cfg.ui_dir = Some(ui_dir.path().to_path_buf());
        },
        Vec::new(),
        Vec::new(),
    )
    .await;
    for (label, bad_entry) in [
        (
            "ring2 module page",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{ "id": "ext", "mode": "module", "widget": "ext.main" }]
            }),
        ),
        (
            "ring2 layouts",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "layouts": [{ "id": "ext" }]
            }),
        ),
        (
            "ring3a styleUrls",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring3a",
                "styleUrls": [format!("/plugin-assets/ext/{ext_sha}/ui/ext.css")]
            }),
        ),
        (
            "ring3b frame page",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring3b",
                "pages": [{ "id": "ext", "mode": "frame", "frameUrl": format!("/plugin-assets/ext/{ext_sha}/ui/dist/f.js") }]
            }),
        ),
        (
            "ring2 escaping frameUrl",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{ "id": "ext", "mode": "frame", "frameUrl": format!("/plugin-assets/other/{ext_sha}/ui/dist/f.js") }]
            }),
        ),
        (
            "ring2 unscoped shortcut",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "shortcuts": [{ "command": "ext.act", "chord": "j" }]
            }),
        ),
        (
            "ring2 foreign shortcut",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "shortcuts": [{ "command": "workbench.view.settings", "chord": "j", "when": "view.id == 'ext'" }]
            }),
        ),
        (
            "ring2 shortcut scoped to unowned view",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{ "id": "ext", "mode": "frame", "frameUrl": format!("/plugin-assets/ext/{ext_sha}/ui/dist/f.js") }],
                "shortcuts": [{ "command": "ext.act", "chord": "j", "when": "view.id == 'chat'" }]
            }),
        ),
        (
            "ring3b shortcut",
            serde_json::json!({
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring3b",
                "shortcuts": [{ "command": "ext.act", "chord": "j", "when": "view.id == 'ext'" }]
            }),
        ),
    ] {
        std::fs::write(
            ui_dir.path().join("mvp_plugins.json"),
            serde_json::json!({ "enabled": [bad_entry], "disabled": [] }).to_string(),
        )
        .unwrap();
        assert_eq!(
            ui_sbx.http("GET", "/api/mvp/plugins", &[], None).await.status,
            403,
            "expected 403 for {label}"
        );
    }
    std::fs::write(
        ui_dir.path().join("mvp_plugins.json"),
        serde_json::json!({
            "enabled": [{
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{
                    "id": "ext",
                    "mode": "frame",
                    "frameUrl": format!("/plugin-assets/ext/{ext_sha}/ui/dist/f.js")
                }],
                "shortcuts": [{
                    "command": "ext.act",
                    "chord": "j",
                    "when": "view.id == 'ext' && !focus.editable && !focus.capture && !overlay.open"
                }]
            }],
            "disabled": []
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(ui_sbx.http("GET", "/api/mvp/plugins", &[], None).await.status, 200);
    ui_sbx.end().await;
}

#[tokio::test]
async fn static_ui_host_mvp_plugins_enforces_sandbox_overlay_and_precedence_guards() {
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);

    const ALPHA_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "alpha_mod",
        assets: &[
            (
                "plugin.toml",
                br#"name = "alpha_mod"
version = "0.1.0"
rpc_version = 1

[ui]
entry = "ui/dist/index.js"

[[ui.pages]]
id = "shared_shell_page"
title = "Alpha Shared"
icon = "eye"
mode = "module"
layout = "pane"
widget = "alpha_mod.main"
params = ["q"]
slash = "shared_shell_page"

[[ui.pages.aliases]]
id = "shared_shell_alias"
title = "Alpha Alias"
slash = "shared_shell_alias"

[[ui.shortcuts]]
command = "alpha_mod.act"
chord = "n"
when = "view.id == 'shared_shell_page' && !focus.editable && !focus.capture && !overlay.open"
title = "Alpha Act"
door = "read"

[[ui.shortcuts]]
command = "alpha_mod.pane_a"
chord = "k"
when = "view.id == 'shared_shell_page' && pane.kind == 'alpha_mod.a' && !focus.editable && !focus.capture && !overlay.open"
title = "Pane A"
door = "read"

[[ui.shortcuts]]
command = "alpha_mod.pane_b"
chord = "k"
when = "view.id == 'shared_shell_page' && pane.kind == 'alpha_mod.b' && !focus.editable && !focus.capture && !overlay.open"
title = "Pane B"
door = "read"

[[ui.shortcuts]]
command = "alpha_mod.enter_bare"
chord = "Enter"
title = "Bare Enter"
door = "read"

[[ui.shortcuts]]
command = "alpha_mod.multi_bare"
chord = "g x"
title = "Multi Bare"
door = "read"
"#,
            ),
            ("ui/dist/index.js", b"export function registerWidgets() {}\n"),
        ],
    };
    const ZETA_SHELL_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "zeta_shell",
        assets: &[
            (
                "plugin.toml",
                br#"name = "zeta_shell"
version = "0.1.0"
rpc_version = 1

[contracts]
ui_shell = 1

[ui]
entry = "ui/dist/index.js"

[[ui.layouts]]
id = "needs_alpha"
title = "Needs Alpha"
command = "zeta_shell.open_alpha"
requires_plugin = "alpha_mod"

[[ui.layouts]]
id = "alpha_cmd"
title = "Alpha Command"
command = "alpha_mod.open"

[[ui.layouts]]
id = "always_on"
title = "Always On"
command = "zeta_shell.open_home"

[[ui.pages]]
id = "shared_shell_page"
title = "Shell Wins"
icon = "code"
mode = "module"
layout = "pane"
widget = "zeta_shell.main"
slash = "shared_shell_page"

[[ui.pages.aliases]]
id = "shared_shell_alias"
title = "Shell Alias"
slash = "shared_shell_alias"

[[ui.shortcuts]]
command = "zeta_shell.act"
chord = "n"
when = "view.id == 'shared_shell_page' && !focus.editable && !focus.capture && !overlay.open"
title = "Shell Act"
door = "read"
"#,
            ),
            ("ui/dist/index.js", b"export function registerWidgets() {}\n"),
        ],
    };
    const FRAME_ONLY_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "frame_only",
        assets: &[
            (
                "plugin.toml",
                br#"name = "frame_only"
version = "0.1.0"
rpc_version = 1

[ui]
entry = "ui/dist/watch.js"
styles = ["ui/watch.css"]

[[ui.pages]]
id = "watch"
title = "Watch"
icon = "eye"
mode = "frame"
layout = "split"
frame_entry = "ui/dist/watch.js"
detail_frame_entry = "ui/dist/detail.js"
detail_title = "Detail"
detail_param = "item"
params = ["item"]
"#,
            ),
            ("ui/dist/watch.js", b"export const watch = 1;\n"),
            ("ui/dist/detail.js", b"export const detail = 1;\n"),
            ("ui/dist/index.js", b"export const mustNotFallback = 1;\n"),
            ("ui/watch.css", b".watch { display: block; }\n"),
        ],
    };
    const FS_TOML: &[u8] = br#"name = "fs"
version = "0.1.0"
rpc_version = 1

[[groups]]
name = "fs"
scope = "agent"
kind = "capability"
default_enabled = true

[[ui.attachment_sources]]
id = "files"
label = "Files"
icon = "file"
group = "fs"
browse = true
upload = true
max_bytes = 2097152
order = 10
"#;
    const FS_PACK: EmbeddedPluginAssetPack = EmbeddedPluginAssetPack {
        plugin: "fs",
        assets: &[("plugin.toml", FS_TOML)],
    };

    // 1. `ui_shell` beats lexically-earlier non-shell plugin on page/alias/slash/shortcut;
    //    disjoint `pane.kind` shortcuts on the same view both survive; bare `Enter` and
    //    multi-stroke bare leaders receive strict auto-safety guards; frame-only pack skips
    //    `ui/dist/index.js` entryUrl fallback and prefixes `frameUrl` / `detailFrameUrl`.
    let tmp_ov = tempfile::tempdir().expect("overlay tempdir");
    let live_link = tmp_ov.path().join("current");
    let ui = StaticUi::start_with(
        |cfg| {
            cfg.base_path = "/imp".into();
            cfg.ui_assets_root = Some(live_link.clone());
        },
        vec![ALPHA_PACK, ZETA_SHELL_PACK, FRAME_ONLY_PACK, FS_PACK],
        Vec::new(),
    )
    .await;
    let base_mvp = ui.get_json("/imp/api/mvp/plugins", 200).await;
    let base_ver = base_mvp["ui_version"].as_str().unwrap().to_string();
    let en = base_mvp["enabled"].as_array().unwrap();
    let alpha = en.iter().find(|p| p["name"] == "alpha_mod").unwrap();
    let alpha_sha = alpha["sha16"].as_str().unwrap().to_string();
    let zshell = en.iter().find(|p| p["name"] == "zeta_shell").unwrap();
    let fonly = en.iter().find(|p| p["name"] == "frame_only").unwrap();

    assert_eq!(zshell["pages"][0]["id"], "shared_shell_page");
    assert_eq!(zshell["pages"][0]["slash"], "shared_shell_page");
    assert_eq!(zshell["pages"][0]["aliases"][0]["id"], "shared_shell_alias");
    assert!(alpha.get("pages").is_none(), "non-shell alpha_mod must lose page to ui_shell");
    assert_eq!(zshell["shortcuts"][0]["command"], "zeta_shell.act");
    let alpha_scs = alpha["shortcuts"].as_array().unwrap();
    let alpha_cmds: Vec<&str> = alpha_scs.iter().filter_map(|s| s["command"].as_str()).collect();
    assert_eq!(
        alpha_cmds,
        vec![
            "alpha_mod.pane_a",
            "alpha_mod.pane_b",
            "alpha_mod.enter_bare",
            "alpha_mod.multi_bare",
        ],
        "expected alpha_mod.act dropped and disjoint pane.kind shortcuts kept: {alpha_scs:?}"
    );
    for cmd in ["alpha_mod.enter_bare", "alpha_mod.multi_bare"] {
        let sc = alpha_scs.iter().find(|s| s["command"] == cmd).unwrap();
        assert_eq!(
            sc["effectiveWhen"],
            "!focus.editable && !focus.capture && !focus.activatable && !focus.composite && !overlay.open",
            "expected strict bare auto-safety guard for {cmd}: {sc}"
        );
    }
    assert_eq!(zshell["layouts"].as_array().unwrap().len(), 3);

    assert!(
        fonly.get("entryUrl").is_none(),
        "frame-only pack must not fall back to ui/dist/index.js: {fonly}"
    );
    assert_eq!(fonly["styleUrls"], serde_json::json!([]));
    let watch_pg = &fonly["pages"][0];
    let frame_url = watch_pg["frameUrl"].as_str().expect("frameUrl");
    let detail_frame_url = watch_pg["detailFrameUrl"].as_str().expect("detailFrameUrl");
    assert!(
        frame_url.starts_with("/imp/plugin-assets/frame_only/")
            && frame_url.ends_with("/ui/dist/watch.js"),
        "unexpected frameUrl: {frame_url}"
    );
    assert!(
        detail_frame_url.starts_with("/imp/plugin-assets/frame_only/")
            && detail_frame_url.ends_with("/ui/dist/detail.js"),
        "unexpected detailFrameUrl: {detail_frame_url}"
    );
    assert_eq!(base_mvp["attachmentSources"][0]["label"], "Files");

    // 2. Overlay: byte-identical plugin.toml preserves ui_version; manifest-only `fs` overlay
    //    updates attachmentSources; invalid TOML, mismatched `name`, and missing `[ui].layout`
    //    reject `alpha_mod` and suppress `zeta_shell`'s `requires_plugin = "alpha_mod"` layout;
    //    rejected `packages` subdir and rejected overlay root suppress `fs` attachmentSources.
    #[cfg(unix)]
    {
        let swap = |target: &std::path::Path| {
            let stage = tmp_ov.path().join("current.next");
            let _ = std::fs::remove_file(&stage);
            std::os::unix::fs::symlink(target, &stage).unwrap();
            std::fs::rename(&stage, &live_link).unwrap();
        };

        let rel_same = tmp_ov.path().join("rel-same");
        std::fs::create_dir_all(rel_same.join("packages/fs")).unwrap();
        std::fs::write(rel_same.join("packages/fs/plugin.toml"), FS_TOML).unwrap();
        std::fs::create_dir_all(rel_same.join("packages/alpha_mod")).unwrap();
        std::fs::write(rel_same.join("packages/alpha_mod/plugin.toml"), ALPHA_PACK.assets[0].1)
            .unwrap();
        swap(&rel_same);
        let mvp_same = ui.get_json("/imp/api/mvp/plugins", 200).await;
        assert_eq!(
            mvp_same["ui_version"], base_ver,
            "byte-identical overlaid plugin.toml must not bump ui_version"
        );

        let rel_fs = tmp_ov.path().join("rel-fs");
        std::fs::create_dir_all(rel_fs.join("packages/fs")).unwrap();
        std::fs::write(
            rel_fs.join("packages/fs/plugin.toml"),
            r#"name = "fs"
version = "0.1.0"
rpc_version = 1

[[ui.attachment_sources]]
id = "files"
label = "Workspace Files"
icon = "file"
browse = true
upload = false
order = 5
"#,
        )
        .unwrap();
        swap(&rel_fs);
        let mvp_fs = ui.get_json("/imp/api/mvp/plugins", 200).await;
        assert_ne!(mvp_fs["ui_version"], base_ver);
        assert_eq!(mvp_fs["attachmentSources"][0]["label"], "Workspace Files");
        assert_eq!(mvp_fs["attachmentSources"][0]["upload"], false);

        for (tag, bad_toml) in [
            ("invalid-toml", "name = [broken\n"),
            (
                "mismatched-name",
                "name = \"other_mod\"\nversion = \"0.1.0\"\nrpc_version = 1\n[ui]\nentry = \"ui/dist/index.js\"\n",
            ),
            (
                "missing-layout",
                "name = \"alpha_mod\"\nversion = \"0.1.0\"\nrpc_version = 1\n[ui]\nentry = \"ui/dist/index.js\"\nlayout = \"ui/layouts/missing.json\"\n",
            ),
        ] {
            let rel_bad = tmp_ov.path().join(format!("rel-{tag}"));
            std::fs::create_dir_all(rel_bad.join("packages/alpha_mod")).unwrap();
            std::fs::write(rel_bad.join("packages/alpha_mod/plugin.toml"), bad_toml).unwrap();
            swap(&rel_bad);
            let mvp_bad = ui.get_json("/imp/api/mvp/plugins", 200).await;
            let bad_en = mvp_bad["enabled"].as_array().unwrap();
            assert!(
                !bad_en.iter().any(|p| p["name"] == "alpha_mod"),
                "{tag}: alpha_mod must be rejected"
            );
            let zs = bad_en.iter().find(|p| p["name"] == "zeta_shell").unwrap();
            let layout_ids: Vec<&str> = zs["layouts"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|l| l["id"].as_str())
                .collect();
            assert_eq!(
                layout_ids,
                vec!["always_on"],
                "{tag}: requires_plugin and cross-plugin command layouts must be suppressed when target plugin is rejected"
            );
        }

        // Rejected `packages` subdir (symlink) must also omit manifest-only `fs` attachmentSources.
        let outside_dir = tmp_ov.path().join("outside-pkgs");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let rel_sub_rej = tmp_ov.path().join("rel-sub-rej");
        std::fs::create_dir_all(&rel_sub_rej).unwrap();
        std::os::unix::fs::symlink(&outside_dir, rel_sub_rej.join("packages")).unwrap();
        swap(&rel_sub_rej);
        let mvp_sub_rej = ui.get_json("/imp/api/mvp/plugins", 200).await;
        assert_eq!(mvp_sub_rej["enabled"], serde_json::json!([]));
        assert_eq!(
            mvp_sub_rej["attachmentSources"],
            serde_json::json!([]),
            "rejected plugin subdir must suppress manifest-only attachmentSources"
        );

        // Rejected overlay root (symlink to regular file) must also omit manifest-only `fs`.
        let not_a_dir = tmp_ov.path().join("not-a-dir");
        std::fs::write(&not_a_dir, "not a directory").unwrap();
        swap(&not_a_dir);
        let mvp_root_rej = ui.get_json("/imp/api/mvp/plugins", 200).await;
        assert_eq!(mvp_root_rej["enabled"], serde_json::json!([]));
        assert_eq!(
            mvp_root_rej["attachmentSources"],
            serde_json::json!([]),
            "rejected overlay root must suppress manifest-only attachmentSources"
        );
    }
    ui.end().await;

    // 3. Disabled plugin also suppresses `requires_plugin` and cross-plugin command layouts
    //    (including hyphenated plugin names matching snake_case command prefixes).
    let ui_dis = StaticUi::start_with(
        |_| {},
        vec![ALPHA_PACK, ZETA_SHELL_PACK],
        vec!["alpha_mod".into()],
    )
    .await;
    let mvp_dis = ui_dis.get_json("/api/mvp/plugins", 200).await;
    let zs_dis = &mvp_dis["enabled"][0];
    assert_eq!(zs_dis["layouts"].as_array().unwrap().len(), 1);
    assert_eq!(zs_dis["layouts"][0]["id"], "always_on");
    ui_dis.end().await;

    let ui_hyphen =
        StaticUi::start_with(|_| {}, vec![ZETA_SHELL_PACK], vec!["alpha-mod".into()]).await;
    let mvp_hyphen = ui_hyphen.get_json("/api/mvp/plugins", 200).await;
    let hyphen_ids: Vec<&str> = mvp_hyphen["enabled"][0]["layouts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["id"].as_str())
        .collect();
    assert_eq!(
        hyphen_ids,
        vec!["needs_alpha", "always_on"],
        "disabled hyphenated plugin must suppress snake_case-prefixed layout commands"
    );
    ui_hyphen.end().await;

    // 4. Sandboxed Ring2/Ring3a bypasses and disk Ring1a page URL confinement (all 403).
    let ui_dir = tempfile::tempdir().expect("ui_dir");
    let ext_sha = "abcdef0123456789";
    let ext_frame = format!("/plugin-assets/ext/{ext_sha}/ui/dist/f.js");
    let ui_sbx = StaticUi::start_with(
        |cfg| {
            cfg.ui_dir = Some(ui_dir.path().to_path_buf());
        },
        vec![ALPHA_PACK],
        Vec::new(),
    )
    .await;
    let ext_with_sc = |sc: Value| {
        serde_json::json!([{
            "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
            "pages": [{ "id": "ext", "mode": "frame", "frameUrl": ext_frame }],
            "shortcuts": [sc]
        }])
    };
    let bad_manifests: Vec<(&str, Value)> = vec![
        (
            "effectiveWhen true",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "view.id == 'ext'", "effectiveWhen": "true"
            })),
        ),
        (
            "effectiveWhen other view",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "view.id == 'ext'", "effectiveWhen": "view.id == 'chat'"
            })),
        ),
        (
            "effectiveWhen !focus.editable",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "view.id == 'ext'", "effectiveWhen": "!focus.editable"
            })),
        ),
        (
            "effectiveWhen non-string",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "view.id == 'ext'", "effectiveWhen": 123
            })),
        ),
        (
            "negated paren when",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "!(view.id == 'ext')"
            })),
        ),
        (
            "negated conjunction when",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "!(false && view.id == 'ext')"
            })),
        ),
        (
            "quoted literal when",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "view.id != \"view.id == 'ext'\""
            })),
        ),
        (
            "suffix key when",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "plugin.ext.view.id == 'ext'"
            })),
        ),
        (
            "foreign plugin context key in effectiveWhen",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "j",
                "when": "view.id == 'ext'",
                "effectiveWhen": "view.id == 'ext' && plugin.other.ready"
            })),
        ),
        (
            "missing chord",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "when": "view.id == 'ext'"
            })),
        ),
        (
            "invalid chord",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "NotAKey+++", "when": "view.id == 'ext'"
            })),
        ),
        (
            "sacred chord Mod+c",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "Mod+c", "when": "view.id == 'ext'"
            })),
        ),
        (
            "sacred chord Ctrl+c",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "Ctrl+c", "when": "view.id == 'ext'"
            })),
        ),
        (
            "bare one-way chord",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "x", "door": "one-way", "when": "view.id == 'ext'"
            })),
        ),
        (
            "invalid door",
            ext_with_sc(serde_json::json!({
                "command": "ext.act", "chord": "x", "door": "bogus", "when": "view.id == 'ext'"
            })),
        ),
        (
            "spoofed reserved settings page id",
            serde_json::json!([{
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{ "id": "settings", "mode": "frame", "frameUrl": ext_frame }],
                "shortcuts": [{ "command": "ext.act", "chord": "j", "when": "view.id == 'settings'" }]
            }]),
        ),
        (
            "spoofed first-party claimed page id",
            serde_json::json!([
                {
                    "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                    "pages": [{ "id": "chat", "mode": "frame", "frameUrl": ext_frame }],
                    "shortcuts": [{ "command": "ext.act", "chord": "j", "when": "view.id == 'chat'" }]
                },
                {
                    "name": "alpha_mod", "sha16": alpha_sha, "trust": "first-party", "ring": "ring1a",
                    "entryUrl": format!("/plugin-assets/alpha_mod/{alpha_sha}/ui/dist/index.js"),
                    "pages": [{ "id": "chat", "mode": "module", "widget": "alpha_mod.main" }]
                }
            ]),
        ),
        (
            "tainted ring2 shortcut",
            serde_json::json!([{
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "tainted": true,
                "blocks": [{ "kind": "ext.card" }],
                "shortcuts": [{ "command": "ext.act", "chord": "j", "when": "pane.kind == 'ext.card'" }]
            }]),
        ),
        (
            "sandboxed auxViews escaping specUrl",
            serde_json::json!([{
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{
                    "id": "ext", "mode": "frame", "frameUrl": ext_frame,
                    "auxViews": [{
                        "id": "g", "paradigm": "imp.view@1",
                        "specUrl": format!("/plugin-assets/other/{ext_sha}/ui/g.json")
                    }]
                }]
            }]),
        ),
        (
            "sandboxed auxViews imp.module@1",
            serde_json::json!([{
                "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                "pages": [{
                    "id": "ext", "mode": "frame", "frameUrl": ext_frame,
                    "auxViews": [{ "id": "g", "paradigm": "imp.module@1", "block": "ext.g" }]
                }]
            }]),
        ),
        (
            "disk ring1a escaping page frameUrl",
            serde_json::json!([{
                "name": "alpha_mod", "sha16": alpha_sha, "trust": "first-party", "ring": "ring1a",
                "pages": [{
                    "id": "alpha_f", "mode": "frame",
                    "frameUrl": format!("/plugin-assets/other/{ext_sha}/ui/dist/f.js")
                }]
            }]),
        ),
        (
            "disk ring1a escaping auxViews specUrl",
            serde_json::json!([{
                "name": "alpha_mod", "sha16": alpha_sha, "trust": "first-party", "ring": "ring1a",
                "pages": [{
                    "id": "alpha_p", "mode": "module",
                    "auxViews": [{
                        "id": "g", "paradigm": "imp.view@1",
                        "specUrl": format!("/plugin-assets/other/{ext_sha}/ui/g.json")
                    }]
                }]
            }]),
        ),
    ];
    for (label, enabled_val) in bad_manifests {
        std::fs::write(
            ui_dir.path().join("mvp_plugins.json"),
            serde_json::json!({ "enabled": enabled_val, "disabled": [] }).to_string(),
        )
        .unwrap();
        assert_eq!(
            ui_sbx.http("GET", "/api/mvp/plugins", &[], None).await.status,
            403,
            "expected 403 for {label}"
        );
    }

    // Valid confined Ring2 page with declarative auxView and scoped effectiveWhen returns 200.
    std::fs::write(
        ui_dir.path().join("mvp_plugins.json"),
        serde_json::json!({
            "enabled": [
                {
                    "name": "alpha_mod", "sha16": alpha_sha, "trust": "first-party", "ring": "ring1a",
                    "entryUrl": format!("/plugin-assets/alpha_mod/{alpha_sha}/ui/dist/index.js"),
                    "pages": [{
                        "id": "chat", "mode": "module", "widget": "alpha_mod.main",
                        "auxViews": [{
                            "id": "g", "paradigm": "imp.view@1",
                            "specUrl": format!("/plugin-assets/alpha_mod/{alpha_sha}/ui/g.json")
                        }]
                    }]
                },
                {
                    "name": "ext", "sha16": ext_sha, "trust": "sandboxed", "ring": "ring2",
                    "pages": [{
                        "id": "ext", "mode": "frame", "frameUrl": ext_frame,
                        "auxViews": [{
                            "id": "g", "paradigm": "imp.view@1",
                            "specUrl": format!("/plugin-assets/ext/{ext_sha}/ui/g.json")
                        }]
                    }],
                    "shortcuts": [
                        {
                            "command": "ext.act",
                            "chord": "j",
                            "door": "read",
                            "when": "view.id == 'ext'",
                            "effectiveWhen": "(view.id == 'ext') && !focus.editable && !focus.capture && !overlay.open"
                        },
                        {
                            "command": "ext.danger",
                            "chord": "Mod+Shift+x",
                            "door": "one-way",
                            "when": "view.id == 'ext'"
                        }
                    ]
                }
            ],
            "disabled": []
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(ui_sbx.http("GET", "/api/mvp/plugins", &[], None).await.status, 200);
    ui_sbx.end().await;
}

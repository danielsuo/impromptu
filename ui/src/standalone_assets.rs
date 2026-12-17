//! Standalone explicit-root `[panes].paths` & `[windows].paths` discovery for `ui`.
//! Note: candidate discovery currently walks configured roots on demand; cache per snapshot if
//! directory sizes ever warrant it.

use impromptu_host::config::assets::{
    dedup_pane_decls, is_pane_asset_file, is_pane_decl_file, is_pane_iframe_file,
    is_theme_asset_file, is_window_asset_file, parse_pane_decl_file, str_list,
};
use impromptu_host::config::{
    asset_allowed, canonical_root_check, discover_assets_from_paths, try_load_config,
    DiscoveredAsset,
};
use impromptu_host::plugin::{
    is_valid_plugin_ident, LayoutDescriptor, ThemeDescriptor, ThemeMode, WidgetDecl,
    WidgetDescriptor, WidgetMode,
};
use impromptu_host::config::fold_lex_path;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedPluginWindow {
    Script(String),
    Json(String),
}

pub(crate) fn merge_roots(base: &[PathBuf], extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = base.to_vec();
    for r in extra {
        if !out.contains(r) {
            out.push(r.clone());
        }
    }
    out
}

fn discover_section_assets(
    cfg_path: Option<&Path>,
    section: &str,
    is_asset: &dyn Fn(&Path) -> bool,
) -> Result<Vec<DiscoveredAsset>, String> {
    let Some(p) = cfg_path.filter(|p| p.is_file()) else { return Ok(Vec::new()) };
    let Ok(val) = try_load_config::<Value>(p) else { return Ok(Vec::new()) };
    let paths = str_list(&val[section]["paths"]);
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    discover_assets_from_paths(&paths, p.parent(), &[], section, &canonical_root_check, is_asset)
}

fn is_dist_build_artifact(path: &Path, root: &Path) -> bool {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components().any(|c| matches!(c, std::path::Component::Normal(s) if s == "dist"))
}

fn discover_default_ui_assets(
    cfg_path: Option<&Path>,
    subdirs: &[&str],
    is_asset: &dyn Fn(&Path) -> bool,
) -> Result<Vec<DiscoveredAsset>, String> {
    let Some(ui_dir) = crate::ui_construct::ui_assets_dir_for_config(cfg_path) else {
        return Ok(Vec::new());
    };
    let mut paths = Vec::new();
    for sub in subdirs {
        let dir = ui_dir.join(sub);
        if dir.is_dir() {
            paths.push(dir.display().to_string());
        }
    }
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let mut assets =
        discover_assets_from_paths(&paths, None, &[], "ui", &canonical_root_check, is_asset)?;
    assets.retain(|a| !is_dist_build_artifact(&a.path, &a.root));
    Ok(assets)
}

fn parse_standalone_pane_decl(
    asset: &DiscoveredAsset,
    is_single_file: bool,
    roots: &mut Vec<PathBuf>,
) -> Option<(WidgetDecl, Option<PathBuf>)> {
    let (mut decl, mut entry_abs) =
        parse_pane_decl_file(&asset.path, |ep, parent| Ok(fold_lex_path(ep, parent).ok()))
            .map_err(|e| {
                eprintln!("[panes] skipping malformed asset '{}': {e}", asset.path.display());
            })
            .ok()?;
    // Support direct standalone `*.view.json` / ViewSpec documents (v = 1 + atoms array)
    // as zero-boilerplate `mode = "spec"` panes.
    if !decl.has_target() {
        if let Ok(raw) = try_load_config::<Value>(&asset.path) {
            let is_view_spec = raw.get("v").and_then(Value::as_u64) == Some(1)
                && raw.get("atoms").is_some_and(Value::is_array);
            let has_nested_spec = raw.get("view_spec").is_some_and(Value::is_object)
                || raw.get("spec").is_some_and(Value::is_object);
            if is_view_spec || has_nested_spec {
                decl.mode = Some(WidgetMode::Spec);
                if decl.kind.ends_with(".view") {
                    decl.kind = decl.kind.trim_end_matches(".view").to_string();
                }
                if decl.title.trim().is_empty() {
                    if let Some(t) = raw.get("title").and_then(Value::as_str) {
                        decl.title = t.to_string();
                    }
                }
            }
        }
    }
    if !decl.has_target() {
        eprintln!(
            "[panes] skipping '{}' (requires entry, url, or explicit mode = \"spec\")",
            asset.path.display()
        );
        return None;
    }
    if decl.infer_mode() == WidgetMode::Spec && entry_abs.is_none() && decl.url.is_none() {
        if let Ok(abs) = fold_lex_path(&asset.path, None) {
            decl.entry = Some(abs.display().to_string());
            entry_abs = Some(abs);
        }
    }
    if !is_valid_plugin_ident(&decl.kind) {
        eprintln!("[panes] skipping '{}' (invalid pane kind '{}')", asset.path.display(), decl.kind);
        return None;
    }
    if !asset_allowed(&asset.include_only, &asset.exclude, &decl.kind, &asset.path) {
        return None;
    }
    if !is_single_file {
        if !roots.contains(&asset.root) {
            roots.push(asset.root.clone());
        }
    } else if let (Some(abs), Some(dir)) = (&entry_abs, asset.path.parent()) {
        if abs.parent() == Some(dir)
            && canonical_root_check(abs, dir).is_ok()
            && !roots.contains(abs)
        {
            roots.push(abs.clone());
        }
    }
    Some((decl, entry_abs))
}

pub(crate) fn standalone_pane_candidates(
    cfg_path: Option<&Path>,
) -> Result<(Vec<WidgetDescriptor>, Vec<PathBuf>), String> {
    let mut roots = Vec::new();
    let mut parsed = Vec::new();
    let mut raw = Vec::new();
    let mut assets = discover_section_assets(cfg_path, "panes", &is_pane_asset_file)?;
    assets.extend(discover_default_ui_assets(
        cfg_path,
        &["widgets", "components"],
        &is_pane_asset_file,
    )?);
    for asset in assets {
        let is_single = asset.root == asset.path;
        if is_pane_decl_file(&asset.path) {
            if let Some(item) = parse_standalone_pane_decl(&asset, is_single, &mut roots) {
                parsed.push(item);
            }
        } else {
            let kind = asset.path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            if !is_valid_plugin_ident(&kind) {
                eprintln!("[panes] skipping '{}' (invalid pane kind '{}')", asset.path.display(), kind);
                continue;
            }
            if !asset_allowed(&asset.include_only, &asset.exclude, &kind, &asset.path) {
                continue;
            }
            if !roots.contains(&asset.root) {
                roots.push(asset.root.clone());
            }
            let abs = fold_lex_path(&asset.path, None).unwrap_or_else(|_| asset.path.clone());
            let mode =
                if is_pane_iframe_file(&asset.path) { WidgetMode::Iframe } else { WidgetMode::Module };
            let decl = WidgetDecl {
                kind,
                mode: Some(mode),
                entry: Some(abs.display().to_string()),
                ..WidgetDecl::default()
            };
            raw.push((decl, Some(abs)));
        }
    }
    let mut widgets: Vec<WidgetDescriptor> =
        dedup_pane_decls(parsed, raw).into_iter().map(|d| d.into_descriptor("local")).collect();
    let mut seen_kinds: BTreeSet<String> = widgets.iter().map(|w| w.kind.clone()).collect();
    if let Ok(ui_settings) = crate::settings::load_ui_settings(cfg_path) {
        for (kind, spec) in ui_settings.views {
            if !is_valid_plugin_ident(&kind) || !seen_kinds.insert(kind.clone()) {
                continue;
            }
            let title = spec
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&kind)
                .to_string();
            widgets.push(
                WidgetDecl {
                    kind,
                    title,
                    mode: Some(WidgetMode::Spec),
                    spec: Some(spec),
                    ..WidgetDecl::default()
                }
                .into_descriptor("local"),
            );
        }
    }
    Ok((widgets, roots))
}

pub(crate) fn standalone_window_candidates(
    cfg_path: Option<&Path>,
) -> Result<(Vec<LayoutDescriptor>, Vec<PathBuf>), String> {
    let mut roots = Vec::new();
    let mut out = Vec::new();
    let mut seen_names = BTreeSet::new();
    let mut assets = discover_section_assets(cfg_path, "windows", &is_window_asset_file)?;
    assets.extend(discover_default_ui_assets(
        cfg_path,
        &["layouts"],
        &is_window_asset_file,
    )?);
    for asset in assets {
        let name = asset.path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if !is_valid_plugin_ident(&name) {
            eprintln!(
                "[windows] skipping '{}' (invalid window name '{}')",
                asset.path.display(),
                name
            );
            continue;
        }
        if !asset_allowed(&asset.include_only, &asset.exclude, &name, &asset.path) {
            continue;
        }
        if !roots.contains(&asset.root) {
            roots.push(asset.root.clone());
        }
        let abs = fold_lex_path(&asset.path, None).unwrap_or_else(|_| asset.path.clone());
        if seen_names.insert(name.clone()) {
            out.push(LayoutDescriptor { plugin: "local".into(), name, path: abs.display().to_string() });
        }
    }
    Ok((out, roots))
}

pub(crate) fn standalone_theme_candidates(
    cfg_path: Option<&Path>,
) -> Result<(Vec<ThemeDescriptor>, Vec<PathBuf>), String> {
    let mut out = Vec::new();
    let mut roots = Vec::new();
    let mut seen_ids = BTreeSet::new();
    for asset in discover_section_assets(cfg_path, "themes", &is_theme_asset_file)? {
        let id = asset.path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if !is_valid_plugin_ident(&id) {
            continue;
        }
        if !asset_allowed(&asset.include_only, &asset.exclude, &id, &asset.path) {
            continue;
        }
        if !roots.contains(&asset.root) {
            roots.push(asset.root.clone());
        }
        let abs = fold_lex_path(&asset.path, None).unwrap_or_else(|_| asset.path.clone());
        if seen_ids.insert(id.clone()) {
            out.push(ThemeDescriptor {
                plugin: "local".into(),
                title: id.clone(),
                id,
                description: None,
                entry: abs.display().to_string(),
                mode: ThemeMode::Both,
            });
        }
    }
    Ok((out, roots))
}

#[cfg(test)]
mod tests {
    use super::standalone_pane_candidates;

    #[test]
    fn rejected_single_file_pane_manifests_do_not_leak_entry_into_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        std::fs::write(dir.join("entry_no_target.js"), "// a").unwrap();
        std::fs::write(dir.join("entry_bad_kind.js"), "// b").unwrap();
        std::fs::write(dir.join("entry_excluded.js"), "// c").unwrap();
        std::fs::write(dir.join("excluded_raw.js"), "// d").unwrap();
        std::fs::write(dir.join("no_target.json"), r#"{"kind":"no_target"}"#).unwrap();
        std::fs::write(
            dir.join("bad_kind.json"),
            r#"{"kind":"bad kind","entry":"entry_bad_kind.js"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("excluded.json"),
            r#"{"kind":"skip_me","entry":"entry_excluded.js"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("panes.json"),
            r#"{"entries":[
                "no_target.json",
                "bad_kind.json",
                {"path":"excluded.json","exclude":["skip_me"]},
                {"path":"excluded_raw.js","exclude":["excluded_raw"]}
            ]}"#,
        )
        .unwrap();
        let cfg = dir.join("config.toml");
        std::fs::write(&cfg, "[panes]\npaths = [\"panes.json\"]\n").unwrap();

        let (widgets, roots) = standalone_pane_candidates(Some(&cfg)).unwrap();
        assert!(widgets.is_empty(), "expected no widgets, got {widgets:?}");
        assert!(roots.is_empty(), "expected no leaked roots, got {roots:?}");
    }

    #[test]
    fn default_ui_dirs_auto_discover_widgets_components_and_layouts_with_config_precedence() {
        use super::standalone_window_candidates;
        use impromptu_host::plugin::WidgetMode;

        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let ui_dir = dir.join("ui");
        std::fs::create_dir_all(ui_dir.join("widgets")).unwrap();
        std::fs::create_dir_all(ui_dir.join("components")).unwrap();
        std::fs::create_dir_all(ui_dir.join("layouts")).unwrap();

        std::fs::write(
            ui_dir.join("widgets").join("built-mentions.view.json"),
            r#"{"v":1,"id":"built-mentions","title":"Built Mentions","layout":"stack","sources":{"m":{"read":{"Nodes":{"tags":["message"],"limit":10}}}},"capabilities":["store.read:nodes"],"atoms":[{"kind":"list","id":"l","source":"m","row_key":"$row.id","primary":"$row.body.text","empty_label":"Empty"}]}"#,
        )
        .unwrap();
        std::fs::write(
            ui_dir.join("components").join("custom-chip.js"),
            "export function render(el) { el.textContent = 'ok'; }\n",
        )
        .unwrap();
        std::fs::write(
            ui_dir.join("layouts").join("mentions-board.tmux"),
            "new-window -n Mentions\n",
        )
        .unwrap();

        // Works even when config.toml has no explicit [panes]/[windows] sections (or doesn't exist yet).
        let cfg = dir.join("config.toml");
        let (widgets, _wroots) = standalone_pane_candidates(Some(&cfg)).unwrap();
        let built = widgets
            .iter()
            .find(|w| w.kind == "built-mentions")
            .expect("auto-discovered built-mentions.view.json");
        assert_eq!(built.mode, WidgetMode::Spec);
        assert_eq!(built.title, "Built Mentions");
        let comp = widgets
            .iter()
            .find(|w| w.kind == "custom-chip")
            .expect("auto-discovered ui/components/custom-chip.js");
        assert_eq!(comp.mode, WidgetMode::Module);

        let (layouts, _lroots) = standalone_window_candidates(Some(&cfg)).unwrap();
        assert!(
            layouts.iter().any(|l| l.name == "mentions-board"),
            "expected auto-discovered ui/layouts/mentions-board.tmux, got {layouts:?}"
        );

        // Explicit [panes].paths overrides ui/widgets on kind collision.
        let override_dir = dir.join("custom_panes");
        std::fs::create_dir_all(&override_dir).unwrap();
        std::fs::write(
            override_dir.join("built-mentions.view.json"),
            r#"{"v":1,"id":"built-mentions","title":"Override Title","layout":"stack","sources":{},"capabilities":[],"atoms":[]}"#,
        )
        .unwrap();
        std::fs::write(&cfg, "[panes]\npaths = [\"custom_panes\"]\n").unwrap();
        let (widgets2, _) = standalone_pane_candidates(Some(&cfg)).unwrap();
        let overridden = widgets2
            .iter()
            .find(|w| w.kind == "built-mentions")
            .expect("overridden built-mentions");
        assert_eq!(overridden.title, "Override Title");
    }

    #[test]
    fn default_ui_discovery_ignores_compiled_dist_subtrees() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let ui_dir = dir.join("ui");
        std::fs::create_dir_all(ui_dir.join("widgets/channels/dist")).unwrap();
        std::fs::create_dir_all(ui_dir.join("widgets/settings/dist")).unwrap();
        std::fs::create_dir_all(ui_dir.join("components/dist")).unwrap();

        // Compiled 1P TS build artifacts under `dist/` must never be ingested as `local` widgets.
        std::fs::write(
            ui_dir.join("widgets/channels/dist/channel_views.js"),
            "export const x = 1;\n",
        )
        .unwrap();
        std::fs::write(
            ui_dir.join("widgets/settings/dist/index.js"),
            "export const y = 2;\n",
        )
        .unwrap();
        std::fs::write(
            ui_dir.join("components/dist/feed.js"),
            "export const z = 3;\n",
        )
        .unwrap();

        // User-authored standalone widgets directly under `<ui_dir>/widgets/` still auto-discover.
        std::fs::write(
            ui_dir.join("widgets/user-card.js"),
            "export function render(el) { el.textContent = 'hi'; }\n",
        )
        .unwrap();

        let cfg = dir.join("config.toml");
        let (widgets, _roots) = standalone_pane_candidates(Some(&cfg)).unwrap();
        let kinds: Vec<&str> = widgets.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(kinds, vec!["user-card"], "dist/ artifacts leaked into local widgets: {kinds:?}");
    }
}

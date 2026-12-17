use super::super::{
    resolve_layout_descriptor_with, resolve_theme_descriptor_with, resolve_widget_descriptor_with,
    theme_decl_from_path, LayoutDecl, LayoutDescriptor, LayoutItem, SkillDecl, SkillItem,
    ThemeDecl, ThemeDescriptor, ThemeItem, ThemeMode, WidgetDecl, WidgetDescriptor,
};
use crate::config::assets::{
    dedup_pane_decls, discover_colocated_panes, discover_colocated_themes,
    discover_colocated_windows,
};
use crate::config::{fold_lex_path, resolve_path};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub fn resolve_widget_descriptor(
    plugin: &str,
    root_dir: &Path,
    decl: &WidgetDecl,
) -> Result<WidgetDescriptor, String> {
    resolve_widget_descriptor_with(plugin, root_dir, decl, fold_lex_path)
}

pub fn resolve_layout_descriptor(
    plugin: &str,
    root_dir: &Path,
    decl: &LayoutDecl,
) -> Result<LayoutDescriptor, String> {
    resolve_layout_descriptor_with(plugin, root_dir, decl, fold_lex_path)
}

pub fn resolve_theme_descriptor(
    plugin: &str,
    root_dir: &Path,
    decl: &ThemeDecl,
) -> Result<ThemeDescriptor, String> {
    resolve_theme_descriptor_with(plugin, root_dir, decl, fold_lex_path)
}

pub(super) fn resolve_entry_path(raw: &str, cfg_dir: Option<&Path>) -> Option<PathBuf> {
    let p = resolve_path(raw)?;
    if p.is_relative() {
        if let Some(base) = cfg_dir {
            let joined = base.join(&p);
            if joined.exists() {
                return Some(joined);
            }
        }
    }
    Some(p)
}

fn discover_colocated_skills(root_dir: &Path) -> Vec<PathBuf> {
    let skills_dir = root_dir.join("skills");
    if !skills_dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&skills_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let sm = p.join("SKILL.md");
            if p.is_dir() && sm.is_file() {
                if let Ok(folded) = fold_lex_path(&sm, Some(root_dir)) {
                    out.push(folded);
                }
            }
        }
    }
    out.sort();
    out
}

pub(super) fn collect_manifest_widgets(
    root_dir: &Path,
    items: Vec<WidgetDecl>,
) -> Result<Vec<WidgetDecl>, String> {
    let primary = items.into_iter().map(|w| {
        let abs = w
            .entry
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|raw| fold_lex_path(Path::new(raw), Some(root_dir)).ok());
        (w, abs)
    });
    let secondary = discover_colocated_panes(root_dir, fold_lex_path)?;
    Ok(dedup_pane_decls(primary, secondary))
}

pub(super) fn collect_manifest_skills(
    root_dir: &Path,
    items: Vec<SkillItem>,
) -> Result<(Vec<PathBuf>, Vec<SkillDecl>), String> {
    if root_dir.as_os_str().is_empty() {
        // Embedded manifests without an on-disk plugin directory have no root to resolve
        // relative skill paths against (and must not scan the caller's CWD `./skills`).
        let skills = items
            .into_iter()
            .filter_map(|item| match item {
                SkillItem::Decl(s)
                    if s.path.as_deref().map(str::trim).is_none_or(str::is_empty) =>
                {
                    Some(s)
                }
                _ => None,
            })
            .collect();
        return Ok((Vec::new(), skills));
    }
    let mut skill_paths = Vec::new();
    let mut seen_skill_paths = BTreeSet::new();
    let mut skills = Vec::new();
    for item in items {
        match item {
            SkillItem::Path(raw) => {
                let p = fold_lex_path(Path::new(raw.trim()), Some(root_dir))?;
                if seen_skill_paths.insert(p.clone()) {
                    skill_paths.push(p);
                }
            }
            SkillItem::Decl(mut s) => {
                if let Some(p) = s.path.as_deref().map(str::trim).filter(|x| !x.is_empty()) {
                    let abs = fold_lex_path(Path::new(p), Some(root_dir))?;
                    seen_skill_paths.insert(abs.clone());
                    s.path = Some(abs.display().to_string());
                }
                skills.push(s);
            }
        }
    }
    for p in discover_colocated_skills(root_dir) {
        if seen_skill_paths.insert(p.clone()) {
            skill_paths.push(p);
        }
    }
    Ok((skill_paths, skills))
}

pub(super) fn collect_manifest_layouts(
    root_dir: &Path,
    items: Vec<LayoutItem>,
) -> Result<Vec<LayoutDecl>, String> {
    let mut layouts = Vec::new();
    let mut seen_layouts = BTreeSet::new();
    let mut seen_layout_paths = BTreeSet::new();
    for item in items {
        let decl = match item {
            LayoutItem::Path(raw) => {
                let p = Path::new(raw.trim());
                let nm = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("layout")
                    .to_string();
                LayoutDecl {
                    name: nm,
                    path: raw,
                }
            }
            LayoutItem::Decl(d) => d,
        };
        if seen_layouts.insert(decl.name.clone()) {
            if let Ok(abs) = fold_lex_path(Path::new(decl.path.trim()), Some(root_dir)) {
                seen_layout_paths.insert(abs);
            }
            layouts.push(decl);
        }
    }
    for (name, rel_path, abs_path) in discover_colocated_windows(root_dir, fold_lex_path) {
        if !seen_layout_paths.contains(&abs_path) && seen_layouts.insert(name.clone()) {
            seen_layout_paths.insert(abs_path);
            layouts.push(LayoutDecl {
                name,
                path: rel_path,
            });
        }
    }
    Ok(layouts)
}

pub(super) fn collect_manifest_themes(
    plugin: &str,
    root_dir: &Path,
    items: Vec<ThemeItem>,
) -> Result<Vec<ThemeDecl>, String> {
    let mut themes = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut seen_paths = BTreeSet::new();
    for item in items {
        let decl = match item {
            ThemeItem::Path(raw) => theme_decl_from_path(raw),
            ThemeItem::Decl(d) => d,
        };
        // Validate id + lexical confinement + .css extension eagerly on manifest load.
        let desc = resolve_theme_descriptor(plugin, root_dir, &decl)?;
        if seen_ids.insert(decl.id.clone()) {
            seen_paths.insert(PathBuf::from(desc.entry));
            themes.push(decl);
        }
    }
    for (id, rel_path, abs_path) in discover_colocated_themes(root_dir, fold_lex_path) {
        if !seen_paths.contains(&abs_path) && seen_ids.insert(id.clone()) {
            let decl = ThemeDecl {
                id,
                title: None,
                description: None,
                entry: rel_path,
                mode: ThemeMode::Both,
            };
            if resolve_theme_descriptor(plugin, root_dir, &decl).is_ok() {
                seen_paths.insert(abs_path);
                themes.push(decl);
            }
        }
    }
    Ok(themes)
}


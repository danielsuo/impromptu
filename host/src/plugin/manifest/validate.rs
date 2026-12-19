use super::PluginGroupDecl;
use super::super::protocol::{
    CallbackDecl, CommandDecl, CommandDescriptor, LayoutDecl, LayoutDescriptor, ObjectDecl,
    ObjectDescriptor, TableAccessDecl, TableDecl, ThemeDecl, ThemeDescriptor, ThemeMode,
    WidgetDecl, WidgetDescriptor, WidgetMode,
};
use super::TableItem;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub fn is_reserved_core_table(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "nodes"
            | "node_tags"
            | "node_tag_index"
            | "store_meta"
            | "op_dedupe"
            | "_orm_tables"
            | "edges"
            | "events"
            | "skills"
            | "role_skills"
            | "agent_skills"
            | "windows"
            | "panes"
            | "models"
            | "quota_buckets"
            | "quota_samples"
            | "blobs"
            | "oop_widgets"
            | "oop_layouts"
            | "plugins"
            | "skill_paths"
    ) || low.starts_with("sqlite_")
}

pub fn is_valid_plugin_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn is_safe_iframe_url(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || t.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    t.starts_with("https://")
        || t.starts_with("http://")
        || (t.starts_with('/') && !t.starts_with("//"))
}

pub const RESERVED_LOCAL_PLUGIN_NAME: &str = "local";

pub fn validate_plugin_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if !is_valid_plugin_ident(name) {
        return Err(format!("invalid plugin name '{raw}'"));
    }
    if name.eq_ignore_ascii_case(RESERVED_LOCAL_PLUGIN_NAME) {
        return Err("plugin name 'local' is reserved for standalone configured assets".into());
    }
    Ok(name.to_string())
}

pub fn validate_callback_decl(cb: &CallbackDecl) -> Result<(), String> {
    let pat = cb.pattern.trim();
    if pat.is_empty() {
        return Err("plugin callback pattern must not be empty".into());
    }
    if cb.command.is_some() && matches!(pat, "model.chunk" | "model.thought" | "model.*" | "*") {
        return Err(format!(
            "one-shot command callback is disallowed on high-frequency pattern '{pat}'"
        ));
    }
    if let Some(cmd) = &cb.command {
        if cmd.first().is_none_or(|s| s.trim().is_empty()) {
            return Err(format!("one-shot callback for '{pat}' has empty command"));
        }
    }
    Ok(())
}

pub fn resolve_widget_descriptor_with<F>(
    plugin: &str,
    root_dir: &Path,
    decl: &WidgetDecl,
    fold_path: F,
) -> Result<WidgetDescriptor, String>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let kind = decl.kind.trim();
    if kind.is_empty() {
        return Err(format!("plugin '{plugin}': widget kind must not be empty"));
    }
    let entry = decl
        .entry
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            fold_path(Path::new(raw), Some(root_dir))
                .map(|p| p.display().to_string())
                .map_err(|e| format!("plugin '{plugin}' widget '{kind}': {e}"))
        })
        .transpose()?;
    let url = decl.url.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let mut resolved = decl.clone();
    resolved.kind = kind.to_string();
    resolved.entry = entry;
    resolved.url = url;
    if resolved.mode.is_none() {
        resolved.mode = Some(if resolved.url.is_some()
            || resolved.entry.as_deref().is_some_and(|e| e.ends_with(".html") || e.ends_with(".htm"))
        {
            WidgetMode::Iframe
        } else if resolved.entry.as_deref().is_some_and(|e| e.ends_with(".js") || e.ends_with(".mjs")) {
            WidgetMode::Module
        } else {
            WidgetMode::Spec
        });
    }
    Ok(resolved.into_descriptor(plugin))
}

pub fn validate_command_decl(plugin: &str, decl: &CommandDecl) -> Result<(), String> {
    let id = decl.id.trim();
    let id_ok = !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !id_ok {
        return Err(format!("plugin '{plugin}': invalid command id '{}'", decl.id));
    }
    if decl.title.trim().is_empty() {
        return Err(format!("plugin '{plugin}': command '{id}' title must not be empty"));
    }
    if decl.aliases.iter().any(|a| a.trim().is_empty()) {
        return Err(format!("plugin '{plugin}': command '{id}' aliases entries must not be empty"));
    }
    Ok(())
}

pub fn validate_manifest_commands(plugin: &str, items: &[CommandDecl]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for decl in items {
        validate_command_decl(plugin, decl)?;
        let id = decl.id.trim();
        if !seen.insert(id.to_string()) {
            return Err(format!("plugin '{plugin}': duplicate command id '{id}'"));
        }
    }
    Ok(())
}

pub fn resolve_command_descriptor(
    plugin: &str,
    decl: &CommandDecl,
) -> Result<CommandDescriptor, String> {
    validate_command_decl(plugin, decl)?;
    let opt = |v: &Option<String>| {
        v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };
    Ok(CommandDescriptor {
        plugin: plugin.to_string(),
        id: decl.id.trim().to_string(),
        title: decl.title.trim().to_string(),
        subtitle: opt(&decl.subtitle),
        description: opt(&decl.description),
        category: opt(&decl.category),
        kind: opt(&decl.kind),
        target: opt(&decl.target),
        method: opt(&decl.method),
        payload: decl.payload.clone(),
        shortcut: opt(&decl.shortcut),
        aliases: decl.aliases.iter().map(|a| a.trim().to_string()).collect(),
        default_enabled: decl.default_enabled,
    })
}

pub fn validate_object_decl(plugin: &str, decl: &ObjectDecl) -> Result<(), String> {
    let id = decl.id.trim();
    let id_ok = !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
    if !id_ok {
        return Err(format!("plugin '{plugin}': invalid object id '{}'", decl.id));
    }
    if decl.title.trim().is_empty() {
        return Err(format!("plugin '{plugin}': object '{id}' title must not be empty"));
    }
    if let Some(p) = decl.prefix.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !matches!(p, "@" | "#" | "/" | ">" | ":") {
            return Err(format!(
                "plugin '{plugin}': object '{id}' prefix '{p}' must be one of @, #, /, >, :"
            ));
        }
    }
    if decl.aliases.iter().any(|a| a.trim().is_empty()) {
        return Err(format!("plugin '{plugin}': object '{id}' aliases entries must not be empty"));
    }
    if decl.keywords.iter().any(|k| k.trim().is_empty()) {
        return Err(format!("plugin '{plugin}': object '{id}' keywords entries must not be empty"));
    }
    if decl.tags.iter().any(|t| t.trim().is_empty()) {
        return Err(format!("plugin '{plugin}': object '{id}' tags entries must not be empty"));
    }
    if let Some(tbl) = decl.table.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !super::is_valid_plugin_ident(tbl) {
            return Err(format!("plugin '{plugin}': object '{id}' invalid table '{tbl}'"));
        }
    }
    Ok(())
}

pub fn validate_manifest_objects(plugin: &str, items: &[ObjectDecl]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for decl in items {
        validate_object_decl(plugin, decl)?;
        let id = decl.id.trim();
        if !seen.insert(id.to_string()) {
            return Err(format!("plugin '{plugin}': duplicate object id '{id}'"));
        }
    }
    Ok(())
}

pub fn resolve_object_descriptor(
    plugin: &str,
    decl: &ObjectDecl,
) -> Result<ObjectDescriptor, String> {
    validate_object_decl(plugin, decl)?;
    let opt = |v: &Option<String>| {
        v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
    };
    Ok(ObjectDescriptor {
        plugin: plugin.to_string(),
        id: decl.id.trim().to_string(),
        title: decl.title.trim().to_string(),
        subtitle: opt(&decl.subtitle),
        description: opt(&decl.description),
        kind: opt(&decl.kind),
        prefix: opt(&decl.prefix),
        mention: opt(&decl.mention),
        table: opt(&decl.table),
        tags: decl.tags.iter().map(|t| t.trim().to_string()).collect(),
        id_field: opt(&decl.id_field),
        title_field: opt(&decl.title_field),
        subtitle_field: opt(&decl.subtitle_field),
        action_kind: opt(&decl.action_kind),
        target: opt(&decl.target),
        method: opt(&decl.method),
        payload: decl.payload.clone(),
        aliases: decl.aliases.iter().map(|a| a.trim().to_string()).collect(),
        keywords: decl.keywords.iter().map(|k| k.trim().to_string()).collect(),
        default_enabled: decl.default_enabled,
    })
}

pub fn resolve_layout_descriptor_with<F>(
    plugin: &str,
    root_dir: &Path,
    decl: &LayoutDecl,
    fold_path: F,
) -> Result<LayoutDescriptor, String>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let name = decl.name.trim();
    if name.is_empty() {
        return Err(format!("plugin '{plugin}': layout name must not be empty"));
    }
    let abs = fold_path(Path::new(decl.path.trim()), Some(root_dir))
        .map_err(|e| format!("plugin '{plugin}' layout '{name}': {e}"))?;
    Ok(LayoutDescriptor {
        plugin: plugin.to_string(),
        name: name.to_string(),
        path: abs.display().to_string(),
    })
}

fn validate_manifest_table_file(
    plugin: &str,
    table: &str,
    raw: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let low = raw.to_ascii_lowercase();
    if raw.is_empty()
        || raw.len() > 128
        || raw != raw.trim()
        || raw.starts_with('.')
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains(':')
        || raw.bytes().any(|b| b == 0 || b.is_ascii_control())
        || low.ends_with("-wal")
        || low.ends_with("-shm")
        || low.ends_with("-journal")
    {
        return Err(format!("plugin '{plugin}' table '{table}': invalid sibling file '{raw}'"));
    }
    Ok(Some(raw.to_string()))
}

pub fn validate_manifest_tables(
    plugin: &str,
    items: Vec<TableItem>,
) -> Result<(Vec<TableDecl>, Vec<TableAccessDecl>), String> {
    let mut tables = Vec::new();
    let mut table_access = Vec::new();
    for item in items {
        match item {
            TableItem::Access(a) => {
                let name = a.name.trim();
                if !is_valid_plugin_ident(name) {
                    return Err(format!("plugin '{plugin}': invalid table name '{}'", a.name));
                }
                let file = validate_manifest_table_file(plugin, name, a.file.as_deref())?;
                table_access.push(TableAccessDecl {
                    name: name.to_string(),
                    access: a.access,
                    file,
                });
            }
            TableItem::Decl(mut t) => {
                let tname = t.name.trim().to_string();
                if !is_valid_plugin_ident(&tname) {
                    return Err(format!("plugin '{plugin}': invalid table name '{}'", t.name));
                }
                if is_reserved_core_table(&tname) {
                    return Err(format!(
                        "plugin '{plugin}': reserved Store table '{}' cannot be defined as an owned table; use access = \"read\"|\"read_write\"",
                        t.name
                    ));
                }
                if t.columns.is_empty() {
                    return Err(format!(
                        "plugin '{plugin}': table '{}' must define columns or access = \"read\"|\"read_write\"",
                        t.name
                    ));
                }
                t.file = validate_manifest_table_file(plugin, &tname, t.file.as_deref())?;
                tables.push(t);
            }
        }
    }
    Ok((tables, table_access))
}

pub fn resolve_theme_descriptor_with<F>(
    plugin: &str,
    root_dir: &Path,
    decl: &ThemeDecl,
    fold_path: F,
) -> Result<ThemeDescriptor, String>
where
    F: Fn(&Path, Option<&Path>) -> Result<PathBuf, String>,
{
    let id = decl.id.trim();
    if !is_valid_plugin_ident(id) {
        return Err(format!("plugin '{plugin}': invalid theme id '{}'", decl.id));
    }
    let raw = decl.entry.trim();
    if raw.is_empty() {
        return Err(format!("plugin '{plugin}' theme '{id}' requires an entry CSS path"));
    }
    let resolved = fold_path(Path::new(raw), Some(root_dir))?;
    if !resolved.starts_with(root_dir) {
        return Err(format!(
            "plugin '{plugin}' theme '{id}' entry '{raw}' escapes plugin root '{}'",
            root_dir.display()
        ));
    }
    let is_css = resolved
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("css"));
    if !is_css {
        return Err(format!("plugin '{plugin}' theme '{id}' entry '{raw}' must be a .css file"));
    }
    let title = decl
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(id)
        .to_string();
    Ok(ThemeDescriptor {
        plugin: plugin.to_string(),
        id: id.to_string(),
        title,
        description: decl
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        entry: resolved.display().to_string(),
        mode: decl.mode,
    })
}

pub fn theme_decl_from_path(raw: String) -> ThemeDecl {
    let p = Path::new(raw.trim());
    let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("theme").to_string();
    ThemeDecl { id, title: None, description: None, entry: raw, mode: ThemeMode::Both }
}

/// Validates additive `[[groups]]` declarations in a `plugin.toml` manifest.
pub fn validate_manifest_groups(
    plugin: &str,
    groups: &[PluginGroupDecl],
) -> Result<Vec<PluginGroupDecl>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(groups.len());
    for g in groups {
        let gname = validate_plugin_name(&g.name)
            .map_err(|e| format!("plugin '{plugin}' [[groups]]: {e}"))?;
        if !seen.insert(gname.clone()) {
            return Err(format!("plugin '{plugin}': duplicate [[groups]] name '{gname}'"));
        }
        let scope = g
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| match s.to_ascii_lowercase().as_str() {
                "agent" => Ok("agent".to_string()),
                "store" => Ok("store".to_string()),
                other => Err(format!(
                    "plugin '{plugin}' group '{gname}': invalid scope '{other}' (expected 'agent' or 'store')"
                )),
            })
            .transpose()?;
        for cb in &g.callbacks {
            validate_callback_decl(cb)
                .map_err(|e| format!("plugin '{plugin}' group '{gname}': {e}"))?;
        }
        for pat in &g.on {
            if pat.trim().is_empty() {
                return Err(format!(
                    "plugin '{plugin}' group '{gname}': 'on' pattern must not be empty"
                ));
            }
        }
        for req in &g.requires {
            if req.trim().is_empty() {
                return Err(format!(
                    "plugin '{plugin}' group '{gname}': 'requires' entry must not be empty"
                ));
            }
        }
        for scheme in &g.emit_schemes {
            let s = scheme.trim().trim_end_matches("://");
            if s.is_empty()
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
            {
                return Err(format!(
                    "plugin '{plugin}' group '{gname}': invalid 'emit_schemes' entry '{scheme}'"
                ));
            }
        }
        let mut normalized = g.clone();
        normalized.name = gname;
        normalized.scope = scope;
        normalized.emit_schemes = g
            .emit_schemes
            .iter()
            .map(|s| s.trim().trim_end_matches("://").to_ascii_lowercase())
            .collect();
        out.push(normalized);
    }
    Ok(out)
}

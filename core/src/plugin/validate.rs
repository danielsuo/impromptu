//! LLM-free manifest identifier, callback, command, object, widget, layout, and theme validation.

use super::protocol::{
    CallbackDecl, CommandDecl, CommandDescriptor, LayoutDecl, LayoutDescriptor, ObjectDecl,
    ObjectDescriptor, ThemeDecl, ThemeDescriptor, ThemeMode, WidgetDecl, WidgetDescriptor,
    WidgetMode,
};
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
        if !is_valid_plugin_ident(tbl) {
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

pub fn validate_manifest_table_file(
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

const SHELL_INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "ash", "csh", "tcsh", "fish", "pwsh", "powershell", "cmd",
];

fn program_basename_lower(raw: &str) -> String {
    let base = raw.trim().rsplit(['/', '\\']).next().unwrap_or("");
    let stem = base
        .strip_suffix(".exe")
        .or_else(|| base.strip_suffix(".EXE"))
        .or_else(|| base.strip_suffix(".cmd"))
        .or_else(|| base.strip_suffix(".CMD"))
        .unwrap_or(base);
    stem.to_ascii_lowercase()
}

/// Detects `cmd = ["sh"|"bash"|"zsh"|"/bin/sh"|"/usr/bin/env sh"|"busybox sh"|...]` shell wrappers
/// so install/uninstall recipes cannot bypass `shell = "..."` badging and validation.
pub fn is_shell_wrapper_cmd(cmd: &[String]) -> bool {
    let mut i = 0;
    while i < cmd.len() {
        let base = program_basename_lower(&cmd[i]);
        if base == "env" {
            i += 1;
            while i < cmd.len() {
                let a = cmd[i].trim();
                if a == "--" {
                    i += 1;
                    break;
                }
                if a == "-S" || a == "--split-string" {
                    if let Some(next) = cmd.get(i + 1) {
                        let toks: Vec<String> =
                            next.split_whitespace().map(str::to_string).collect();
                        return is_shell_wrapper_cmd(&toks);
                    }
                    return false;
                }
                if let Some(rest) = a.strip_prefix("-S") {
                    let toks: Vec<String> = rest.split_whitespace().map(str::to_string).collect();
                    return is_shell_wrapper_cmd(&toks);
                }
                if matches!(a, "-u" | "--unset" | "-C" | "--chdir" | "-a" | "--argv0") {
                    i += 2;
                    continue;
                }
                if a.starts_with('-') || a.contains('=') {
                    i += 1;
                } else {
                    break;
                }
            }
            continue;
        }
        if base == "busybox" && i + 1 < cmd.len() {
            i += 1;
            continue;
        }
        return SHELL_INTERPRETERS.contains(&base.as_str());
    }
    false
}

pub fn is_strict_https_url(raw: &str) -> bool {
    let t = raw.trim();
    let Some(rest) = t.strip_prefix("https://") else { return false };
    if t.len() > 1024 || t.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.starts_with('.') && !host.contains('@')
}

fn is_valid_semver_str(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() || s.len() > 128 { return false; }
    let (no_build, build) = s.split_once('+').map_or((s, None), |(a, b)| (a, Some(b)));
    let (core, pre) = no_build.split_once('-').map_or((no_build, None), |(a, b)| (a, Some(b)));
    let nums: Vec<&str> = core.split('.').collect();
    if nums.len() != 3 || !nums.iter().all(|p| {
        !(p.is_empty() || (p.len() > 1 && p.starts_with('0')))
            && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u64>().is_ok()
    }) {
        return false;
    }
    let ok_id = |seg: &str, no_lz: bool| {
        !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !(no_lz && seg.len() > 1 && seg.starts_with('0') && seg.bytes().all(|b| b.is_ascii_digit()))
    };
    pre.is_none_or(|p| !p.is_empty() && p.split('.').all(|seg| ok_id(seg, true)))
        && build.is_none_or(|b| !b.is_empty() && b.split('.').all(|seg| ok_id(seg, false)))
}

fn is_valid_binary_token(raw: &str) -> bool {
    let t = raw.trim();
    (1..=128).contains(&t.len()) && !matches!(t, "." | "..")
        && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

fn text_interpolates_secret(text: &str, sv: &str) -> bool {
    if [format!("${{{sv}"), format!("%{sv}%"), format!("{{{{{sv}}}}}")]
        .iter()
        .any(|p| text.contains(p))
    {
        return true;
    }
    let bare = format!("${sv}");
    text.match_indices(&bare).any(|(idx, _)| {
        text.as_bytes().get(idx + bare.len()).is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
    })
}

pub fn check_no_secret_refs(
    plugin: &str,
    where_label: &str,
    items: &[String],
    secret_vars: &BTreeSet<String>,
) -> Result<(), String> {
    for item in items {
        for sv in secret_vars {
            if text_interpolates_secret(item, sv) {
                return Err(format!(
                    "plugin '{plugin}': {where_label} must not interpolate secret '{sv}' (secrets are injected via scoped post-scrub env only)"
                ));
            }
        }
    }
    Ok(())
}

fn check_direct_argv(
    plugin: &str,
    where_label: &str,
    argv: &[String],
    secret_vars: &BTreeSet<String>,
) -> Result<(), String> {
    if argv.iter().any(|a| a.trim().is_empty() || a.contains('\0')) {
        return Err(format!("plugin '{plugin}': {where_label} contains an empty or NUL argument"));
    }
    if is_shell_wrapper_cmd(argv) {
        return Err(format!(
            "plugin '{plugin}': {where_label} invokes a shell wrapper; use direct argv (or `shell = \"...\"` on install/uninstall recipes)"
        ));
    }
    check_no_secret_refs(plugin, where_label, argv, secret_vars)
}

macro_rules! setup_ensure {
    ($cond:expr, $($arg:tt)+) => {
        if !($cond) {
            return Err(format!($($arg)+));
        }
    };
}

fn validate_recipe_list(
    plugin: &str,
    bin: &str,
    kind: &str,
    os: &str,
    recipes: &[super::manifest::SetupRecipe],
    secret_vars: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    let mut ids = BTreeSet::new();
    for r in recipes {
        let id = r.id.trim();
        let loc = format!("binary '{bin}' {kind}.{os} recipe '{}'", r.id);
        setup_ensure!(is_valid_plugin_ident(id) && id.len() <= 64, "plugin '{plugin}': {loc} invalid id");
        setup_ensure!(ids.insert(id.to_string()), "plugin '{plugin}': {loc} duplicate recipe id");
        setup_ensure!(
            r.cmd.is_empty() == r.shell.is_some(),
            "plugin '{plugin}': {loc} must specify exactly one of non-empty `cmd` or `shell`"
        );
        if !r.cmd.is_empty() {
            check_direct_argv(plugin, &loc, &r.cmd, secret_vars)?;
        } else if let Some(sh) = &r.shell {
            setup_ensure!(!sh.trim().is_empty() && !sh.contains('\0'), "plugin '{plugin}': {loc} empty `shell`");
            check_no_secret_refs(plugin, &loc, std::slice::from_ref(sh), secret_vars)?;
        }
        setup_ensure!(
            r.requires_bin.as_deref().is_none_or(is_valid_binary_token),
            "plugin '{plugin}': {loc} invalid requires_bin"
        );
        setup_ensure!(
            r.docs_url.as_deref().is_none_or(is_strict_https_url),
            "plugin '{plugin}': {loc} docs_url must be https://"
        );
    }
    Ok(ids)
}

/// Validates `[setup]` strictly at manifest load time (zero silent fallback), including cross-field
/// checks against `manifest_cmd` and `manifest_env` so declared secrets never touch `argv`/`[env]`.
pub fn validate_manifest_setup(
    plugin: &str,
    setup: &super::manifest::ManifestSetup,
    manifest_cmd: &[String],
    manifest_env: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    use crate::redact::{is_forbidden_secret_env_name, is_valid_secret_env_name};
    let ok_env = |s: &str| s.trim() == s && is_valid_secret_env_name(s) && !is_forbidden_secret_env_name(s);

    let (mut seen_keys, mut seen_envs, mut secret_vars) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    for s in &setup.secrets {
        let key = s.key.as_str();
        setup_ensure!(ok_env(key), "plugin '{plugin}': invalid setup secret key '{key}'");
        setup_ensure!(seen_keys.insert(key.to_string()), "plugin '{plugin}': duplicate setup secret key '{key}'");
        let env_var = s.env_var.as_deref().unwrap_or(key);
        setup_ensure!(ok_env(env_var), "plugin '{plugin}': secret '{key}' invalid or forbidden env_var '{env_var}'");
        setup_ensure!(seen_envs.insert(env_var.to_string()), "plugin '{plugin}': duplicate secret env_var '{env_var}'");
        secret_vars.extend([key.to_string(), env_var.to_string()]);
        setup_ensure!(
            s.help_url.as_deref().is_none_or(is_strict_https_url),
            "plugin '{plugin}': secret '{key}' help_url must be https://"
        );
        setup_ensure!(
            s.placeholder.as_deref().is_none_or(|p| !p.trim().is_empty() && p.len() <= 64),
            "plugin '{plugin}': secret '{key}' placeholder must be 1..=64 chars"
        );
        let mut shared_seen = BTreeSet::new();
        for peer in &s.shared_with {
            setup_ensure!(
                peer.trim() == peer && is_valid_plugin_ident(peer) && peer != plugin && shared_seen.insert(peer.as_str()),
                "plugin '{plugin}': secret '{key}' invalid or duplicate shared_with '{peer}'"
            );
        }
        setup_ensure!(
            !manifest_env.contains_key(key) && !manifest_env.contains_key(env_var),
            "plugin '{plugin}': plaintext [env] must not set declared setup secret '{key}'/'{env_var}'"
        );
    }

    check_no_secret_refs(plugin, "cmd/args", manifest_cmd, &secret_vars)?;
    for (ek, ev) in manifest_env {
        check_no_secret_refs(plugin, &format!("env.{ek}"), std::slice::from_ref(ev), &secret_vars)?;
    }
    setup_ensure!(
        !setup.require_any_binary || !setup.requires_binaries.is_empty(),
        "plugin '{plugin}': setup.require_any_binary = true requires [[setup.requires_binaries]]"
    );

    let mut seen_bins = BTreeSet::new();
    for b in &setup.requires_binaries {
        let (name, bin) = (b.name.trim(), b.effective_binary());
        setup_ensure!((1..=128).contains(&name.len()), "plugin '{plugin}': requires_binaries.name must be 1..=128 chars");
        setup_ensure!(is_valid_binary_token(bin), "plugin '{plugin}': setup binary '{bin}' must be a bare executable name");
        setup_ensure!(seen_bins.insert(bin.to_string()), "plugin '{plugin}': duplicate requires_binaries '{bin}'");
        setup_ensure!(
            b.config_key.as_deref().is_none_or(|k| !k.trim().is_empty() && is_valid_plugin_ident(k.trim())),
            "plugin '{plugin}': binary '{bin}' invalid config_key"
        );
        setup_ensure!(
            b.min_version.as_deref().is_none_or(is_valid_semver_str),
            "plugin '{plugin}': binary '{bin}' invalid SemVer min_version"
        );
        if !b.version_args.is_empty() {
            check_direct_argv(plugin, &format!("binary '{bin}' version_args"), &b.version_args, &secret_vars)?;
        }
        setup_ensure!(
            b.version_regex.as_deref().is_none_or(|s| !s.trim().is_empty())
                && b.identity_match.as_deref().is_none_or(|s| !s.trim().is_empty()),
            "plugin '{plugin}': binary '{bin}' version_regex/identity_match must not be empty"
        );
        setup_ensure!(
            b.any_of.as_deref().is_none_or(|g| g.trim() == g && is_valid_plugin_ident(g)),
            "plugin '{plugin}': binary '{bin}' invalid any_of group"
        );
        setup_ensure!(
            b.docs_url.as_deref().is_none_or(is_strict_https_url),
            "plugin '{plugin}': binary '{bin}' docs_url must be https://"
        );
        let has_manual = b.manual_uninstall_instructions.as_deref().is_some_and(|s| !s.trim().is_empty());
        for (os, inst) in b.install.iter_all() {
            let inst_ids = validate_recipe_list(plugin, bin, "install", os, inst, &secret_vars)?;
            let uninst_ids = validate_recipe_list(plugin, bin, "uninstall", os, b.uninstall.for_os(os), &secret_vars)?;
            if !has_manual {
                if let Some(m) = inst_ids.difference(&uninst_ids).next() {
                    return Err(format!(
                        "plugin '{plugin}': binary '{bin}' install.{os} recipe '{m}' requires matching uninstall.{os} recipe or manual_uninstall_instructions"
                    ));
                }
            }
        }
    }

    if let Some(auth) = &setup.auth {
        setup_ensure!(
            auth.probe_rpc.is_none() || auth.probe_cmd.is_empty(),
            "plugin '{plugin}': setup.auth cannot set both probe_rpc and probe_cmd"
        );
        setup_ensure!(
            auth.probe_rpc.as_deref().is_none_or(|r| {
                r.trim() == r && (1..=128).contains(&r.len()) && !r.bytes().any(|b| b <= 0x20 || b == 0x7f)
            }),
            "plugin '{plugin}': setup.auth invalid probe_rpc"
        );
        setup_ensure!(
            auth.probe_rpc.is_some() || !auth.probe_cmd.is_empty() || !auth.login_cmd.is_empty(),
            "plugin '{plugin}': setup.auth must declare probe_rpc, probe_cmd, or login_cmd"
        );
        for (lbl, argv) in [
            ("setup.auth.probe_cmd", &auth.probe_cmd),
            ("setup.auth.login_cmd", &auth.login_cmd),
            ("setup.auth.device_login_cmd", &auth.device_login_cmd),
            ("setup.auth.logout_cmd", &auth.logout_cmd),
        ] {
            if !argv.is_empty() {
                check_direct_argv(plugin, lbl, argv, &secret_vars)?;
            }
        }
        setup_ensure!(
            auth.ok_json_path.as_deref().is_none_or(|p| !p.trim().is_empty()),
            "plugin '{plugin}': setup.auth.ok_json_path must not be empty"
        );
        setup_ensure!(
            !(auth.ok_json_path.is_some() && auth.probe_format == Some(super::manifest::SetupAuthProbeFormat::ExitCode)),
            "plugin '{plugin}': setup.auth.ok_json_path requires probe_format = \"json\""
        );
        setup_ensure!(
            auth.docs_url.as_deref().is_none_or(is_strict_https_url),
            "plugin '{plugin}': setup.auth.docs_url must be https://"
        );
        let mut sat_seen = BTreeSet::new();
        for sk in &auth.satisfies_secrets {
            setup_ensure!(
                seen_keys.contains(sk.as_str()) && sat_seen.insert(sk.as_str()),
                "plugin '{plugin}': setup.auth.satisfies_secrets undeclared or duplicate secret '{sk}'"
            );
        }
        let check_provider_home = |loc: &str,
                                   home: Option<&str>,
                                   home_env: Option<&str>|
         -> Result<(), String> {
            if let Some(h) = home {
                setup_ensure!(
                    is_valid_provider_home_name(h),
                    "plugin '{plugin}': {loc}.provider_home '{h}' must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"
                );
            }
            if let Some(ev) = home_env {
                setup_ensure!(
                    home.is_some(),
                    "plugin '{plugin}': {loc}.provider_home_env requires provider_home"
                );
                setup_ensure!(
                    ok_env(ev)
                        && !secret_vars.contains(ev)
                        && !ev.starts_with("IMP_")
                        && (ev.ends_with("_HOME") || ev.ends_with("_CONFIG_DIR"))
                        && !matches!(
                            ev,
                            "CARGO_HOME"
                                | "RUSTUP_HOME"
                                | "JAVA_HOME"
                                | "PYTHON_HOME"
                                | "GIT_CONFIG_DIR"
                                | "SSH_HOME"
                        ),
                    "plugin '{plugin}': {loc}.provider_home_env '{ev}' is invalid or forbidden"
                );
            }
            Ok(())
        };
        check_provider_home(
            "setup.auth",
            auth.provider_home.as_deref(),
            auth.provider_home_env.as_deref(),
        )?;
        for (preset_id, preset) in &auth.presets {
            setup_ensure!(
                is_valid_provider_home_name(preset_id),
                "plugin '{plugin}': setup.auth.presets invalid preset id '{preset_id}'"
            );
            setup_ensure!(
                !preset.login_cmd.is_empty() || !preset.device_login_cmd.is_empty(),
                "plugin '{plugin}': setup.auth.presets.{preset_id} must declare login_cmd or device_login_cmd"
            );
            if !preset.login_cmd.is_empty() {
                let lbl = format!("setup.auth.presets.{preset_id}.login_cmd");
                check_direct_argv(plugin, &lbl, &preset.login_cmd, &secret_vars)?;
            }
            if !preset.device_login_cmd.is_empty() {
                let lbl = format!("setup.auth.presets.{preset_id}.device_login_cmd");
                check_direct_argv(plugin, &lbl, &preset.device_login_cmd, &secret_vars)?;
            }
            let loc = format!("setup.auth.presets.{preset_id}");
            check_provider_home(
                &loc,
                preset.provider_home.as_deref(),
                preset.provider_home_env.as_deref(),
            )?;
        }
    }
    Ok(())
}

/// Returns `true` when `name` is a safe single-segment `provider-homes/<name>` or auth preset
/// identifier (`^[a-z0-9][a-z0-9_-]{0,63}$`).
pub fn is_valid_provider_home_name(name: &str) -> bool {
    let b = name.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

//! `imp plugin` subcommands (`add`, `remove`, `update`, `list`, `sync`, `init`, `test`, `schema`).

mod lifecycle;
mod scaffold;

use super::plugin_toml::read_config_plugin_entries;
use super::{OutputFormat, PluginCommand};
use impromptu_core::config::{default_config_path, resolve_path};
use impromptu_core::plugin::{validate_and_load_plugin_path, Capability, PluginManifest, PluginSpec};
use impromptu_turn::plugin::protocol_schema;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Returns `$XDG_DATA_HOME/impromptu/plugins` (defaulting to `~/.local/share/impromptu/plugins`).
pub fn plugins_data_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("impromptu").join("plugins")
}

/// Returns explicit `--config` when given, otherwise `$XDG_CONFIG_HOME/impromptu/config.toml`.
pub fn target_config_path(explicit: Option<&Path>) -> PathBuf {
    explicit.map(Path::to_path_buf).unwrap_or_else(default_config_path)
}

pub async fn run_plugin_command(
    cmd: &PluginCommand,
    cfg: Option<&Path>,
    fmt: OutputFormat,
    extra_rpc_methods: &[impromptu_core::rpc::MethodSpec],
) -> Result<(), String> {
    match cmd {
        PluginCommand::Schema => cmd_schema(),
        PluginCommand::Add { source, name, yes } => {
            lifecycle::cmd_add(source, name.as_deref(), *yes, cfg)
        }
        PluginCommand::Remove { name } => lifecycle::cmd_remove(name, cfg),
        PluginCommand::Update { name } => lifecycle::cmd_update(name.as_deref(), cfg),
        PluginCommand::List { json } => lifecycle::cmd_list(cfg, *json || fmt == OutputFormat::Json),
        PluginCommand::Status { target, json } => super::secret::cmd_plugin_status(
            target.as_deref(),
            cfg,
            *json || fmt == OutputFormat::Json,
        ),
        PluginCommand::Setup(args) => super::secret::cmd_plugin_setup(args, cfg, fmt).await,
        PluginCommand::Sync { yes } => lifecycle::cmd_sync(cfg, *yes),
        PluginCommand::Init { name, dir } => scaffold::cmd_init(name, dir.as_deref()),
        PluginCommand::Test { target, tool, args } => {
            scaffold::cmd_test(target, tool, args, cfg).await
        }
        PluginCommand::Check { target, all, live, strict, scope, json } => {
            super::plugin_check::cmd_check(
                super::plugin_check::CheckOpts {
                    target: target.as_deref(),
                    all: *all,
                    live: *live,
                    strict: *strict,
                    scope: scope.as_str(),
                    json_out: *json || fmt == OutputFormat::Json,
                    cfg,
                },
            )
            .await
        }
        PluginCommand::Enable { name, scope, with_connected, yes, dry_run, json } => {
            super::plugin_check::cmd_toggle_group(super::plugin_check::ToggleGroupOpts {
                name,
                enabled: true,
                scope: scope.as_deref(),
                with_connected: *with_connected,
                yes: *yes,
                dry_run: *dry_run,
                json_out: *json || fmt == OutputFormat::Json,
                cfg,
            })
        }
        PluginCommand::Disable { name, scope, with_connected, yes, dry_run, json } => {
            super::plugin_check::cmd_toggle_group(super::plugin_check::ToggleGroupOpts {
                name,
                enabled: false,
                scope: scope.as_deref(),
                with_connected: *with_connected,
                yes: *yes,
                dry_run: *dry_run,
                json_out: *json || fmt == OutputFormat::Json,
                cfg,
            })
        }
        PluginCommand::SyncManifest { target, all } => {
            super::plugin_check::cmd_sync_manifest(target.as_deref(), *all, cfg).await
        }
        PluginCommand::Share { target, out, session, store, config_snippet, json } => {
            super::plugin_share::cmd_share(super::plugin_share::ShareBundleOpts {
                target: target.as_deref(),
                out: out.as_deref(),
                session: session.as_deref(),
                store: store.as_deref(),
                config_snippet: *config_snippet,
                cfg,
                json: *json || fmt == OutputFormat::Json,
            })
        }
        PluginCommand::Registry { command } => {
            super::plugin_registry::run_registry_command(command, cfg, fmt)
        }
        PluginCommand::Compat {
            target,
            all,
            registry,
            fetch,
            live,
            baseline_schema,
            emit_patch,
            apply,
            emit_issues,
            json,
        } => {
            let args = super::plugin_compat::CompatArgs {
                target: target.clone(),
                all: *all,
                registry: registry.clone(),
                fetch: *fetch,
                live: *live,
                baseline_schema: baseline_schema.clone(),
                emit_patch: emit_patch.clone(),
                apply: *apply,
                emit_issues: emit_issues.clone(),
                json_out: *json || fmt == OutputFormat::Json,
            };
            super::plugin_compat::cmd_compat(&args, cfg, extra_rpc_methods).await
        }
    }
}

fn cmd_schema() -> Result<(), String> {
    let s = serde_json::to_string_pretty(&protocol_schema()).map_err(|e| e.to_string())?;
    println!("{s}");
    Ok(())
}

#[derive(Debug, Default)]
pub(super) struct DerivedCapabilities {
    pub allow: Vec<String>,
    pub emit_allow: Vec<String>,
    pub tables_allow: Vec<String>,
    pub models: Vec<String>,
}

pub(super) fn derive_capabilities_from_manifest(manifest: &PluginManifest) -> DerivedCapabilities {
    let mut allow = BTreeSet::new();
    if !manifest.tools.is_empty() {
        allow.insert(Capability::Tools.as_str().to_string());
    }
    for cb in manifest.callbacks.iter().chain(manifest.events.iter()) {
        allow.insert(cb.mode.required_capability().as_str().to_string());
    }
    if !manifest.emits.is_empty() {
        allow.insert(Capability::EventsEmit.as_str().to_string());
    }
    if !manifest.skills.is_empty() {
        allow.insert(Capability::Skills.as_str().to_string());
    }
    if !manifest.widgets.is_empty() {
        allow.insert(Capability::Widgets.as_str().to_string());
    }
    if !manifest.layouts.is_empty() {
        allow.insert(Capability::Layouts.as_str().to_string());
    }
    if !manifest.themes.is_empty() {
        allow.insert(Capability::Themes.as_str().to_string());
    }
    if !manifest.tables.is_empty() {
        allow.insert(Capability::Tables.as_str().to_string());
    }
    if !manifest.models.is_empty() {
        allow.insert(Capability::Models.as_str().to_string());
    }
    let emit_allow: Vec<String> = manifest
        .emits
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let tables_allow: Vec<String> = manifest
        .tables
        .iter()
        .map(|t| match t {
            impromptu_core::plugin::TableItem::Access(a) => a.name.clone(),
            impromptu_core::plugin::TableItem::Decl(d) => d.name.clone(),
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let models = manifest.models.iter().map(|m| m.name.clone()).collect();
    DerivedCapabilities { allow: allow.into_iter().collect(), emit_allow, tables_allow, models }
}

pub(super) fn derive_capabilities(spec: &PluginSpec, manifest: &PluginManifest) -> DerivedCapabilities {
    let mut base = derive_capabilities_from_manifest(manifest);
    let mut allow: BTreeSet<String> = base.allow.into_iter().collect();
    if !spec.tools.is_empty() {
        allow.insert(Capability::Tools.as_str().to_string());
    }
    for cb in &spec.callbacks {
        allow.insert(cb.mode.required_capability().as_str().to_string());
    }
    if !spec.skill_paths.is_empty() || !spec.skills.is_empty() {
        allow.insert(Capability::Skills.as_str().to_string());
    }
    if !spec.widgets.is_empty() {
        allow.insert(Capability::Widgets.as_str().to_string());
    }
    if !spec.layouts.is_empty() {
        allow.insert(Capability::Layouts.as_str().to_string());
    }
    if !spec.themes.is_empty() {
        allow.insert(Capability::Themes.as_str().to_string());
    }
    if !spec.tables.is_empty() || !spec.table_access.is_empty() {
        allow.insert(Capability::Tables.as_str().to_string());
    }
    base.allow = allow.into_iter().collect();
    let mut tables: BTreeSet<String> = base.tables_allow.into_iter().collect();
    for t in &spec.tables {
        tables.insert(t.name.clone());
    }
    for t in &spec.table_access {
        tables.insert(t.name.clone());
    }
    base.tables_allow = tables.into_iter().collect();
    base
}

pub(super) fn render_capabilities_table(caps: &DerivedCapabilities) -> toml_edit::Table {
    use super::plugin_toml::str_array;
    let mut cap_tbl = toml_edit::Table::new();
    cap_tbl.set_implicit(false);
    cap_tbl.insert(
        "allow",
        toml_edit::Item::Value(toml_edit::Value::Array(str_array(&caps.allow))),
    );
    if !caps.emit_allow.is_empty() {
        cap_tbl.insert(
            "emit_allow",
            toml_edit::Item::Value(toml_edit::Value::Array(str_array(&caps.emit_allow))),
        );
    }
    if !caps.tables_allow.is_empty() {
        cap_tbl.insert(
            "tables_allow",
            toml_edit::Item::Value(toml_edit::Value::Array(str_array(&caps.tables_allow))),
        );
    }
    cap_tbl
}

fn print_capability_summary(
    name: &str,
    spec: &PluginSpec,
    caps: &DerivedCapabilities,
    source: &str,
    rev: Option<&str>,
) {
    let ver = spec.version.as_deref().unwrap_or("0.0.0");
    let rev_s = rev.map(|r| format!(" @ {}", &r[..r.len().min(12)])).unwrap_or_default();
    let cmd_s = if spec.cmd.is_empty() { "(asset-only)".into() } else { spec.cmd.join(" ") };
    let join_or_none = |items: &[String]| {
        if items.is_empty() { "none".to_string() } else { items.join(", ") }
    };
    let tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let events: Vec<String> = spec
        .callbacks
        .iter()
        .map(|c| format!("{} ({})", c.pattern, c.mode.required_capability().as_str()))
        .collect();
    let widgets: Vec<String> = spec.widgets.iter().map(|w| w.kind.clone()).collect();
    let layouts: Vec<String> = spec.layouts.iter().map(|l| l.name.clone()).collect();

    println!("Plugin: {name} v{ver}");
    println!("Source: {source}{rev_s}");
    println!("Command: {cmd_s}");
    println!("Requested capabilities: {}", join_or_none(&caps.allow));
    println!("  tools:   {}", join_or_none(&tools));
    println!("  events:  {}", join_or_none(&events));
    println!("  emits:   {}", join_or_none(&caps.emit_allow));
    println!("  tables:  {}", join_or_none(&caps.tables_allow));
    println!("  widgets: {}", join_or_none(&widgets));
    println!("  layouts: {}", join_or_none(&layouts));
    println!("  models:  {}", join_or_none(&caps.models));
    println!("  skills:  {}", spec.skill_paths.len() + spec.skills.len());
}

pub(super) fn confirm_plugin_install(
    name: &str,
    spec: &PluginSpec,
    caps: &DerivedCapabilities,
    source: &str,
    rev: Option<&str>,
    cfg_path: &Path,
    yes: bool,
) -> Result<(), String> {
    print_capability_summary(name, spec, caps, source, rev);
    if yes {
        return Ok(());
    }
    print!("Enable plugin '{name}' in {}? [y/N]: ", cfg_path.display());
    std::io::stdout().flush().map_err(|e| format!("stdout flush failed: {e}"))?;
    let mut line = String::new();
    let n = std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| format!("failed to read confirmation from stdin: {e}"))?;
    let ans = line.trim();
    if n > 0 && (ans.eq_ignore_ascii_case("y") || ans.eq_ignore_ascii_case("yes")) {
        Ok(())
    } else {
        Err(format!("installation of plugin '{name}' cancelled (pass --yes to skip prompt)"))
    }
}

pub(super) fn collect_installed_dirs(data_dir: &Path) -> Result<BTreeMap<String, PathBuf>, String> {
    let mut out = BTreeMap::new();
    let entries = match std::fs::read_dir(data_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("failed to read {}: {e}", data_dir.display())),
    };
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        out.insert(name, ent.path());
    }
    Ok(out)
}

pub(super) fn resolve_test_plugin_spec(target: &str, cfg: Option<&Path>) -> Result<PluginSpec, String> {
    if let Some(p) = resolve_path(target) {
        if p.exists() {
            return validate_and_load_plugin_path(&p.to_string_lossy(), None);
        }
    }
    let by_data = plugins_data_dir().join(target);
    if by_data.exists() {
        return validate_and_load_plugin_path(&by_data.to_string_lossy(), None);
    }
    let cfg_path = target_config_path(cfg);
    let (paths, _) = read_config_plugin_entries(Some(&cfg_path))?;
    let cfg_dir = cfg_path.parent();
    for raw in paths {
        let Some(mut p) = resolve_path(&raw) else { continue };
        if p.is_relative() {
            if let Some(d) = cfg_dir {
                p = d.join(p);
            }
        }
        if let Ok(spec) = validate_and_load_plugin_path(&p.to_string_lossy(), None) {
            if spec.name == target {
                return Ok(spec);
            }
        }
    }
    Err(format!("plugin '{target}' not found (pass a local directory or installed plugin name)"))
}

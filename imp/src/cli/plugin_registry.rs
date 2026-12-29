//! External `registry.toml` manifest schema, validation, and `imp plugin registry` CLI.

use super::plugin::target_config_path;
use super::plugin_git::{classify_plugin_source, PluginSourceKind};
use super::plugin_toml::str_array;
use super::{OutputFormat, RegistryCommand};
use crate::runtime::{resolve_path, write_file_atomic};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{validate_plugin_name, validate_rpc_version, CORE_PLUGIN_RPC_VERSION};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

pub const REGISTRY_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    REGISTRY_SCHEMA_VERSION
}

fn default_rpc_version() -> u32 {
    CORE_PLUGIN_RPC_VERSION
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginRegistry {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub plugins: Vec<PluginRegistryEntry>,
}

impl Default for PluginRegistry {
    fn default() -> Self {
        Self { schema_version: REGISTRY_SCHEMA_VERSION, plugins: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginRegistryEntry {
    pub name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    #[serde(default = "default_rpc_version")]
    pub rpc_version: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contracts: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub maintainers: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issue_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

pub fn resolve_registry_path(explicit: Option<&Path>, cfg: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    if let Ok(cwd) = std::env::current_dir() {
        let workspace_reg = cwd.join("packages").join("registry.toml");
        if workspace_reg.is_file() {
            return workspace_reg;
        }
    }
    target_config_path(cfg).with_file_name("registry.toml")
}

fn validate_subdir(plugin: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(format!("plugin '{plugin}': subdir must not be empty"));
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(format!("plugin '{plugin}': subdir '{trimmed}' must be relative"));
    }
    for comp in p.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            _ => {
                return Err(format!(
                    "plugin '{plugin}': subdir '{trimmed}' must not contain parent or root components"
                ));
            }
        }
    }
    Ok(trimmed.to_string())
}

fn validate_issue_target(plugin: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!("plugin '{plugin}': issue_target '{raw}' must not contain whitespace or control chars"));
    }
    if let Some(slug) = trimmed.strip_prefix("github:") {
        let Some((owner, repo)) = slug.split_once('/') else {
            return Err(format!(
                "plugin '{plugin}': invalid github issue_target '{trimmed}' (expected github:owner/repo)"
            ));
        };
        if owner.is_empty() || repo.is_empty() || repo.contains('/') {
            return Err(format!(
                "plugin '{plugin}': invalid github issue_target '{trimmed}' (expected github:owner/repo)"
            ));
        }
        return Ok(trimmed.to_string());
    }
    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("mailto:")
    {
        return Ok(trimmed.to_string());
    }
    Err(format!(
        "plugin '{plugin}': unsupported issue_target '{trimmed}' (expected github:owner/repo, https://..., http://..., or mailto:...)"
    ))
}

pub fn resolve_entry_source(
    source: &str,
    base_dir: Option<&Path>,
) -> Result<PluginSourceKind, String> {
    match classify_plugin_source(source) {
        Ok(kind) => Ok(kind),
        Err(err) => {
            if let (Some(base), Some(rel)) = (base_dir, resolve_path(source)) {
                if rel.is_relative() {
                    let joined = base.join(rel);
                    if joined.exists() {
                        return classify_plugin_source(&joined.to_string_lossy());
                    }
                }
            }
            Err(err)
        }
    }
}

pub fn validate_registry_entry(
    entry: &PluginRegistryEntry,
    base_dir: Option<&Path>,
) -> Result<(), String> {
    let name = validate_plugin_name(&entry.name)?;
    resolve_entry_source(&entry.source, base_dir)
        .map_err(|e| format!("plugin '{name}': {e}"))?;
    if let Some(sub) = entry.subdir.as_deref() {
        validate_subdir(&name, sub)?;
    }
    if let Some(r) = entry.git_ref.as_deref() {
        let rt = r.trim();
        if rt.is_empty() || rt.starts_with('-') || rt.chars().any(char::is_whitespace) {
            return Err(format!("plugin '{name}': invalid git ref '{r}'"));
        }
    }
    validate_rpc_version(&name, entry.rpc_version)?;
    for (contract, ver) in &entry.contracts {
        if contract.trim().is_empty() {
            return Err(format!("plugin '{name}': contract key must not be empty"));
        }
        if *ver != CORE_PLUGIN_RPC_VERSION {
            return Err(format!(
                "plugin '{name}' contract '{contract}' targets rpc_version={ver}, but host provides rpc_version={CORE_PLUGIN_RPC_VERSION}"
            ));
        }
    }
    if let Some(target) = entry.issue_target.as_deref() {
        validate_issue_target(&name, target)?;
    }
    Ok(())
}

pub fn validate_registry(reg: &PluginRegistry, base_dir: Option<&Path>) -> Result<(), String> {
    if reg.schema_version != REGISTRY_SCHEMA_VERSION {
        return Err(format!(
            "unsupported registry schema_version={} (expected {REGISTRY_SCHEMA_VERSION})",
            reg.schema_version
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in &reg.plugins {
        validate_registry_entry(entry, base_dir)?;
        let norm = entry.name.trim().to_string();
        if !seen.insert(norm.clone()) {
            return Err(format!("duplicate plugin '{norm}' in registry"));
        }
    }
    Ok(())
}

pub fn load_and_validate_registry(path: &Path) -> Result<PluginRegistry, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read registry {}: {e}", path.display()))?;
    let reg: PluginRegistry = parse_toml_str(&raw)
        .map_err(|e| format!("invalid registry {}: {e}", path.display()))?;
    validate_registry(&reg, path.parent())?;
    Ok(reg)
}

fn read_registry_doc(path: &Path) -> Result<DocumentMut, String> {
    match std::fs::read_to_string(path) {
        Ok(raw) => raw
            .parse::<DocumentMut>()
            .map_err(|e| format!("invalid TOML in {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut doc = DocumentMut::new();
            doc.insert("schema_version", toml_edit::value(i64::from(REGISTRY_SCHEMA_VERSION)));
            Ok(doc)
        }
        Err(e) => Err(format!("failed to read {}: {e}", path.display())),
    }
}

fn entry_to_toml_table(entry: &PluginRegistryEntry) -> Table {
    let mut tbl = Table::new();
    tbl.set_implicit(false);
    tbl.insert("name", toml_edit::value(entry.name.as_str()));
    tbl.insert("source", toml_edit::value(entry.source.as_str()));
    if let Some(sub) = entry.subdir.as_deref() {
        tbl.insert("subdir", toml_edit::value(sub));
    }
    if let Some(r) = entry.git_ref.as_deref() {
        tbl.insert("ref", toml_edit::value(r));
    }
    tbl.insert("rpc_version", toml_edit::value(i64::from(entry.rpc_version)));
    if !entry.maintainers.is_empty() {
        tbl.insert("maintainers", Item::Value(TomlValue::Array(str_array(&entry.maintainers))));
    }
    if let Some(target) = entry.issue_target.as_deref() {
        tbl.insert("issue_target", toml_edit::value(target));
    }
    if let Some(desc) = entry.description.as_deref() {
        tbl.insert("description", toml_edit::value(desc));
    }
    if !entry.contracts.is_empty() {
        let mut ct = InlineTable::new();
        for (k, v) in &entry.contracts {
            ct.insert(k.as_str(), TomlValue::from(i64::from(*v)));
        }
        tbl.insert("contracts", Item::Value(TomlValue::InlineTable(ct)));
    }
    tbl
}

fn write_registry_doc(path: &Path, doc: &DocumentMut) -> Result<(), String> {
    let mut rendered = doc.to_string();
    if !rendered.is_empty() && !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    let _: PluginRegistry = parse_toml_str(&rendered)
        .map_err(|e| format!("internal error validating rendered registry: {e}"))?;
    write_file_atomic(path, rendered.as_bytes())
}

pub fn upsert_registry_entry(
    path: &Path,
    entry: &PluginRegistryEntry,
) -> Result<bool, String> {
    validate_registry_entry(entry, path.parent())?;
    let mut doc = read_registry_doc(path)?;
    if !doc.contains_key("schema_version") {
        doc.insert("schema_version", toml_edit::value(i64::from(REGISTRY_SCHEMA_VERSION)));
    }

    let mut next = ArrayOfTables::new();
    let mut replaced = false;
    if let Some(existing) = doc.get("plugins").and_then(Item::as_array_of_tables) {
        for tbl in existing.iter() {
            if tbl.get("name").and_then(Item::as_str) == Some(entry.name.as_str()) {
                next.push(entry_to_toml_table(entry));
                replaced = true;
            } else {
                next.push(tbl.clone());
            }
        }
    }
    if !replaced {
        next.push(entry_to_toml_table(entry));
    }
    doc.insert("plugins", Item::ArrayOfTables(next));
    write_registry_doc(path, &doc)?;
    Ok(replaced)
}

pub fn remove_registry_entry(path: &Path, name: &str) -> Result<bool, String> {
    if !path.is_file() {
        return Err(format!("registry file not found: {}", path.display()));
    }
    let mut doc = read_registry_doc(path)?;
    let mut next = ArrayOfTables::new();
    let mut removed = false;
    if let Some(existing) = doc.get("plugins").and_then(Item::as_array_of_tables) {
        for tbl in existing.iter() {
            if tbl.get("name").and_then(Item::as_str) == Some(name) {
                removed = true;
            } else {
                next.push(tbl.clone());
            }
        }
    }
    if !removed {
        return Ok(false);
    }
    if next.is_empty() {
        doc.insert("plugins", Item::Value(TomlValue::Array(Array::new())));
    } else {
        doc.insert("plugins", Item::ArrayOfTables(next));
    }
    write_registry_doc(path, &doc)?;
    Ok(true)
}

fn parse_contracts_arg(items: &[String]) -> Result<BTreeMap<String, u32>, String> {
    let mut out = BTreeMap::new();
    for raw in items {
        let (k, v) = raw.split_once('=').ok_or_else(|| {
            format!("invalid --contract '{raw}' (expected <name>=<version>, e.g. tools=1)")
        })?;
        let ver: u32 = v
            .trim()
            .parse()
            .map_err(|e| format!("invalid version in --contract '{raw}': {e}"))?;
        out.insert(k.trim().to_string(), ver);
    }
    Ok(out)
}

fn cmd_registry_list(path: &Path, as_json: bool) -> Result<(), String> {
    let reg = if path.is_file() { load_and_validate_registry(path)? } else { PluginRegistry::default() };
    if as_json {
        return super::style::print_json(&reg);
    }
    let t = super::style::Theme::stdout();
    if reg.plugins.is_empty() {
        println!("{}", t.dim(&format!("No external plugins registered in {}.", path.display())));
        return Ok(());
    }
    for e in &reg.plugins {
        let ref_s = e.git_ref.as_deref().map(|r| format!(" @{r}")).unwrap_or_default();
        let issue_s = e.issue_target.as_deref().map(|i| format!(" (issues: {i})")).unwrap_or_default();
        println!(
            "{} {} {} {}{}{}",
            t.bold(&e.name),
            t.dim(&format!("[rpc_v{}]", e.rpc_version)),
            t.dim(t.glyphs().dash),
            t.accent(&e.source),
            t.dim(&ref_s),
            t.dim(&issue_s)
        );
    }
    Ok(())
}

pub fn run_registry_command(
    cmd: &RegistryCommand,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    match cmd {
        RegistryCommand::Add {
            name,
            source,
            subdir,
            git_ref,
            rpc_version,
            contracts,
            maintainers,
            issue_target,
            description,
            registry,
        } => {
            let path = resolve_registry_path(registry.as_deref(), cfg);
            let trim_opt = |o: &Option<String>| {
                o.as_deref().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
            };
            let entry = PluginRegistryEntry {
                name: validate_plugin_name(name)?,
                source: source.trim().to_string(),
                subdir: trim_opt(subdir),
                git_ref: trim_opt(git_ref),
                rpc_version: rpc_version.unwrap_or(CORE_PLUGIN_RPC_VERSION),
                contracts: parse_contracts_arg(contracts)?,
                maintainers: maintainers.iter().map(|m| m.trim().to_string()).filter(|m| !m.is_empty()).collect(),
                issue_target: trim_opt(issue_target),
                description: trim_opt(description),
            };
            let replaced = upsert_registry_entry(&path, &entry)?;
            let action = if replaced { "Updated" } else { "Registered" };
            println!("{action} external plugin '{}' in {}", entry.name, path.display());
            Ok(())
        }
        RegistryCommand::Remove { name, registry } => {
            let path = resolve_registry_path(registry.as_deref(), cfg);
            if remove_registry_entry(&path, name)? {
                println!("Removed external plugin '{name}' from {}", path.display());
                Ok(())
            } else {
                Err(format!("plugin '{name}' is not registered in {}", path.display()))
            }
        }
        RegistryCommand::List { json, registry } => {
            cmd_registry_list(&resolve_registry_path(registry.as_deref(), cfg), *json || fmt == OutputFormat::Json)
        }
        RegistryCommand::Validate { json, registry } => {
            let path = resolve_registry_path(registry.as_deref(), cfg);
            let reg = load_and_validate_registry(&path)?;
            if *json || fmt == OutputFormat::Json {
                super::style::print_json(&json!({
                    "ok": true,
                    "registry": path.display().to_string(),
                    "schema_version": reg.schema_version,
                    "plugins": reg.plugins.len(),
                }))?;
            } else {
                let t = super::style::Theme::stdout();
                println!(
                    "{} registry {} valid (schema_version={}, {} plugin(s))",
                    t.ok(t.glyphs().ok),
                    t.accent(&path.display().to_string()),
                    reg.schema_version,
                    reg.plugins.len()
                );
            }
            Ok(())
        }
    }
}

//! CLI commands for platform-wide secure secrets and `plugin.toml [setup]` readiness:
//! - `imp secret {set, delete, list}` (hidden TTY prompt or `--stdin` ONLY — never `--value` argv!)
//! - `imp pkg status [<ID>] [--json]`
//! - `imp pkg setup <ID> [--install|--uninstall <BIN>] [--verify [--key <SECRET_KEY>]] [--recipe <ID>] [--force] [--dry-run] [--yes] [--json]`
//! - `imp doctor [--plugin <ID>] [--strict] [--json]`

use super::OutputFormat;
use super::plugin::target_config_path;
use super::plugin_toml::read_config_plugin_entries;
use clap::{Args, Subcommand};
use crate::runtime::plugin_fs::{load_spec_from_path, plugin_spec_from_manifest_toml};
use crate::runtime::resolve_path;
use impromptu_core::plugin::{
    HostContext, PluginPolicyConfig, PluginSpec, SetupSecretDecl, apply_host_config_and_groups,
    registered_builtin_plugins,
};
use impromptu_core::redact::redact_secrets;
use impromptu_services::plugin_setup::{
    DoctorSetupReport, HostRecipeExecutor, HostSetupProbe, PluginSetupReport, PluginSetupState,
    SetupInstallRequest, SetupProbe, SetupRecipeView, SetupUninstallRequest, SetupVerifyOptions,
    SetupVerifyRequest, SetupVerifyResponse, check_secret_format_hint, evaluate_plugin_setup,
    execute_setup_install, execute_setup_uninstall, execute_setup_verify, run_doctor_setup_checks,
};
use impromptu_services::secrets::{
    OneWayGate, SecretBackend, SecretInput, SecretMetadata, SecretScope, SecretStore,
    SetSecretOptions, validate_secret_key,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAX_STDIN_SECRET_BYTES: u64 = 64 * 1024;

/// `imp secret` subcommands. Intentionally excludes any `--value` / `-v` flag or value positional
/// so secrets never appear in `argv`, `/proc/<pid>/cmdline`, shell history, or `ps` output.
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum SecretCommand {
    /// Store or rotate a secret via hidden TTY prompt or `--stdin` (never via CLI argv), or grant
    /// an existing global secret to `--plugin` (`--grant`).
    Set {
        /// Secret key name (e.g. `ANTHROPIC_API_KEY`, matching `^[A-Z][A-Z0-9_]{1,63}$`).
        key: String,
        /// Scope the secret to a single plugin (recommended default when installing plugin keys).
        #[arg(long)]
        plugin: Option<String>,
        /// Store in global scope (cross-plugin access still requires an explicit `--grant`).
        #[arg(long)]
        global: bool,
        /// Record a `DoorClass::OneWay` cross-plugin grant allowing `--plugin` to read an existing
        /// global secret instead of writing a new value.
        #[arg(long)]
        grant: bool,
        /// Read the secret value from standard input (trailing CR/LF trimmed) instead of TTY prompt.
        #[arg(long)]
        stdin: bool,
        /// Confirm a `DoorClass::OneWay` cross-plugin `--grant` non-interactively.
        #[arg(short = 'y', long)]
        yes: bool,
        /// Emit machine-readable JSON metadata (never contains secret plaintext).
        #[arg(long)]
        json: bool,
    },
    /// Delete a stored secret (or revoke a plugin's cross-plugin grant) in one step.
    Delete {
        /// Secret key name (e.g. `ANTHROPIC_API_KEY`).
        key: String,
        /// Plugin scope to delete (and revoke global grant for). Omit or pass `--global` for global.
        #[arg(long)]
        plugin: Option<String>,
        /// Delete the global-scoped entry for `key`.
        #[arg(long, conflicts_with = "plugin")]
        global: bool,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
    /// List stored secret metadata (key, scope, backend, irreversible fingerprint — never values).
    List {
        /// Optional plugin filter (shows plugin-scoped and granted global entries for that plugin).
        #[arg(long)]
        plugin: Option<String>,
        /// Emit machine-readable JSON output.
        #[arg(long)]
        json: bool,
    },
}

/// Options for `imp plugin setup <target>`.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct PluginSetupCliArgs {
    /// Plugin ID (installed/configured) or path to a plugin directory / `plugin.toml`.
    pub target: String,
    /// Install a specific declared `[[setup.requires_binaries]]` binary (`DoorClass::OneWay`).
    #[arg(long, value_name = "BINARY", conflicts_with = "uninstall")]
    pub install: Option<String>,
    /// Uninstall a declared `[[setup.requires_binaries]]` binary (`DoorClass::OneWay`, receipt-checked).
    #[arg(long, value_name = "BINARY", conflicts_with = "install")]
    pub uninstall: Option<String>,
    /// Run the plugin's declared live connection/credential verification probe (never echoes secrets).
    #[arg(long, conflicts_with_all = ["install", "uninstall"])]
    pub verify: bool,
    /// Declared `[[setup.secrets]]` key name to verify (requires `--verify`; never a secret value).
    #[arg(long, value_name = "SECRET_KEY", requires = "verify")]
    pub key: Option<String>,
    /// Select a specific recipe ID (defaults to the first recipe whose prerequisite manager exists).
    #[arg(long, value_name = "RECIPE_ID")]
    pub recipe: Option<String>,
    /// Allow uninstall even when the binary was not recorded as installed by Impromptu.
    #[arg(long)]
    pub force: bool,
    /// Preview planned recipe commands without executing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Confirm explicit `DoorClass::OneWay` install/uninstall action non-interactively.
    #[arg(short = 'y', long)]
    pub yes: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

/// Options for `imp doctor`.
#[derive(Args, Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorArgs {
    /// Optional plugin ID filter.
    #[arg(long)]
    pub plugin: Option<String>,
    /// Exit non-zero when any enabled plugin with `[setup]` is not `ready` (in addition to
    /// secret-store permission/integrity errors, which always exit non-zero).
    #[arg(long)]
    pub strict: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

fn read_secret_stdin() -> Result<SecretInput, String> {
    let mut raw = Vec::new();
    let n = std::io::stdin()
        .lock()
        .take(MAX_STDIN_SECRET_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("read secret from stdin: {e}"))?;
    if n as u64 > MAX_STDIN_SECRET_BYTES {
        raw.fill(0);
        return Err(format!("secret on stdin exceeds {MAX_STDIN_SECRET_BYTES} bytes"));
    }
    let text = match String::from_utf8(raw) {
        Ok(s) => s,
        Err(err) => {
            let mut bytes = err.into_bytes();
            bytes.fill(0);
            return Err("secret on stdin is not valid UTF-8".into());
        }
    };
    let mut buf = SecretInput::new(text);
    while buf.ends_with('\n') || buf.ends_with('\r') {
        buf.pop();
    }
    Ok(buf)
}

fn read_secret_interactive_or_stdin(key: &str, plugin: Option<&str>, from_stdin: bool) -> Result<SecretInput, String> {
    let buf = if from_stdin {
        read_secret_stdin()?
    } else {
        let prompt = match plugin {
            Some(p) => format!("Enter secret {key} (for plugin '{p}'): "),
            None => format!("Enter secret {key} (global): "),
        };
        crate::repl::prompt_secret_tty(&prompt)?
    };
    if buf.trim().is_empty() {
        return Err(format!("secret '{key}' must not be empty"));
    }
    Ok(buf)
}

fn confirm_one_way_tty(prompt: &str, yes: bool, as_json: bool) -> Result<bool, String> {
    if yes {
        return Ok(true);
    }
    if as_json || !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    let mut stderr = std::io::stderr().lock();
    write!(stderr, "{prompt} [y/N]: ").map_err(|e| e.to_string())?;
    stderr.flush().map_err(|e| e.to_string())?;
    drop(stderr);
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| format!("read confirmation: {e}"))?;
    let ans = line.trim();
    Ok(ans.eq_ignore_ascii_case("y") || ans.eq_ignore_ascii_case("yes"))
}

fn backend_label(b: SecretBackend) -> &'static str {
    match b {
        SecretBackend::Keychain => "keychain",
        SecretBackend::Vault => "vault",
        SecretBackend::Environment => "env",
    }
}

fn scope_label(scope: &SecretScope) -> String {
    match scope {
        SecretScope::Global => "global".into(),
        SecretScope::Plugin(p) => format!("plugin:{p}"),
    }
}

pub fn run_secret_command(
    cmd: &SecretCommand,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let store = SecretStore::default_host();
    match cmd {
        SecretCommand::Set { key, plugin, global, grant, stdin, yes, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let key = validate_secret_key(key)?;
            let mut format_warning = None;
            let meta = if *grant {
                if *stdin || *global {
                    return Err("--grant cannot be combined with --stdin or --global".into());
                }
                let target_plugin = plugin
                    .as_deref()
                    .ok_or_else(|| "--grant requires --plugin <id>".to_string())?;
                let confirmed = confirm_one_way_tty(
                    &format!(
                        "[One-Way] Grant plugin '{target_plugin}' access to global secret '{key}'?"
                    ),
                    *yes,
                    as_json,
                )?;
                let gate = if confirmed {
                    OneWayGate::confirmed(Some("cli:human".into()))
                } else {
                    OneWayGate::unconfirmed()
                };
                store.grant_secret_to_plugin(&key, target_plugin, &gate)?
            } else {
                let value = read_secret_interactive_or_stdin(&key, plugin.as_deref(), *stdin)?;
                let decl = plugin.as_deref().and_then(|p| declared_secret_decl(cfg, p, &key));
                format_warning = decl.as_ref().and_then(|d| check_secret_format_hint(d, value.as_str()));
                let opts = match (plugin.as_deref(), *global) {
                    (Some(p), true) => {
                        let peers = decl
                            .map(|d| d.shared_with.into_iter().collect())
                            .unwrap_or_default();
                        SetSecretOptions::global(Some(p.to_string()), peers)
                    }
                    (Some(p), false) => SetSecretOptions::for_plugin(p.to_string()),
                    (None, _) => SetSecretOptions::global(None, BTreeSet::new()),
                };
                store.set_secret(&key, value.as_str(), opts)?
            };
            if as_json {
                let mut out = json!({ "ok": true, "secret": meta });
                if let Some(ref warn) = format_warning {
                    out["format_warning"] = json!(warn);
                }
                println!("{}", super::style::format_json(&out)?);
            } else {
                println!(
                    "Stored {} [{}] in {} (fp:{})",
                    meta.key,
                    scope_label(&meta.scope),
                    backend_label(meta.backend),
                    meta.fingerprint
                );
                if let Some(ref warn) = format_warning {
                    eprintln!("Note: {warn}");
                }
            }
            Ok(())
        }
        SecretCommand::Delete { key, plugin, global: _, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let key = validate_secret_key(key)?;
            let (deleted, scope_str) = if let Some(p) = plugin.as_deref() {
                let local = store.delete_secret(&key, &SecretScope::Plugin(p.to_string()))?;
                let revoked = store.revoke_plugin_grant(&key, p)?;
                (local || revoked, format!("plugin:{p}"))
            } else {
                (store.delete_secret(&key, &SecretScope::Global)?, "global".into())
            };
            if as_json {
                let out = json!({ "ok": true, "key": key, "scope": scope_str, "deleted": deleted });
                println!("{}", super::style::format_json(&out)?);
            } else if deleted {
                println!("Deleted {key} [{scope_str}].");
            } else {
                println!("No stored secret {key} [{scope_str}].");
            }
            Ok(())
        }
        SecretCommand::List { plugin, json } => {
            let as_json = *json || fmt == OutputFormat::Json;
            let mut items = store.list_secrets()?;
            if let Some(p) = plugin.as_deref() {
                items.retain(|m| match &m.scope {
                    SecretScope::Plugin(owner) => owner == p,
                    SecretScope::Global => {
                        m.owner_plugin.as_deref() == Some(p) || m.granted_plugins.contains(p)
                    }
                });
            }
            if as_json {
                println!("{}", super::style::format_json(&items)?);
                return Ok(());
            }
            render_secret_table(&items);
            Ok(())
        }
    }
}

fn render_secret_table(items: &[SecretMetadata]) {
    if items.is_empty() {
        println!("No stored secrets.");
        return;
    }
    println!("{:<28} {:<20} {:<10} {:<18} GRANTS", "KEY", "SCOPE", "BACKEND", "FINGERPRINT");
    for m in items {
        let grants = if m.granted_plugins.is_empty() {
            "-".to_string()
        } else {
            m.granted_plugins.iter().cloned().collect::<Vec<_>>().join(",")
        };
        println!(
            "{:<28} {:<20} {:<10} {:<18} {}",
            m.key,
            scope_label(&m.scope),
            backend_label(m.backend),
            m.fingerprint,
            grants
        );
    }
}

fn declared_secret_decl(cfg: Option<&Path>, plugin: &str, key: &str) -> Option<SetupSecretDecl> {
    discover_plugins_for_setup(cfg)
        .ok()
        .and_then(|list| list.into_iter().find(|(s, _)| s.name == plugin))
        .and_then(|(s, _)| s.setup)
        .and_then(|setup| setup.secrets.into_iter().find(|d| d.key == key))
}

/// Discovers config-referenced and registered builtin plugins with overlaid host
/// `[plugins.<id>]` config and enabled state applied.
pub fn discover_plugins_for_setup(cfg: Option<&Path>) -> Result<Vec<(PluginSpec, bool)>, String> {
    let cfg_path = target_config_path(cfg);
    let existing_cfg = cfg_path.exists().then_some(cfg_path.as_path());
    let (cfg_paths, cfg_entries) = read_config_plugin_entries(existing_cfg)?;
    let mut dirs: Vec<PathBuf> = Vec::new();

    let cfg_dir = cfg_path.parent();
    for raw in &cfg_paths {
        let Some(mut p) = resolve_path(raw) else { continue };
        if p.is_relative() {
            if let Some(d) = cfg_dir {
                p = d.join(p);
            }
        }
        if p.is_file() || p.join("plugin.toml").is_file() {
            dirs.push(p);
        } else if p.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                let mut sub: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|c| c.join("plugin.toml").is_file())
                    .collect();
                sub.sort();
                dirs.extend(sub);
            }
        }
    }

    let mut by_name: BTreeMap<String, (PluginSpec, bool)> = BTreeMap::new();
    let mut insert_spec = |mut spec: PluginSpec| {
        if by_name.contains_key(&spec.name) {
            return;
        }
        let manifest_default_enabled = spec.default_enabled;
        let entry_enabled = cfg_entries
            .get(&spec.name)
            .and_then(|e| e.enabled)
            .unwrap_or_else(|| spec.default_enabled.unwrap_or(true));
        if entry_enabled && spec.groups.is_empty() && spec.default_enabled == Some(false) {
            spec.default_enabled = Some(true);
        }
        let host_ctx = HostContext {
            config_path: existing_cfg.map(Path::to_path_buf),
            ..spec.host.clone()
        };
        apply_host_config_and_groups(
            std::slice::from_mut(&mut spec),
            &host_ctx,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let enabled = entry_enabled && spec.has_any_enabled_group();
        spec.default_enabled = manifest_default_enabled;
        by_name.insert(spec.name.clone(), (spec, enabled));
    };
    for dir in dirs {
        let Ok(spec) = load_spec_from_path(&dir, existing_cfg) else { continue };
        insert_spec(spec);
    }
    let default_policy = PluginPolicyConfig::default();
    for entry in registered_builtin_plugins() {
        let Some(toml) = entry.manifest_toml else { continue };
        let spec = plugin_spec_from_manifest_toml(&entry.name, toml, PathBuf::new(), &default_policy)?;
        insert_spec(spec);
    }
    Ok(by_name.into_values().collect())
}

fn resolve_target_plugin(target: &str, cfg: Option<&Path>) -> Result<(PluginSpec, bool), String> {
    let as_path = Path::new(target);
    if as_path.join("plugin.toml").is_file()
        || (as_path.is_file() && as_path.file_name().is_some_and(|n| n == "plugin.toml"))
    {
        let cfg_path = target_config_path(cfg);
        let existing_cfg = cfg_path.exists().then_some(cfg_path.as_path());
        let mut spec = load_spec_from_path(as_path, existing_cfg)?;
        let host_ctx = HostContext {
            config_path: existing_cfg.map(Path::to_path_buf),
            ..spec.host.clone()
        };
        apply_host_config_and_groups(
            std::slice::from_mut(&mut spec),
            &host_ctx,
            &BTreeMap::new(),
            &BTreeMap::new(),
        );
        let enabled = spec.has_any_enabled_group();
        return Ok((spec, enabled));
    }
    discover_plugins_for_setup(cfg)?
        .into_iter()
        .find(|(s, _)| s.name == target)
        .ok_or_else(|| format!("plugin '{target}' not found in config or installed plugins"))
}

/// `imp plugin status [<target>] [--json]`.
pub fn cmd_plugin_status(
    target: Option<&str>,
    cfg: Option<&Path>,
    as_json: bool,
) -> Result<(), String> {
    let secret_store = SecretStore::default_host();
    let probe = HostSetupProbe::default();
    let reports: Vec<PluginSetupReport> = if let Some(t) = target {
        let (spec, enabled) = resolve_target_plugin(t, cfg)?;
        vec![evaluate_plugin_setup(&spec, enabled, &secret_store, &probe)]
    } else {
        discover_plugins_for_setup(cfg)?
            .into_iter()
            .map(|(spec, enabled)| evaluate_plugin_setup(&spec, enabled, &secret_store, &probe))
            .collect()
    };

    if as_json {
        let out = json!({
            "plugins": reports,
            "secret_store": secret_store.check_health(),
        });
        return super::style::print_json(&out);
    }
    let t = super::style::Theme::stdout();
    if reports.is_empty() {
        println!("{}", t.dim("No plugins configured or installed."));
        return Ok(());
    }
    println!(
        "{}",
        t.dim(&format!("{:<22} {:<9} {:<16} SUMMARY", "PLUGIN", "ENABLED", "SETUP"))
    );
    for r in &reports {
        let en = format!("{:<9}", if r.enabled { "yes" } else { "no" });
        let en_styled = if r.enabled { t.ok(&en) } else { t.dim(&en) };
        let st_pad = format!("{:<16}", r.state.as_str());
        let (_, st_styled) = style_setup_state(t, r.state, &st_pad);
        println!(
            "{} {en_styled} {st_styled} {}",
            t.bold(&format!("{:<22}", r.plugin)),
            redact_secrets(&r.summary)
        );
        if let Some(ref next) = r.next_action {
            println!("  {} {}", t.accent("next:"), redact_secrets(next));
        }
    }
    Ok(())
}

fn format_recipe_warning(recipe: &SetupRecipeView) -> String {
    let badge = if recipe.uses_shell { " [SHELL WARNING: executes shell interpreter]" } else { "" };
    let label = recipe.label.as_deref().unwrap_or(&recipe.id);
    format!("{label} ({}){badge}\n  command: {}", recipe.id, recipe.command)
}

/// `imp plugin setup <target> [...]`.
pub async fn cmd_plugin_setup(
    args: &PluginSetupCliArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let as_json = args.json || fmt == OutputFormat::Json;
    let (spec, enabled) = resolve_target_plugin(&args.target, cfg)?;
    let secret_store = SecretStore::default_host();
    let probe = HostSetupProbe::default();
    let executor = HostRecipeExecutor;

    let recipe_ctx = CliRecipeCtx {
        spec: &spec,
        enabled,
        as_json,
        secret_store: &secret_store,
        probe: &probe,
        executor: &executor,
    };
    if let Some(ref bin) = args.install {
        return run_cli_install(&recipe_ctx, bin, args).await;
    }
    if let Some(ref bin) = args.uninstall {
        return run_cli_uninstall(&recipe_ctx, bin, args).await;
    }
    if args.verify {
        return run_cli_verify(&spec, enabled, &secret_store, args.key.as_deref(), as_json).await;
    }

    let mut report = evaluate_plugin_setup(&spec, enabled, &secret_store, &probe);
    let interactive = !as_json && !args.dry_run && std::io::stdin().is_terminal();

    if interactive && report.state == PluginSetupState::NeedsSecret {
        if let Some(missing) = report.secrets.iter().find(|s| !s.optional && !s.present) {
            if missing.grant_required {
                let ok = confirm_one_way_tty(
                    &format!(
                        "[One-Way] Grant plugin '{}' access to existing global secret '{}'?",
                        spec.name, missing.key
                    ),
                    args.yes,
                    false,
                )?;
                if ok {
                    secret_store.grant_secret_to_plugin(
                        &missing.key,
                        &spec.name,
                        &OneWayGate::confirmed(Some("cli:human".into())),
                    )?;
                    report = evaluate_plugin_setup(&spec, enabled, &secret_store, &probe);
                }
            } else {
                if let Some(ref find) = missing.find_instructions {
                    eprintln!("Find {}: {find}", missing.key);
                }
                if let Some(ref url) = missing.help_url {
                    eprintln!("Console: {url}");
                }
                if let Some(ref hint) = missing.format_hint {
                    eprintln!("Format:  {hint}");
                }
                let val = read_secret_interactive_or_stdin(&missing.key, Some(&spec.name), false)?;
                if let Some(warn) = spec
                    .setup
                    .as_ref()
                    .and_then(|s| s.secrets.iter().find(|d| d.key == missing.key))
                    .and_then(|d| check_secret_format_hint(d, val.as_str()))
                {
                    eprintln!("Note: {warn}");
                }
                secret_store.set_secret(
                    &missing.key,
                    val.as_str(),
                    SetSecretOptions::for_plugin(spec.name.clone()),
                )?;
                report = evaluate_plugin_setup(&spec, enabled, &secret_store, &probe);
            }
        }
    }

    if as_json {
        println!("{}", super::style::format_json(&report)?);
        return Ok(());
    }
    render_plugin_setup_detail(&report);
    Ok(())
}

struct CliRecipeCtx<'a> {
    spec: &'a PluginSpec,
    enabled: bool,
    as_json: bool,
    secret_store: &'a SecretStore,
    probe: &'a dyn SetupProbe,
    executor: &'a HostRecipeExecutor,
}

async fn run_cli_install(
    ctx: &CliRecipeCtx<'_>,
    bin: &str,
    args: &PluginSetupCliArgs,
) -> Result<(), String> {
    let preview = execute_setup_install(
        ctx.spec,
        &SetupInstallRequest {
            binary: bin.to_string(),
            recipe_id: args.recipe.clone(),
            gate: OneWayGate::unconfirmed(),
            dry_run: true,
        },
        ctx.secret_store,
        ctx.probe,
        ctx.executor,
    )
    .await?;
    if args.dry_run {
        return print_recipe_result(&preview, ctx.as_json);
    }
    let confirmed = confirm_one_way_tty(
        &format!(
            "[One-Way] Install '{}' for plugin '{}' via {}?\nProceed",
            bin,
            ctx.spec.name,
            format_recipe_warning(&preview.recipe)
        ),
        args.yes,
        ctx.as_json,
    )?;
    let gate = if confirmed {
        OneWayGate::confirmed(Some("cli:human".into()))
    } else {
        OneWayGate::unconfirmed()
    };
    let mut res = execute_setup_install(
        ctx.spec,
        &SetupInstallRequest {
            binary: bin.to_string(),
            recipe_id: Some(preview.recipe.id.clone()),
            gate,
            dry_run: false,
        },
        ctx.secret_store,
        ctx.probe,
        ctx.executor,
    )
    .await?;
    res.setup =
        Some(evaluate_plugin_setup(ctx.spec, ctx.enabled, ctx.secret_store, ctx.probe));
    print_recipe_result(&res, ctx.as_json)
}

async fn run_cli_uninstall(
    ctx: &CliRecipeCtx<'_>,
    bin: &str,
    args: &PluginSetupCliArgs,
) -> Result<(), String> {
    let preview = execute_setup_uninstall(
        ctx.spec,
        &SetupUninstallRequest {
            binary: bin.to_string(),
            recipe_id: args.recipe.clone(),
            gate: OneWayGate::unconfirmed(),
            force: args.force,
            dry_run: true,
        },
        ctx.secret_store,
        ctx.probe,
        ctx.executor,
    )
    .await?;
    if args.dry_run {
        return print_recipe_result(&preview, ctx.as_json);
    }
    let confirmed = confirm_one_way_tty(
        &format!(
            "[One-Way] Uninstall '{}' for plugin '{}' via {}?\nProceed",
            bin,
            ctx.spec.name,
            format_recipe_warning(&preview.recipe)
        ),
        args.yes,
        ctx.as_json,
    )?;
    let gate = if confirmed {
        OneWayGate::confirmed(Some("cli:human".into()))
    } else {
        OneWayGate::unconfirmed()
    };
    let mut res = execute_setup_uninstall(
        ctx.spec,
        &SetupUninstallRequest {
            binary: bin.to_string(),
            recipe_id: Some(preview.recipe.id.clone()),
            gate,
            force: args.force,
            dry_run: false,
        },
        ctx.secret_store,
        ctx.probe,
        ctx.executor,
    )
    .await?;
    res.setup =
        Some(evaluate_plugin_setup(ctx.spec, ctx.enabled, ctx.secret_store, ctx.probe));
    print_recipe_result(&res, ctx.as_json)
}

fn print_recipe_result(
    res: &impromptu_services::plugin_setup::RecipeActionResult,
    as_json: bool,
) -> Result<(), String> {
    if as_json {
        println!("{}", super::style::format_json(res)?);
        return Ok(());
    }
    let verb = if res.executed { "Completed" } else { "Dry-run" };
    let shell_tag = if res.recipe.uses_shell { " [SHELL]" } else { "" };
    println!(
        "{verb} {} '{}' for plugin '{}' via {}{shell_tag}: {}",
        res.action, res.binary, res.plugin, res.recipe.id, res.recipe.command
    );
    Ok(())
}

async fn run_cli_verify(
    spec: &PluginSpec,
    enabled: bool,
    secret_store: &SecretStore,
    secret_key: Option<&str>,
    as_json: bool,
) -> Result<(), String> {
    let res = execute_setup_verify(
        SetupVerifyRequest {
            spec,
            enabled,
            secret_key,
            secret_store,
            probe: Arc::new(HostSetupProbe::default()),
        },
        &SetupVerifyOptions::default(),
    )
    .await
    .map_err(|e| redact_secrets(e.message()))?;
    print_verify_result(&res, as_json)
}

fn style_setup_state(
    t: super::style::Theme,
    state: PluginSetupState,
    padded: &str,
) -> (String, String) {
    let g = t.glyphs();
    match state {
        PluginSetupState::Ready => (t.ok(g.ok), t.ok(padded)),
        PluginSetupState::Error => (t.err(g.err), t.err(padded)),
        PluginSetupState::NeedsBinary
        | PluginSetupState::Outdated
        | PluginSetupState::NeedsAuth
        | PluginSetupState::NeedsSecret => (t.warn(g.warn), t.warn(padded)),
    }
}

fn print_verify_result(res: &SetupVerifyResponse, as_json: bool) -> Result<(), String> {
    if as_json {
        println!("{}", super::style::format_json(res)?);
    } else {
        let verdict = if res.ok { "PASS" } else { "FAIL" };
        println!(
            "Verify {}: {verdict} [{}] ({} ms) — {}",
            res.plugin,
            res.status.as_str(),
            res.latency_ms,
            redact_secrets(&res.message),
        );
        for check in &res.checks {
            let mark = if check.ok { "ok" } else { "fail" };
            let target = check.secret_key.as_deref().unwrap_or("auth");
            println!(
                "  - [{mark}] {target} ({}, {} ms): {}",
                check.status.as_str(),
                check.latency_ms,
                redact_secrets(&check.message),
            );
            if let Some(ref rec) = check.recovery {
                println!("      next: {}", redact_secrets(rec));
            }
            if let Some(ref url) = check.help_url {
                if !check.ok {
                    println!("      help: {url}");
                }
            }
        }
    }
    if !res.ok {
        return Err(format!(
            "verification failed for plugin '{}' ({}): {}",
            res.plugin,
            res.status.as_str(),
            redact_secrets(&res.message),
        ));
    }
    Ok(())
}

fn render_plugin_setup_detail(r: &PluginSetupReport) {
    println!("Plugin:  {} (enabled: {})", r.plugin, if r.enabled { "yes" } else { "no" });
    println!("State:   {} ({})", r.state.as_str(), r.badge);
    println!("Summary: {}", redact_secrets(&r.summary));
    if let Some(ref ob) = r.onboarding {
        if let Some(ref docs) = ob.docs_url {
            println!("Docs:    {docs}");
        }
        if let Some(ref lv) = ob.freshness.last_verified {
            let age = ob.freshness.age_days.map_or_else(String::new, |d| format!(", {d}d old"));
            println!("Verified: {lv} ({}{age})", ob.freshness.status.as_str());
        }
        if ob.auto_detected.already_authenticated {
            let srcs: Vec<&str> = ob.auto_detected.sources.iter().map(|s| s.as_str()).collect();
            let note = if ob.auto_detected.can_override_key {
                " — key creation can be skipped; update/override anytime"
            } else {
                ""
            };
            println!("Detected: already authenticated via {}{note}", srcs.join(", "));
        }
        if !ob.steps.is_empty() {
            println!("Steps:");
            for (idx, st) in ob.steps.iter().enumerate() {
                let detail = st.detail.as_deref().map_or_else(String::new, |d| format!(" — {d}"));
                println!("  {}. [{}] {}{detail}", idx + 1, st.status.as_str(), st.title);
                println!("     {}", st.body);
                if let Some(ref url) = st.url {
                    let lbl = st.url_label.as_deref().unwrap_or("Link");
                    println!("     {lbl}: {url}");
                }
            }
        }
    }
    if !r.binaries.is_empty() {
        println!("Binaries:");
        for b in &r.binaries {
            let ver = b.detected_version.as_deref().unwrap_or("-");
            let opt = if b.optional { " (optional)" } else { "" };
            println!("  - {}{opt}: {} (version: {ver})", b.name, b.state.as_str());
            for rec in &b.install_recipes {
                let sh = if rec.uses_shell { " [SHELL]" } else { "" };
                println!("      install [{}]{sh}: {}", rec.id, rec.command);
            }
        }
    }
    if let Some(ref auth) = r.auth {
        let state = if auth.authenticated {
            "authenticated"
        } else if auth.satisfied_by_secret {
            "satisfied_by_secret"
        } else {
            "needs_auth"
        };
        println!("Auth:    {state}");
        if !auth.login_cmd.is_empty() {
            println!("  login: {}", auth.login_cmd.join(" "));
        }
    }
    if !r.secrets.is_empty() {
        println!("Secrets:");
        for s in &r.secrets {
            let st = if s.present {
                format!(
                    "configured ({}, fp:{})",
                    s.backend.map_or("unknown", backend_label),
                    s.fingerprint.as_deref().unwrap_or("-")
                )
            } else if s.satisfied_by_auth {
                "satisfied_by_auth (optional override)".into()
            } else if s.grant_required {
                "grant_required (existing global key)".into()
            } else if s.optional {
                "missing (optional)".into()
            } else {
                "missing (required)".into()
            };
            println!("  - {} -> {}: {st}", s.key, s.env_var);
            if let Some(ref url) = s.help_url {
                println!("      console: {url}");
            }
            if let Some(ref hint) = s.format_hint {
                println!("      format:  {hint}");
            }
            if let Some(ref find) = s.find_instructions {
                println!("      find:    {find}");
            }
            if let Some(ref upd) = s.update_instructions {
                println!("      update:  {upd}");
            }
        }
    }
    if let Some(ref upd) = r.onboarding.as_ref().and_then(|o| o.update_instructions.as_ref()) {
        println!("Update:  {upd}");
    }
    if let Some(ref next) = r.next_action {
        println!("Next:    {}", redact_secrets(next));
    }
}

/// Collects the secret-store and plugin `[setup]` readiness report shared by `imp doctor` and
/// `imp status --check`.
pub(crate) fn collect_doctor_report(
    plugin: Option<&str>,
    cfg: Option<&Path>,
    show_spinner: bool,
) -> Result<DoctorSetupReport, String> {
    let secret_store = SecretStore::default_host();
    let probe = HostSetupProbe::default();
    let plugins = if let Some(p) = plugin {
        vec![resolve_target_plugin(p, cfg)?]
    } else {
        discover_plugins_for_setup(cfg)?
    };
    let spinner = super::style::Spinner::start_if(
        show_spinner,
        "Checking secret store and plugin readiness...",
    );
    let report = run_doctor_setup_checks(&plugins, &secret_store, &probe);
    spinner.finish_clear();
    Ok(report)
}

pub(crate) fn doctor_store_healthy(report: &DoctorSetupReport) -> bool {
    report.secret_store.issues.is_empty()
        && report.secret_store.vault_mode_ok
        && report.secret_store.vault_decrypt_ok
}

pub(crate) fn evaluate_doctor_report(
    report: &DoctorSetupReport,
    strict: bool,
) -> Result<(), String> {
    if !doctor_store_healthy(report) {
        return Err("secret store health check failed".into());
    }
    if strict && !report.ok {
        return Err(format!(
            "doctor found {} unready enabled plugin(s): {}",
            report.unready_enabled.len(),
            report.unready_enabled.join(", ")
        ));
    }
    Ok(())
}

/// `imp doctor [--plugin <id>] [--strict] [--json]`.
pub fn run_doctor_command(
    args: &DoctorArgs,
    cfg: Option<&Path>,
    fmt: OutputFormat,
) -> Result<(), String> {
    let as_json = args.json || fmt == OutputFormat::Json;
    let report = collect_doctor_report(args.plugin.as_deref(), cfg, !as_json)?;
    if as_json {
        super::style::print_json(&report)?;
    } else {
        print_doctor_report(&report);
    }
    evaluate_doctor_report(&report, args.strict)
}

pub(crate) fn print_doctor_report(report: &DoctorSetupReport) {
    let store_healthy = doctor_store_healthy(report);
    {
        let t = super::style::Theme::stdout();
        if t.is_human() {
            let g = t.glyphs();
            let dot = t.dim(g.dot);
            let badge = if store_healthy {
                t.ok(&format!("{} healthy", g.ok))
            } else {
                t.err(&format!("{} unhealthy", g.err))
            };
            let keychain = if report.secret_store.keychain_available {
                t.ok(&format!("{} available", g.ok))
            } else {
                t.dim(&format!("{} unavailable", g.dot))
            };
            let mode_ok = if report.secret_store.vault_mode_ok {
                t.ok(&format!("{} mode ok", g.ok))
            } else {
                t.err(&format!("{} bad mode", g.err))
            };
            let dec_ok = if report.secret_store.vault_decrypt_ok {
                t.ok(&format!("{} decrypt ok", g.ok))
            } else {
                t.err(&format!("{} decrypt failed", g.err))
            };
            let rows = [
                ("Backend", t.code(backend_label(report.secret_store.default_backend))),
                ("Keychain", keychain),
                ("Vault", format!("{mode_ok} {dot} {dec_ok}")),
                ("Stored", t.bold(&format!("{} secret(s)", report.secret_store.stored_count))),
            ];
            println!("{}", t.card("Secret store", Some(&badge), &rows));
            for issue in &report.secret_store.issues {
                println!("  {} {}", t.err(g.err), redact_secrets(issue));
            }
            if report.plugins.is_empty() {
                println!("  {} {}", t.dim(g.dot), t.dim("0 plugins with [setup] configured."));
            } else {
                println!(
                    "\n{}",
                    t.header("Plugin setup", Some(&format!("{} checked", report.plugins.len())))
                );
                let summary_max = t.columns.saturating_sub(38).max(24);
                let mut any_not_ready = false;
                for p in &report.plugins {
                    if !p.state.is_ready() {
                        any_not_ready = true;
                    }
                    let st_pad = format!("{:<14}", p.state.as_str());
                    let (mark, st_styled) = style_setup_state(t, p.state, &st_pad);
                    let summary = redact_secrets(&p.summary);
                    let fitted = if matches!(p.state, PluginSetupState::Error) {
                        summary
                    } else {
                        super::style::truncate_visible(&summary, summary_max)
                    };
                    println!(
                        "  {mark} {} {st_styled} {}",
                        t.bold(&format!("{:<16}", p.plugin)),
                        t.dim(&fitted)
                    );
                }
                if any_not_ready {
                    println!(
                        "{}",
                        t.hint_line("Run `imp pkg setup <plugin>` for full details and fix steps.")
                    );
                }
            }
        } else {
            println!(
                "Secret store: backend={} keychain={} vault_mode_ok={} vault_decrypt_ok={} stored={}",
                backend_label(report.secret_store.default_backend),
                if report.secret_store.keychain_available { "available" } else { "unavailable" },
                report.secret_store.vault_mode_ok,
                report.secret_store.vault_decrypt_ok,
                report.secret_store.stored_count,
            );
            for issue in &report.secret_store.issues {
                println!("  [issue] {}", redact_secrets(issue));
            }
            if report.plugins.is_empty() {
                println!("Plugin setup: 0 plugins with [setup] configured.");
            } else {
                println!("Plugin setup ({} checked):", report.plugins.len());
                for p in &report.plugins {
                    println!(
                        "  - {:<20} {:<14} {}",
                        p.plugin,
                        p.state.as_str(),
                        redact_secrets(&p.summary)
                    );
                }
            }
        }
    }
}

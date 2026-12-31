//! Guided bare `imp setup` flow (interactive TTY and `--non-interactive` / `--json`).
//!
//! Composes existing idempotent `setup_init`, `setup_tailscale`, `setup_service`, zero-clobber
//! `0600` `[ui]` convergence, provider readiness checks, and `imp pair` QR rendering + live wait
//! without introducing duplicate auth/QR logic or ever passing secrets in `argv`.

use crate::cli::pair::{
    collect_store_paths, create_render_and_maybe_wait_pairing, discover_host_ipv4s,
    validate_pairing_base_url, DiscoveredHostIps, PairArgs, PairHostKind, PairRenderOpts,
    DEFAULT_PAIR_TTL_SECS,
};
use crate::cli::setup::{
    print_json, read_existing_hints, setup_init, setup_service, ExistingConfigHints, InitOpts,
    ServiceOpts, SetupArgs, SetupEnv, LOOPBACK_BIND,
};
use crate::cli::setup_tailscale::{
    converge_ui_pairing_config, has_device_pair_auth_mode, normalize_ui_base_path,
    probe_local_ui_port, service_restart_hint, setup_tailscale_async, setup_tailscale_status,
    write_private_file_atomic, LocalUiProbe, TailscaleOpts, TailscaleStatusReport,
    UiConfigConvergeOpts,
};
use crate::runtime::resolve_config_path;
use crate::widgets::{PairCreateOutput, PairCreateRequest, PairScope, UiBackend};
use impromptu_core::pkg::runtime::{is_loopback_host, strip_brackets};
use impromptu_store::human_caller;
use serde::Serialize;
use std::io::{BufRead, IsTerminal, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::time::Duration;

const SERVER_START_TIMEOUT: Duration = Duration::from_secs(10);
const SERVER_START_POLL: Duration = Duration::from_millis(200);
const RESTART_REQUIRED_UI_KEYS: [&str; 6] = [
    "ui.bind",
    "ui.port",
    "ui.allow_remote",
    "ui.device_auth",
    "ui.auth_token",
    "ui.trusted_proxies",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    Configured,
    TailscaleHttps,
    LanHttp,
}

/// Phone-reachable URL candidate surfaced by bare `imp setup`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReachabilityCandidate {
    pub kind: CandidateKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lan_ip: Option<Ipv4Addr>,
    pub active: bool,
}

/// Secret-free summary of provider/package `[setup]` readiness.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProviderReadinessSummary {
    pub checked: usize,
    pub ready: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub needs_setup: Vec<String>,
}

/// Structured report emitted by bare `imp setup --json`.
#[derive(Debug, Clone, Serialize)]
pub struct SetupWizardReport {
    pub dry_run: bool,
    pub config_path: PathBuf,
    pub config_created: bool,
    pub config_updated: bool,
    pub updated_keys: Vec<String>,
    pub auth_token_generated: bool,
    pub state_dir: PathBuf,
    pub store_path: PathBuf,
    pub port: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_url: Option<String>,
    pub selected_mode: &'static str,
    pub loopback_only: bool,
    pub candidates: Vec<ReachabilityCandidate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tailscale_ips: Vec<String>,
    pub device_auth_enabled: bool,
    pub auth_configured: bool,
    pub server_running: bool,
    pub server_started: bool,
    pub restart_required: bool,
    pub providers: ProviderReadinessSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pair_withheld_reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub next_steps: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing: Option<PairCreateOutput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SetupChoice {
    Configured { url: String },
    ExplicitUrl { url: String },
    TailscaleHttps { existing_active_url: Option<String> },
    LanHttp { url: String, bind_ip: Option<String> },
    LocalOnly { url: String },
}

/// Options passed to [`run_guided_setup`].
pub(crate) struct GuidedSetupOpts<'a> {
    pub args: &'a SetupArgs,
    pub cfg: Option<&'a Path>,
    pub store: Option<&'a Path>,
    pub principal: Option<&'a str>,
    pub as_json: bool,
}

struct SpawnedServerGuard {
    child: Child,
}

impl SpawnedServerGuard {
    fn stop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Drop for SpawnedServerGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
fn collect_provider_readiness(cfg_path: &Path, state_dir: &Path) -> ProviderReadinessSummary {
    use impromptu_services::plugin_setup::{
        run_doctor_setup_checks, HostSetupProbe, PluginSetupState,
    };
    use impromptu_services::secrets::SecretStore;

    let cfg_arg = cfg_path.is_file().then_some(cfg_path);
    let Ok(plugins) = crate::cli::secret::discover_plugins_for_setup(cfg_arg) else {
        return ProviderReadinessSummary::default();
    };
    let secret_store = SecretStore::default_host_in(state_dir.to_path_buf());
    let probe = HostSetupProbe::default();
    let report = run_doctor_setup_checks(&plugins, &secret_store, &probe);
    let mut ready = 0usize;
    let mut needs_setup = Vec::new();
    for p in &report.plugins {
        if p.state == PluginSetupState::Ready {
            ready += 1;
        } else {
            needs_setup.push(p.plugin.clone());
        }
    }
    ProviderReadinessSummary {
        checked: report.plugins.len(),
        ready,
        needs_setup,
    }
}

#[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
fn collect_provider_readiness(_cfg_path: &Path, _state_dir: &Path) -> ProviderReadinessSummary {
    ProviderReadinessSummary::default()
}

struct ProviderCatalogItem {
    id: &'static str,
    label: &'static str,
    fallback_plugin: &'static str,
    cli_bin: Option<&'static str>,
    secret_keys: &'static [&'static str],
    is_generic_acp: bool,
}

const FIRST_RUN_PROVIDERS: &[ProviderCatalogItem] = &[
    ProviderCatalogItem {
        id: "claude",
        label: "Claude",
        fallback_plugin: "claude",
        cli_bin: Some("claude"),
        secret_keys: &["ANTHROPIC_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "codex",
        label: "Codex",
        fallback_plugin: "codex",
        cli_bin: Some("codex"),
        secret_keys: &["OPENAI_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "gemini",
        label: "Gemini",
        fallback_plugin: "gemini",
        cli_bin: Some("gemini"),
        secret_keys: &["GEMINI_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "grok",
        label: "Grok (xAI)",
        fallback_plugin: "grok",
        cli_bin: None,
        secret_keys: &["XAI_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "agy",
        label: "agy",
        fallback_plugin: "acp",
        cli_bin: Some("agy"),
        secret_keys: &["GEMINI_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "opencode",
        label: "OpenCode",
        fallback_plugin: "acp",
        cli_bin: Some("opencode"),
        secret_keys: &["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "muse",
        label: "Muse",
        fallback_plugin: "acp",
        cli_bin: Some("muse"),
        secret_keys: &["META_API_KEY"],
        is_generic_acp: false,
    },
    ProviderCatalogItem {
        id: "acp",
        label: "Generic ACP",
        fallback_plugin: "acp",
        cli_bin: None,
        secret_keys: &[],
        is_generic_acp: true,
    },
];

/// Secret-free snapshot of one model provider shown in the interactive first-run walkthrough.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProviderWalkthroughEntry {
    pub id: &'static str,
    pub label: &'static str,
    pub recipe_plugin: String,
    pub cli_bin: Option<&'static str>,
    pub cli_installed: bool,
    pub cli_authenticated: bool,
    pub has_install_recipe: bool,
    pub login_cmd: Vec<String>,
    pub secret_keys: Vec<String>,
    pub present_secrets: Vec<String>,
    pub enabled: bool,
    pub is_generic_acp: bool,
    pub custom_command: Option<String>,
}

impl ProviderWalkthroughEntry {
    fn status_label(&self) -> String {
        let mut parts = Vec::new();
        if self.enabled {
            parts.push("enabled".to_string());
        }
        if self.is_generic_acp {
            match self.custom_command.as_deref() {
                Some(cmd) => parts.push(format!("command: {cmd}")),
                None => parts.push("custom ACP binary (not configured)".to_string()),
            }
            return parts.join(", ");
        }
        if self.cli_installed {
            parts.push("CLI installed".to_string());
        } else if self.cli_bin.is_some() {
            parts.push("CLI not found".to_string());
        }
        if self.cli_authenticated {
            parts.push("signed in".to_string());
        }
        if !self.present_secrets.is_empty() {
            parts.push(format!("{} detected", self.present_secrets.join("/")));
        } else if !self.cli_authenticated {
            parts.push("no credentials".to_string());
        }
        parts.join(", ")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProviderMenuAction {
    Enable,
    CliLogin,
    SetSecret(String),
    InstallCli(String),
    ConfigureCustomCommand,
    Skip,
}

fn read_config_toml_opt(cfg_path: &Path) -> Option<toml::Value> {
    let raw = std::fs::read_to_string(cfg_path).ok()?;
    toml::from_str(&raw).ok()
}

/// Returns `true` when `cfg_path` already configures a default model or enables any
/// first-run provider (or cannot be parsed, so startup surfaces the parse error instead
/// of launching the walkthrough over a broken config).
#[cfg(all(
    feature = "pkg-postgres-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
))]
pub(crate) fn has_any_configured_provider(cfg_path: &Path) -> bool {
    let raw = match std::fs::read_to_string(cfg_path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return true;
    };
    if doc
        .get("models")
        .and_then(|m| m.get("default"))
        .and_then(toml::Value::as_str)
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    let Some(plugins) = doc.get("plugins").and_then(toml::Value::as_table) else {
        return false;
    };
    FIRST_RUN_PROVIDERS.iter().any(|item| {
        plugins.get(item.id).is_some_and(|tbl| {
            tbl.get("enabled").and_then(toml::Value::as_bool) == Some(true)
                || (item.is_generic_acp
                    && tbl
                        .get("command")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty()))
        })
    })
}

pub(crate) fn validate_custom_acp_command(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("custom ACP command must not be empty".to_string());
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("custom ACP command must not contain control characters".to_string());
    }
    let lower = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .unwrap_or(&lower);
    if matches!(stem, "env" | "busybox")
        || impromptu_core::plugin::validate::is_shell_wrapper_cmd(&[trimmed.to_string()])
    {
        return Err(
            "custom ACP command must be a direct executable name or path (no shell, env, or busybox wrappers)"
                .to_string(),
        );
    }
    Ok(trimmed.to_string())
}

/// Enables `[plugins.<provider_id>]` (and optionally sets `command` for Generic ACP)
/// in `cfg_path` atomically with mode `0600`, preserving existing comments and keys.
pub(crate) fn apply_provider_config(
    cfg_path: &Path,
    provider_id: &str,
    custom_command: Option<&str>,
) -> Result<(), String> {
    let validated_cmd = custom_command.map(validate_custom_acp_command).transpose()?;
    let raw = std::fs::read_to_string(cfg_path)
        .map_err(|e| format!("failed to read config {}: {e}", cfg_path.display()))?;
    let mut doc = raw
        .parse::<toml_edit::DocumentMut>()
        .map_err(|e| format!("failed to parse config {}: {e}", cfg_path.display()))?;
    if !doc.contains_key("plugins") {
        let mut tbl = toml_edit::Table::new();
        tbl.set_implicit(true);
        doc.insert("plugins", toml_edit::Item::Table(tbl));
    }
    let plugins = doc
        .get_mut("plugins")
        .and_then(toml_edit::Item::as_table_like_mut)
        .ok_or_else(|| format!("invalid [plugins] in {}: expected table", cfg_path.display()))?;
    if !plugins.contains_key(provider_id) {
        plugins.insert(provider_id, toml_edit::table());
    }
    let entry = plugins
        .get_mut(provider_id)
        .and_then(toml_edit::Item::as_table_like_mut)
        .ok_or_else(|| {
            format!(
                "invalid [plugins.{provider_id}] in {}: expected table",
                cfg_path.display()
            )
        })?;
    entry.insert("enabled", toml_edit::value(true));
    if let Some(cmd) = validated_cmd {
        entry.insert("preset", toml_edit::value("custom"));
        entry.insert("command", toml_edit::value(cmd));
        if !entry.contains_key("args") {
            entry.insert("args", toml_edit::value(toml_edit::Array::new()));
        }
    }
    write_private_file_atomic(cfg_path, doc.to_string().as_bytes())
}

fn collect_provider_walkthrough_entries(
    env: &SetupEnv,
    cfg_path: &Path,
    state_dir: &Path,
) -> Vec<ProviderWalkthroughEntry> {
    let cfg_doc = read_config_toml_opt(cfg_path);
    let plugins_tbl = cfg_doc
        .as_ref()
        .and_then(|d| d.get("plugins"))
        .and_then(toml::Value::as_table);

    #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
    let (specs, reports, stored_meta, secret_store) = {
        use impromptu_services::plugin_setup::{run_doctor_setup_checks, HostSetupProbe};
        use impromptu_services::secrets::SecretStore;

        let cfg_arg = cfg_path.is_file().then_some(cfg_path);
        let specs = match crate::cli::secret::discover_plugins_for_setup(cfg_arg) {
            Ok(v) => v,
            Err(err) => {
                eprintln!("[imp-setup] warning: could not inspect provider manifests: {err}");
                Vec::new()
            }
        };
        let secret_store = SecretStore::default_host_in(state_dir.to_path_buf());
        let probe = HostSetupProbe::default();
        let report = run_doctor_setup_checks(&specs, &secret_store, &probe);
        let meta = match secret_store.list_secrets() {
            Ok(v) => v,
            Err(err) => {
                eprintln!("[imp-setup] warning: could not inspect stored secrets: {err}");
                Vec::new()
            }
        };
        (specs, report.plugins, meta, secret_store)
    };
    #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
    let _ = state_dir;

    FIRST_RUN_PROVIDERS
        .iter()
        .map(|item| {
            let cfg_entry = plugins_tbl.and_then(|t| t.get(item.id));
            let cfg_enabled = cfg_entry
                .and_then(|e| e.get("enabled"))
                .and_then(toml::Value::as_bool)
                == Some(true);
            let custom_command = if item.is_generic_acp {
                cfg_entry
                    .and_then(|e| e.get("command"))
                    .and_then(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            } else {
                None
            };
            let mut cli_installed = item
                .cli_bin
                .is_some_and(|bin| env.find_executable(bin).is_some());
            let mut cli_authenticated = false;
            let mut has_install_recipe = false;
            let mut login_cmd = Vec::new();
            let mut recipe_plugin = item.fallback_plugin.to_string();
            let mut present_secrets = Vec::new();
            let mut enabled = cfg_enabled;

            #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
            {
                use impromptu_services::secrets::SecretScope;

                let direct_rep = reports.iter().find(|r| r.plugin == item.id);
                let fallback_rep = reports.iter().find(|r| r.plugin == item.fallback_plugin);
                let rep = direct_rep.or(fallback_rep);
                if specs.iter().any(|(s, _)| s.name == item.id) {
                    recipe_plugin = item.id.to_string();
                }
                if let Some(dr) = direct_rep {
                    enabled |= dr.enabled;
                    if !item.is_generic_acp {
                        if let Some(ref auth) = dr.auth {
                            cli_authenticated = auth.authenticated;
                            login_cmd = auth.login_cmd.clone();
                        }
                    }
                }
                #[cfg(all(
                    feature = "pkg-store",
                    feature = "pkg-store-http",
                    feature = "pkg-postgres-store",
                    feature = "pkg-services",
                    feature = "pkg-swarm",
                ))]
                if !cli_authenticated && !item.is_generic_acp {
                    if let Some((spec, _)) = specs.iter().find(|(s, _)| s.name == item.id) {
                        if matches!(
                            crate::builtins::probe_builtin_agent_runtime_auth(spec, &secret_store),
                            Some(impromptu_services::plugin_setup::AuthProbeOutcome::Authenticated {
                                ..
                            })
                        ) {
                            cli_authenticated = true;
                        }
                    }
                }
                #[cfg(not(all(
                    feature = "pkg-store",
                    feature = "pkg-store-http",
                    feature = "pkg-postgres-store",
                    feature = "pkg-services",
                    feature = "pkg-swarm",
                )))]
                let _ = &secret_store;
                if let (Some(bin), Some(r)) = (item.cli_bin, rep) {
                    if let Some(bs) = r.binaries.iter().find(|b| b.binary == bin) {
                        if bs.state == impromptu_services::plugin_setup::PluginSetupState::Error {
                            cli_installed = false;
                        } else {
                            cli_installed |= bs.resolved_path.is_some();
                        }
                        has_install_recipe = !bs.install_recipes.is_empty();
                    }
                }
                if login_cmd.is_empty() && !item.is_generic_acp {
                    if let Some((acp_spec, _)) =
                        specs.iter().find(|(s, _)| s.name == item.fallback_plugin)
                    {
                        if let Some(preset) = acp_spec
                            .setup
                            .as_ref()
                            .and_then(|s| s.auth.as_ref())
                            .and_then(|a| a.presets.get(item.id))
                        {
                            login_cmd = preset.login_cmd.clone();
                        }
                    }
                }
                let scoped = SecretScope::Plugin(item.id.to_string());
                for &key in item.secret_keys {
                    let in_report = rep
                        .is_some_and(|r| r.secrets.iter().any(|s| s.key == key && s.present));
                    let in_scoped = stored_meta
                        .iter()
                        .any(|m| m.scope == scoped && m.key == key);
                    if in_report || in_scoped {
                        present_secrets.push(key.to_string());
                    }
                }
            }
            #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
            {
                let _ = (
                    &mut cli_installed,
                    &mut cli_authenticated,
                    &mut has_install_recipe,
                    &mut login_cmd,
                    &mut recipe_plugin,
                    &mut enabled,
                );
                for &key in item.secret_keys {
                    if std::env::var(key).ok().is_some_and(|v| !v.trim().is_empty()) {
                        present_secrets.push(key.to_string());
                    }
                }
            }

            ProviderWalkthroughEntry {
                id: item.id,
                label: item.label,
                recipe_plugin,
                cli_bin: item.cli_bin,
                cli_installed,
                cli_authenticated,
                has_install_recipe,
                login_cmd,
                secret_keys: item.secret_keys.iter().map(|k| (*k).to_string()).collect(),
                present_secrets,
                enabled,
                is_generic_acp: item.is_generic_acp,
                custom_command,
            }
        })
        .collect()
}

fn is_skip_token(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "" | "s" | "skip" | "d" | "done" | "q" | "quit" | "b" | "back"
    )
}

pub(crate) fn prompt_provider_selection(
    entries: &[ProviderWalkthroughEntry],
    configured_any: bool,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<Option<usize>, String> {
    writeln!(
        writer,
        "\nModel providers (optional — configure anytime in Settings -> Model Providers):"
    )
    .map_err(|e| e.to_string())?;
    for (idx, entry) in entries.iter().enumerate() {
        writeln!(
            writer,
            "  [{}] {:<12} — {}",
            idx + 1,
            entry.label,
            entry.status_label()
        )
        .map_err(|e| e.to_string())?;
    }
    let skip_label = if configured_any {
        "Done — continue starting Impromptu"
    } else {
        "Skip for now (start Impromptu)"
    };
    writeln!(writer, "  [s] {skip_label}").map_err(|e| e.to_string())?;
    loop {
        let prompt = if configured_any {
            format!("Choose [1-{}], or Enter / 's' when done: ", entries.len())
        } else {
            format!("Choose [1-{}], or Enter / 's' to skip: ", entries.len())
        };
        write!(writer, "{prompt}").map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || is_skip_token(&line) {
            return Ok(None);
        }
        if let Ok(choice) = line.trim().parse::<usize>() {
            if let Some(idx) = choice.checked_sub(1).filter(|&i| i < entries.len()) {
                return Ok(Some(idx));
            }
        }
        writeln!(
            writer,
            "Please enter a number from 1 to {}, or 's' to skip.",
            entries.len()
        )
        .map_err(|e| e.to_string())?;
    }
}

pub(crate) fn prompt_provider_action(
    entry: &ProviderWalkthroughEntry,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<ProviderMenuAction, String> {
    let mut actions: Vec<(ProviderMenuAction, String)> = Vec::new();
    if entry.is_generic_acp {
        actions.push((
            ProviderMenuAction::ConfigureCustomCommand,
            "Set custom ACP binary path/command and enable".to_string(),
        ));
    } else {
        if !entry.enabled {
            actions.push((
                ProviderMenuAction::Enable,
                format!("Enable {} in config.toml", entry.label),
            ));
        }
        if entry.cli_installed && !entry.login_cmd.is_empty() {
            actions.push((
                ProviderMenuAction::CliLogin,
                format!("Sign in with CLI ({})", entry.login_cmd.join(" ")),
            ));
        }
        if cfg!(all(feature = "pkg-services", feature = "pkg-turn")) {
            for key in &entry.secret_keys {
                let verb = if entry.present_secrets.contains(key) {
                    "Update"
                } else {
                    "Add"
                };
                actions.push((
                    ProviderMenuAction::SetSecret(key.clone()),
                    format!("{verb} API key ({key}, hidden prompt)"),
                ));
            }
            if !entry.cli_installed && entry.has_install_recipe {
                if let Some(bin) = entry.cli_bin {
                    actions.push((
                        ProviderMenuAction::InstallCli(bin.to_string()),
                        format!("Install '{bin}' CLI (asks before running)"),
                    ));
                }
            }
        }
    }

    writeln!(writer, "\n{} — {}", entry.label, entry.status_label())
        .map_err(|e| e.to_string())?;
    for (idx, (_, label)) in actions.iter().enumerate() {
        writeln!(writer, "  [{}] {label}", idx + 1).map_err(|e| e.to_string())?;
    }
    writeln!(writer, "  [s] Skip / back").map_err(|e| e.to_string())?;
    if actions.is_empty() {
        return Ok(ProviderMenuAction::Skip);
    }
    loop {
        write!(
            writer,
            "Choose [1-{}], or Enter / 's' to skip: ",
            actions.len()
        )
        .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || is_skip_token(&line) {
            return Ok(ProviderMenuAction::Skip);
        }
        if let Ok(choice) = line.trim().parse::<usize>() {
            if let Some((action, _)) = choice.checked_sub(1).and_then(|i| actions.get(i)) {
                return Ok(action.clone());
            }
        }
        writeln!(
            writer,
            "Please enter a number from 1 to {}, or 's' to skip.",
            actions.len()
        )
        .map_err(|e| e.to_string())?;
    }
}

pub(crate) fn prompt_generic_acp_command(
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<Option<String>, String> {
    loop {
        write!(
            writer,
            "Enter custom ACP executable name or path (Enter / 's' to skip): "
        )
        .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 || is_skip_token(&line) {
            return Ok(None);
        }
        match validate_custom_acp_command(&line) {
            Ok(cmd) => return Ok(Some(cmd)),
            Err(err) => {
                writeln!(writer, "Invalid command: {err}").map_err(|e| e.to_string())?;
            }
        }
    }
}

fn run_provider_cli_login(env: &SetupEnv, login_cmd: &[String]) -> Result<(), String> {
    let Some((prog, rest)) = login_cmd.split_first() else {
        return Err("provider has no CLI login command".to_string());
    };
    let resolved = env
        .find_executable(prog)
        .unwrap_or_else(|| PathBuf::from(prog));
    let mut cmd = std::process::Command::new(&resolved);
    crate::runtime::scrub_std_child_env(&mut cmd, &[]);
    if let Some(ref home) = env.home {
        cmd.env("HOME", home);
    }
    if let Some(ref xdg) = env.xdg_config_home {
        cmd.env("XDG_CONFIG_HOME", xdg);
    }
    if let Some(ref xdg) = env.xdg_state_home {
        cmd.env("XDG_STATE_HOME", xdg);
    }
    if let Some(ref path) = env.path {
        cmd.env("PATH", path);
    }
    let status = cmd
        .args(rest)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("failed to run '{}': {e}", login_cmd.join(" ")))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("'{}' exited with {status}", login_cmd.join(" ")))
    }
}

/// Interactive TTY walkthrough over detected model providers with an explicit Skip option.
/// Individual provider errors are reported as warnings so the user is never blocked from
/// starting Impromptu.
pub(crate) async fn run_provider_walkthrough_interactive(
    env: &SetupEnv,
    cfg_path: &Path,
    state_dir: &Path,
) -> Result<bool, String> {
    let mut configured_any = false;
    loop {
        let entries = collect_provider_walkthrough_entries(env, cfg_path, state_dir);
        let picked = {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            prompt_provider_selection(&entries, configured_any, &mut reader, &mut writer)?
        };
        let Some(idx) = picked else {
            return Ok(configured_any);
        };
        let entry = &entries[idx];
        let action = {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            prompt_provider_action(entry, &mut reader, &mut writer)?
        };
        let outcome: Result<bool, String> = match action {
            ProviderMenuAction::Skip => Ok(false),
            ProviderMenuAction::Enable => {
                apply_provider_config(cfg_path, entry.id, None).map(|()| {
                    println!("[imp-setup] Enabled {} in {}.", entry.label, cfg_path.display());
                    true
                })
            }
            ProviderMenuAction::ConfigureCustomCommand => {
                let maybe_cmd = {
                    let stdin = std::io::stdin();
                    let stdout = std::io::stdout();
                    let mut reader = stdin.lock();
                    let mut writer = stdout.lock();
                    prompt_generic_acp_command(&mut reader, &mut writer)?
                };
                match maybe_cmd {
                    Some(cmd) => apply_provider_config(cfg_path, entry.id, Some(&cmd)).map(|()| {
                        println!(
                            "[imp-setup] Enabled Generic ACP ({cmd}) in {}.",
                            cfg_path.display()
                        );
                        true
                    }),
                    None => Ok(false),
                }
            }
            ProviderMenuAction::CliLogin => run_provider_cli_login(env, &entry.login_cmd)
                .and_then(|()| apply_provider_config(cfg_path, entry.id, None))
                .map(|()| {
                    println!("[imp-setup] Signed in and enabled {}.", entry.label);
                    true
                }),
            ProviderMenuAction::SetSecret(key) => {
                #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
                {
                    crate::cli::secret::run_secret_command(
                        &crate::cli::secret::SecretCommand::Set {
                            key,
                            pkg: Some(entry.id.to_string()),
                            global: false,
                            grant: false,
                            stdin: false,
                            yes: false,
                        },
                        Some(cfg_path),
                        super::OutputFormat::Text,
                    )
                    .and_then(|()| apply_provider_config(cfg_path, entry.id, None))
                    .map(|()| {
                        println!("[imp-setup] Enabled {}.", entry.label);
                        true
                    })
                }
                #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
                {
                    let _ = key;
                    Err("secret storage is unavailable in this build".to_string())
                }
            }
            ProviderMenuAction::InstallCli(bin) => {
                #[cfg(all(feature = "pkg-services", feature = "pkg-turn"))]
                {
                    crate::cli::secret::cmd_plugin_setup(
                        &crate::cli::secret::PluginSetupCliArgs {
                            target: entry.recipe_plugin.clone(),
                            install: Some(bin),
                            uninstall: None,
                            verify: false,
                            key: None,
                            recipe: None,
                            force: false,
                            dry_run: false,
                            yes: false,
                        },
                        Some(cfg_path),
                        super::OutputFormat::Text,
                    )
                    .await
                    .map(|()| true)
                }
                #[cfg(not(all(feature = "pkg-services", feature = "pkg-turn")))]
                {
                    let _ = bin;
                    Err("package setup recipes are unavailable in this build".to_string())
                }
            }
        };
        match outcome {
            Ok(changed) => configured_any |= changed,
            Err(err) => eprintln!("[imp-setup] warning: {err}"),
        }
    }
}

pub(crate) fn build_reachability_candidates(
    hints: Option<&ExistingConfigHints>,
    ts_status: Option<&TailscaleStatusReport>,
    ips: &DiscoveredHostIps,
    port: u16,
    base_path: &str,
) -> Vec<ReachabilityCandidate> {
    let mut out = Vec::new();
    if let Some(raw) = hints.and_then(|h| h.ui_public_url.as_deref()) {
        if let Ok((norm, kind)) = validate_pairing_base_url(raw) {
            if kind != PairHostKind::Loopback {
                out.push(ReachabilityCandidate {
                    kind: CandidateKind::Configured,
                    label: format!("Keep configured URL: {norm}"),
                    url: Some(norm),
                    lan_ip: None,
                    active: true,
                });
            }
        }
    }

    let ts_installed = ts_status.is_some_and(|t| t.tailscale_installed);
    if ts_installed || !ips.tailscale.is_empty() {
        let active = ts_status.is_some_and(|t| t.serve_active && t.https_url.is_some());
        let url = ts_status.and_then(|t| {
            t.https_url
                .clone()
                .or_else(|| t.dns_name.as_ref().map(|d| format!("https://{d}{base_path}")))
        });
        let label = match (&url, active) {
            (Some(u), true) => format!("Tailscale HTTPS (active, recommended): {u}"),
            (Some(u), false) => format!("Tailscale HTTPS (recommended, configures serve): {u}"),
            (None, _) => {
                "Tailscale HTTPS (recommended; runs 'imp up --tailscale')".to_string()
            }
        };
        out.push(ReachabilityCandidate {
            kind: CandidateKind::TailscaleHttps,
            url,
            label,
            lan_ip: None,
            active,
        });
    }

    for &ip in &ips.lan {
        let url = format!("http://{ip}:{port}{base_path}");
        out.push(ReachabilityCandidate {
            kind: CandidateKind::LanHttp,
            label: format!(
                "Local LAN Wi-Fi: {url} (binds {ip}, enables allow_remote + auth, native iOS QR)"
            ),
            url: Some(url),
            lan_ip: Some(ip),
            active: false,
        });
    }
    out
}

fn is_bind_loopback_or_unset(hints: Option<&ExistingConfigHints>) -> bool {
    match hints.and_then(|h| h.ui_bind.as_deref()).map(str::trim) {
        None | Some("") => true,
        Some(b) => is_loopback_host(strip_brackets(b)),
    }
}

pub(crate) fn choice_from_explicit_url(
    raw: &str,
    hints: Option<&ExistingConfigHints>,
) -> Result<SetupChoice, String> {
    let (norm, kind) = validate_pairing_base_url(raw)?;
    match kind {
        PairHostKind::Loopback => Ok(SetupChoice::LocalOnly { url: norm }),
        PairHostKind::Lan if norm.starts_with("http://") => {
            let bind_ip = if is_bind_loopback_or_unset(hints) {
                reqwest::Url::parse(&norm)
                    .ok()
                    .and_then(|u| u.host_str().map(|h| strip_brackets(h).to_string()))
                    .filter(|h| h.parse::<IpAddr>().is_ok())
            } else {
                None
            };
            Ok(SetupChoice::LanHttp { url: norm, bind_ip })
        }
        _ => Ok(SetupChoice::ExplicitUrl { url: norm }),
    }
}

pub(crate) fn select_non_interactive_choice(
    candidates: &[ReachabilityCandidate],
    local_url: &str,
) -> SetupChoice {
    if let Some(c) = candidates
        .iter()
        .find(|c| c.kind == CandidateKind::Configured)
    {
        if let Some(ref url) = c.url {
            return SetupChoice::Configured { url: url.clone() };
        }
    }
    if let Some(c) = candidates
        .iter()
        .find(|c| c.kind == CandidateKind::TailscaleHttps && c.active && c.url.is_some())
    {
        return SetupChoice::TailscaleHttps {
            existing_active_url: c.url.clone(),
        };
    }
    SetupChoice::LocalOnly {
        url: local_url.to_string(),
    }
}

pub(crate) fn prompt_reachability_choice(
    candidates: &[ReachabilityCandidate],
    local_url: &str,
    hints: Option<&ExistingConfigHints>,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<SetupChoice, String> {
    let custom_idx = candidates.len() + 1;
    let local_idx = candidates.len() + 2;
    writeln!(writer, "\nHow should your phone reach this Impromptu server?")
        .map_err(|e| e.to_string())?;
    for (i, c) in candidates.iter().enumerate() {
        writeln!(writer, "  [{}] {}", i + 1, c.label).map_err(|e| e.to_string())?;
    }
    writeln!(
        writer,
        "  [{custom_idx}] Enter a custom https:// (or local LAN http://) URL"
    )
    .map_err(|e| e.to_string())?;
    writeln!(
        writer,
        "  [{local_idx}] Local-only loopback: {local_url} (no phone QR)"
    )
    .map_err(|e| e.to_string())?;

    let default_idx = if candidates.is_empty() { local_idx } else { 1 };
    for _ in 0..3 {
        write!(writer, "Choose [1-{local_idx}] (default {default_idx}): ")
            .map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())?;
        let mut line = String::new();
        let n = reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(select_non_interactive_choice(candidates, local_url));
        }
        let trimmed = line.trim();
        let picked = if trimmed.is_empty() {
            Some(default_idx)
        } else {
            trimmed.parse::<usize>().ok()
        };
        match picked {
            Some(idx) if (1..=candidates.len()).contains(&idx) => {
                let c = &candidates[idx - 1];
                return Ok(match c.kind {
                    CandidateKind::Configured => SetupChoice::Configured {
                        url: c.url.clone().unwrap_or_else(|| local_url.to_string()),
                    },
                    CandidateKind::TailscaleHttps => SetupChoice::TailscaleHttps {
                        existing_active_url: c.active.then(|| c.url.clone()).flatten(),
                    },
                    CandidateKind::LanHttp => SetupChoice::LanHttp {
                        url: c.url.clone().unwrap_or_else(|| local_url.to_string()),
                        bind_ip: c.lan_ip.map(|ip| ip.to_string()),
                    },
                });
            }
            Some(idx) if idx == custom_idx => {
                write!(writer, "Enter server URL (e.g. https://imp.example.com): ")
                    .map_err(|e| e.to_string())?;
                writer.flush().map_err(|e| e.to_string())?;
                let mut url_line = String::new();
                reader.read_line(&mut url_line).map_err(|e| e.to_string())?;
                match choice_from_explicit_url(url_line.trim(), hints) {
                    Ok(choice) => return Ok(choice),
                    Err(err) => {
                        writeln!(writer, "  Invalid URL: {err}").map_err(|e| e.to_string())?;
                    }
                }
            }
            Some(idx) if idx == local_idx => {
                return Ok(SetupChoice::LocalOnly {
                    url: local_url.to_string(),
                });
            }
            _ => {
                writeln!(writer, "  Please enter a number between 1 and {local_idx}.")
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Err("too many invalid setup selections; re-run 'imp up --setup' or pass '--url <URL>'".into())
}

fn select_probe_host(
    hints: Option<&ExistingConfigHints>,
    ips: &DiscoveredHostIps,
) -> String {
    let Some(raw) = hints.and_then(|h| h.ui_bind.as_deref()).map(str::trim) else {
        return LOOPBACK_BIND.to_string();
    };
    let bare = strip_brackets(raw);
    if let Ok(v6) = bare.parse::<Ipv6Addr>() {
        if v6.is_loopback() {
            return "[::1]".to_string();
        }
        return LOOPBACK_BIND.to_string();
    }
    if let Ok(v4) = bare.parse::<Ipv4Addr>() {
        if ips.lan.contains(&v4) {
            return v4.to_string();
        }
    }
    LOOPBACK_BIND.to_string()
}

fn build_local_only_next_steps(
    candidates: &[ReachabilityCandidate],
    ips: &DiscoveredHostIps,
    port: u16,
) -> Vec<String> {
    let mut steps = Vec::new();
    if let Some(ts_ip) = ips.tailscale.first() {
        steps.push(format!(
            "Tailscale detected ({ts_ip}; HTTPS required): imp up --tailscale --port {port} --pair"
        ));
    } else {
        steps.push(format!(
            "Private HTTPS (recommended): imp up --tailscale --port {port} --pair"
        ));
    }
    for c in candidates
        .iter()
        .filter(|c| c.kind == CandidateKind::LanHttp)
        .take(3)
    {
        if let Some(ref url) = c.url {
            steps.push(format!("Local LAN Wi-Fi: imp up --setup --url {url}"));
        }
    }
    steps.push("Custom public HTTPS URL: imp up --setup --url https://<host>".to_string());
    steps
}

async fn wait_for_server_ready(
    probe_host: &str,
    port: u16,
    base_path: &str,
    mut child: Option<&mut SpawnedServerGuard>,
) -> LocalUiProbe {
    let deadline = tokio::time::Instant::now() + SERVER_START_TIMEOUT;
    loop {
        if let Some(ref mut g) = child {
            if let Ok(Some(status)) = g.child.try_wait() {
                return LocalUiProbe {
                    running: false,
                    foreign: false,
                    foreign_detail: Some(format!("imp ui exited early ({status})")),
                    instance_id: None,
                    auth_modes: Vec::new(),
                };
            }
        }
        let probe = probe_local_ui_port(probe_host, port, base_path).await;
        if probe.running || probe.foreign || tokio::time::Instant::now() >= deadline {
            return probe;
        }
        tokio::time::sleep(SERVER_START_POLL).await;
    }
}

/// Spawns `imp ui` reading strictly from `0600` `config_path` (zero secrets in `argv`).
fn spawn_foreground_imp_ui(
    env: &SetupEnv,
    config_path: &Path,
    store_path: &Path,
    port: u16,
) -> Result<SpawnedServerGuard, String> {
    let imp_bin = std::env::current_exe()
        .map_err(|e| format!("failed to locate running imp executable: {e}"))?;
    let mut cmd = env.command(&imp_bin);
    cmd.arg("--config")
        .arg(config_path)
        .arg("ui")
        .arg("--state")
        .arg(store_path)
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let child = cmd
        .spawn()
        .map_err(|e| format!("failed to start imp ui: {e}"))?;
    Ok(SpawnedServerGuard { child })
}

async fn maybe_start_server_interactive(
    env: &SetupEnv,
    opts: &GuidedSetupOpts<'_>,
    config_path: &Path,
    store_path: &Path,
    probe_target: (&str, u16, &str),
    allow_service: bool,
) -> Result<(Option<SpawnedServerGuard>, bool, Option<LocalUiProbe>), String> {
    let (probe_host, port, base_path) = probe_target;
    let allow_fg = !opts.args.no_wait;
    if !allow_service && !allow_fg {
        return Ok((None, false, None));
    }
    let mut actions: Vec<(&str, String)> = Vec::new();
    if allow_service {
        actions.push((
            "service",
            format!(
                "Install & start background user service ({})",
                env.platform.service_manager()
            ),
        ));
    }
    if allow_fg {
        actions.push((
            "foreground",
            "Start 'imp ui' now in this terminal (keeps running until Ctrl-C)".to_string(),
        ));
    }
    actions.push(("skip", "Skip for now (start the server later)".to_string()));

    println!("\nimp ui is not currently running on {probe_host}:{port}.");
    for (i, (_, label)) in actions.iter().enumerate() {
        println!("  [{}] {label}", i + 1);
    }
    print!("Choose [1-{}] (default 1): ", actions.len());
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let n = std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let action = if n == 0 {
        "skip"
    } else {
        let t = line.trim();
        let idx = if t.is_empty() {
            1
        } else {
            t.parse::<usize>().unwrap_or(actions.len())
        };
        idx.checked_sub(1)
            .and_then(|i| actions.get(i))
            .map(|(k, _)| *k)
            .unwrap_or("skip")
    };

    match action {
        "service" => {
            let rep = setup_service(
                env,
                &ServiceOpts {
                    config: opts.cfg.map(Path::to_path_buf),
                    store: opts.store.map(Path::to_path_buf),
                    port: Some(port),
                    imp_bin: None,
                    dry_run: false,
                },
            )?;
            println!(
                "[imp-setup] Started service {} ({}).",
                rep.service_name, rep.manager
            );
            let probe = wait_for_server_ready(probe_host, port, base_path, None).await;
            Ok((None, probe.running, Some(probe)))
        }
        "foreground" => {
            let mut guard = spawn_foreground_imp_ui(env, config_path, store_path, port)?;
            let probe = wait_for_server_ready(probe_host, port, base_path, Some(&mut guard)).await;
            if probe.running {
                println!("[imp-setup] Started imp ui on http://{probe_host}:{port}{base_path}.");
                Ok((Some(guard), true, Some(probe)))
            } else {
                guard.stop();
                Ok((None, false, Some(probe)))
            }
        }
        _ => Ok((None, false, None)),
    }
}

fn empty_probe() -> LocalUiProbe {
    LocalUiProbe {
        running: false,
        foreign: false,
        foreign_detail: None,
        instance_id: None,
        auth_modes: Vec::new(),
    }
}

/// Runs bare `imp setup` (interactive TTY wizard or `--non-interactive` / `--json` flow).
pub(crate) async fn run_guided_setup(
    env: &SetupEnv,
    opts: GuidedSetupOpts<'_>,
    ui: Option<&dyn UiBackend>,
) -> Result<SetupWizardReport, String> {
    let args = opts.args;
    let as_json = opts.as_json;
    let interactive = !args.non_interactive
        && !as_json
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();

    // Validate explicit --url up front before creating or mutating any files.
    // When --port is omitted and --url is an explicit LAN http://<host>:<p> URL with a
    // non-default port, adopt <p> so [ui].port, probes, and spawned imp ui match the QR
    // (leaving https:// reverse-proxy URLs on the configured/default local port).
    let mut inferred_lan_port = None;
    if let Some(ref raw) = args.url {
        let (norm, kind) = validate_pairing_base_url(raw)?;
        if args.port.is_none() && kind == PairHostKind::Lan && norm.starts_with("http://") {
            inferred_lan_port = reqwest::Url::parse(&norm)
                .ok()
                .and_then(|u| u.port())
                .filter(|&p| p > 0);
        }
    }

    // 1. Idempotent config + state initialization (never overwrites existing files).
    let init = setup_init(
        env,
        &InitOpts {
            config: opts.cfg.map(Path::to_path_buf),
            store: opts.store.map(Path::to_path_buf),
            port: args.port.or(inferred_lan_port),
            dry_run: args.dry_run,
        },
    )?;
    let hints = read_existing_hints(&init.config_path)?;
    let port = init.port;
    let base_path = normalize_ui_base_path(
        hints
            .as_ref()
            .map(|h| h.ui_base_path.as_str())
            .unwrap_or(""),
    )?;
    let local_url = format!("http://{LOOPBACK_BIND}:{port}{base_path}");

    // 2. Secret-free provider/package readiness summary (+ optional interactive walkthrough).
    let mut providers = collect_provider_readiness(&init.config_path, &init.state_dir);
    if !as_json {
        let prefix = if args.dry_run {
            "[imp-setup] [dry-run]"
        } else {
            "[imp-setup]"
        };
        let cfg_state = if init.config_created {
            if args.dry_run { "would create" } else { "created" }
        } else {
            "existing"
        };
        println!("{prefix} Config ({cfg_state}): {}", init.config_path.display());
        println!("{prefix} Store: {}", init.store_path.display());
        if providers.checked > 0 {
            if providers.needs_setup.is_empty() {
                println!(
                    "{prefix} Providers/packages: {}/{} ready.",
                    providers.ready, providers.checked
                );
            } else {
                println!(
                    "{prefix} Providers/packages: {}/{} ready (needs setup: {} — run 'imp pkg setup <id>' or 'imp status --check').",
                    providers.ready,
                    providers.checked,
                    providers.needs_setup.join(", ")
                );
            }
        }
        if interactive
            && !args.dry_run
            && run_provider_walkthrough_interactive(env, &init.config_path, &init.state_dir).await?
        {
            providers = collect_provider_readiness(&init.config_path, &init.state_dir);
        }
    }

    // 3. Discover reachable URL candidates and select target.
    let ips = discover_host_ipv4s(env.path.as_deref(), env.platform);
    let ts_status = if args.dry_run {
        None
    } else {
        setup_tailscale_status(
            env,
            &TailscaleOpts {
                config: opts.cfg.map(Path::to_path_buf),
                store: opts.store.map(Path::to_path_buf),
                port: Some(port),
                ..Default::default()
            },
        )
        .await
        .ok()
    };
    let candidates =
        build_reachability_candidates(hints.as_ref(), ts_status.as_ref(), &ips, port, &base_path);
    let choice = if let Some(ref raw) = args.url {
        choice_from_explicit_url(raw, hints.as_ref())?
    } else if interactive {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut reader = stdin.lock();
        let mut writer = stdout.lock();
        prompt_reachability_choice(&candidates, &local_url, hints.as_ref(), &mut reader, &mut writer)?
    } else {
        select_non_interactive_choice(&candidates, &local_url)
    };

    // 4. Converge `[ui]` auth/reachability (`0600`, zero clobber of unrelated keys/comments).
    let mut config_updated = false;
    let mut updated_keys = Vec::new();
    let mut auth_token_generated = false;
    let mut allow_unauthenticated = false;
    let mut warnings = Vec::new();
    let mut next_steps = Vec::new();
    let mut tailnet_name = ts_status.as_ref().and_then(|t| t.tailnet_name.clone());
    let mut used_tailscale_setup = false;
    let mut is_lan_mode = false;
    let mut ts_cert_failed: Option<String> = None;

    let (selected_url, selected_mode, loopback_only) = match choice {
        SetupChoice::TailscaleHttps { existing_active_url } => match (interactive, existing_active_url) {
            (false, Some(url)) => {
                let out = converge_ui_pairing_config(
                    env,
                    UiConfigConvergeOpts {
                        config_path: &init.config_path,
                        explicit_store: opts.store,
                        hints: hints.as_ref(),
                        port,
                        public_url: Some(&url),
                        add_loopback_trusted_proxies: true,
                        lan_bind: None,
                        force_device_auth: true,
                        dry_run: args.dry_run,
                    },
                )?;
                config_updated = out.config_updated;
                updated_keys = out.updated_keys;
                auth_token_generated = out.auth_token_generated;
                allow_unauthenticated = out.allow_unauthenticated;
                if let Some(n) = out.note {
                    warnings.push(n);
                }
                (Some(url), "tailscale_https", false)
            }
            _ => {
                used_tailscale_setup = true;
                let rep = setup_tailscale_async(
                    env,
                    &TailscaleOpts {
                        config: opts.cfg.map(Path::to_path_buf),
                        store: opts.store.map(Path::to_path_buf),
                        port: Some(port),
                        dry_run: args.dry_run,
                        ..Default::default()
                    },
                )
                .await?;
                config_updated = rep.config_updated;
                updated_keys = rep.updated_keys;
                auth_token_generated = rep.auth_token_generated;
                if rep.tailnet_name.is_some() {
                    tailnet_name = rep.tailnet_name;
                }
                if let Some(w) = rep.warning {
                    if rep.cert_ready == Some(false) {
                        ts_cert_failed = Some(w.clone());
                    }
                    warnings.push(w);
                }
                (Some(rep.https_url), "tailscale_https", false)
            }
        },
        ref c @ (SetupChoice::Configured { ref url } | SetupChoice::ExplicitUrl { ref url }) => {
            let url = url.clone();
            let mode = if matches!(c, SetupChoice::ExplicitUrl { .. }) {
                "explicit_url"
            } else {
                "configured"
            };
            let out = converge_ui_pairing_config(
                env,
                UiConfigConvergeOpts {
                    config_path: &init.config_path,
                    explicit_store: opts.store,
                    hints: hints.as_ref(),
                    port,
                    public_url: Some(&url),
                    add_loopback_trusted_proxies: false,
                    lan_bind: None,
                    force_device_auth: true,
                    dry_run: args.dry_run,
                },
            )?;
            config_updated = out.config_updated;
            updated_keys = out.updated_keys;
            auth_token_generated = out.auth_token_generated;
            allow_unauthenticated = out.allow_unauthenticated;
            if let Some(n) = out.note {
                warnings.push(n);
            }
            if url.starts_with("https://")
                && is_bind_loopback_or_unset(hints.as_ref())
                && hints.as_ref().is_none_or(|h| h.ui_trusted_proxies.is_empty())
            {
                warnings.push(
                    "If a local reverse proxy terminates HTTPS in front of loopback imp ui, add its CIDR (e.g. [\"127.0.0.1/32\", \"::1/128\"]) to [ui].trusted_proxies."
                        .to_string(),
                );
            }
            (Some(url), mode, false)
        }
        SetupChoice::LanHttp { url, bind_ip } => {
            is_lan_mode = true;
            if bind_ip.is_none() && is_bind_loopback_or_unset(hints.as_ref()) {
                warnings.push(
                    "[ui].bind is still loopback; set [ui].bind to your LAN IP and [ui].allow_remote = true so phones on Wi-Fi can connect."
                        .to_string(),
                );
            }
            let out = converge_ui_pairing_config(
                env,
                UiConfigConvergeOpts {
                    config_path: &init.config_path,
                    explicit_store: opts.store,
                    hints: hints.as_ref(),
                    port,
                    public_url: Some(&url),
                    add_loopback_trusted_proxies: false,
                    lan_bind: bind_ip.as_deref(),
                    force_device_auth: true,
                    dry_run: args.dry_run,
                },
            )?;
            config_updated = out.config_updated;
            updated_keys = out.updated_keys;
            auth_token_generated = out.auth_token_generated;
            allow_unauthenticated = out.allow_unauthenticated;
            if let Some(n) = out.note {
                warnings.push(n);
            }
            (Some(url), "lan_http", false)
        }
        SetupChoice::LocalOnly { url } => {
            next_steps.extend(build_local_only_next_steps(&candidates, &ips, port));
            (Some(url), "loopback_only", true)
        }
    };

    let post_hints = if args.dry_run {
        hints.clone()
    } else {
        read_existing_hints(&init.config_path)?
    };
    let post_allow_unauth = allow_unauthenticated
        || post_hints.as_ref().is_some_and(|h| h.ui_allow_unauthenticated);
    let device_auth_enabled = post_hints
        .as_ref()
        .and_then(|h| h.ui_device_auth)
        .unwrap_or(!post_allow_unauth)
        || (args.dry_run && updated_keys.iter().any(|k| k == "ui.device_auth"));
    let auth_configured = device_auth_enabled
        || post_hints.as_ref().is_some_and(|h| h.ui_has_auth_token)
        || env.has_env_ui_token
        || auth_token_generated;

    // 5. Probe local server and optionally start it interactively.
    let probe_host = select_probe_host(post_hints.as_ref(), &ips);
    let mut probe = if args.dry_run {
        empty_probe()
    } else {
        probe_local_ui_port(&probe_host, port, &base_path).await
    };
    let mut spawned: Option<SpawnedServerGuard> = None;
    let mut server_started = false;
    if !args.dry_run && !probe.running && !probe.foreign && interactive && !loopback_only {
        let (guard, started, new_probe) = maybe_start_server_interactive(
            env,
            &opts,
            &init.config_path,
            &init.store_path,
            (&probe_host, port, &base_path),
            !is_lan_mode,
        )
        .await?;
        spawned = guard;
        server_started = started;
        if let Some(p) = new_probe {
            probe = p;
        }
        if server_started && used_tailscale_setup {
            let rep = setup_tailscale_async(
                env,
                &TailscaleOpts {
                    config: opts.cfg.map(Path::to_path_buf),
                    store: opts.store.map(Path::to_path_buf),
                    port: Some(port),
                    ..Default::default()
                },
            )
            .await?;
            if rep.cert_ready == Some(false) {
                ts_cert_failed = rep.warning.clone();
                if let Some(w) = rep.warning {
                    warnings.push(w);
                }
            }
        }
    }

    let touched_restart_key = updated_keys
        .iter()
        .any(|k| RESTART_REQUIRED_UI_KEYS.contains(&k.as_str()));
    let restart_required = !args.dry_run
        && probe.running
        && !server_started
        && !loopback_only
        && (touched_restart_key
            || (!allow_unauthenticated && !has_device_pair_auth_mode(&probe.auth_modes)));

    if !providers.needs_setup.is_empty() {
        next_steps.push(format!(
            "Configure providers/packages: imp pkg setup {} (or imp status --check)",
            providers.needs_setup[0]
        ));
    }

    // 6. Decide whether to mint & render a single-use pairing QR.
    let pair_withheld_reason = if args.dry_run {
        Some("dry-run: no pairing offer minted.".to_string())
    } else if loopback_only && !args.qr {
        let u = selected_url.as_deref().unwrap_or(&local_url);
        Some(format!(
            "Server URL {u} is loopback-only; a phone cannot reach it. Run 'imp up --tailscale --port {port} --pair' or pass '--url <URL>' (or run 'imp pair' for local/simulator testing)."
        ))
    } else if allow_unauthenticated {
        Some("[ui].allow_unauthenticated is true; device pairing is disabled.".to_string())
    } else if !device_auth_enabled && !loopback_only && !args.qr {
        Some(
            "[ui].device_auth is disabled in config.toml; set device_auth = true and restart imp ui to pair devices."
                .to_string(),
        )
    } else if probe.foreign {
        Some(format!(
            "A non-Impromptu service is listening on {probe_host}:{port} ({}).",
            probe
                .foreign_detail
                .as_deref()
                .unwrap_or("unexpected response")
        ))
    } else if let Some(ref cert_err) = ts_cert_failed {
        Some(format!("{cert_err} Pairing QR withheld until HTTPS is ready."))
    } else if !probe.running && !args.qr {
        let start_cmd = if is_lan_mode {
            format!("imp ui --port {port}")
        } else {
            format!("imp up --service --port {port}' or 'imp up --port {port}")
        };
        next_steps.push(format!("Start the server: '{start_cmd}', then run 'imp pair'"));
        Some(format!(
            "Impromptu UI is not running on {probe_host}:{port}; start it with '{start_cmd}', then run 'imp pair'."
        ))
    } else if restart_required && !args.qr {
        let restart_cmd = service_restart_hint(env);
        next_steps.push(format!(
            "Restart imp ui (e.g. '{restart_cmd}'), then run 'imp pair'"
        ));
        Some(format!(
            "imp ui is running on {probe_host}:{port} without the updated [ui] auth/bind settings; restart it (e.g. '{restart_cmd}'), then run 'imp pair'."
        ))
    } else {
        None
    };

    if !as_json {
        let t = super::style::Theme::stdout();
        let te = super::style::Theme::stderr();
        if !updated_keys.is_empty() {
            let verb = if args.dry_run { "Would update" } else { "Updated" };
            if t.is_human() {
                println!(
                    "{}",
                    t.ok_line(&format!(
                        "{verb} {} {}: {}",
                        t.accent(&init.config_path.display().to_string()),
                        t.dim("(0600)"),
                        t.code(&updated_keys.join(", "))
                    ))
                );
            } else {
                println!(
                    "[imp-setup] {verb} {} (0600): {}",
                    init.config_path.display(),
                    updated_keys.join(", ")
                );
            }
        }
        if auth_token_generated && !args.dry_run {
            if t.is_human() {
                println!(
                    "{}",
                    t.ok_line(&format!(
                        "Generated {} in {} {}",
                        t.code("[ui].auth_token"),
                        t.accent(&init.config_path.display().to_string()),
                        t.dim("(0600)")
                    ))
                );
            } else {
                println!(
                    "[imp-setup] Generated [ui].auth_token in {} (0600).",
                    init.config_path.display()
                );
            }
        }
        for w in &warnings {
            eprintln!("{}", te.scoped_warning("imp-setup", w));
        }
    }

    let mut pairing = None;
    if let Some(ref reason) = pair_withheld_reason {
        if !as_json {
            println!("[imp-setup] {reason}");
            for step in &next_steps {
                println!("  - {step}");
            }
        }
    } else if let Some(ref target_url) = selected_url {
        let ui_backend = ui.ok_or_else(|| {
            "UI backend is not attached; device pairing requires a UiBackend (run via the `imp` binary)"
                .to_string()
        })?;
        let eff_cfg = opts.cfg.or(Some(init.config_path.as_path()));
        if as_json {
            let store_paths = collect_store_paths(eff_cfg, opts.store);
            let effective_principal = opts
                .principal
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .unwrap_or_else(|| human_caller().principal);
            let out = ui_backend.pair_create(PairCreateRequest {
                config_path: resolve_config_path(eff_cfg),
                store_paths,
                principal: effective_principal,
                scope: PairScope::Owner,
                ttl_secs: DEFAULT_PAIR_TTL_SECS,
                label: None,
                base_url_override: Some(target_url.clone()),
            })?;
            pairing = Some(out);
        } else {
            if !probe.running {
                println!(
                    "[imp-setup] Note: imp ui is not running yet; start it with 'imp ui --port {port}' before scanning."
                );
            }
            println!();
            let pair_args = PairArgs {
                qr: args.qr,
                no_wait: args.no_wait || args.non_interactive || !probe.running || restart_required,
                ..PairArgs::default()
            };
            let out = create_render_and_maybe_wait_pairing(
                ui_backend,
                PairRenderOpts {
                    cfg: eff_cfg,
                    store: opts.store,
                    principal: opts.principal,
                    args: &pair_args,
                    base_url_override: Some(target_url.clone()),
                    tailnet_name: (selected_mode == "tailscale_https")
                        .then_some(tailnet_name.as_deref())
                        .flatten(),
                    as_json: false,
                },
            )
            .await?;
            pairing = Some(out);
        }
    }

    if let Some(mut guard) = spawned {
        if matches!(guard.child.try_wait(), Ok(None)) {
            if let Some(ref url) = selected_url {
                println!("\n[imp-setup] imp ui is running for {url} (press Ctrl-C to stop).");
                let _ = std::io::stdout().flush();
            }
        }
        loop {
            if !matches!(guard.child.try_wait(), Ok(None)) {
                break;
            }
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    println!("\n[imp-setup] Stopping imp ui...");
                    break;
                }
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
        guard.stop();
    }

    let report = SetupWizardReport {
        dry_run: args.dry_run,
        config_path: init.config_path,
        config_created: init.config_created,
        config_updated,
        updated_keys,
        auth_token_generated,
        state_dir: init.state_dir,
        store_path: init.store_path,
        port,
        selected_url,
        selected_mode,
        loopback_only,
        candidates,
        tailscale_ips: ips.tailscale.iter().map(ToString::to_string).collect(),
        device_auth_enabled,
        auth_configured,
        server_running: probe.running,
        server_started,
        restart_required,
        providers,
        pair_withheld_reason,
        next_steps,
        warnings,
        pairing,
    };
    if as_json {
        print_json(&report)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn wizard_candidates_never_auto_expose_lan_or_cleartext_tailscale() {
        let ips = DiscoveredHostIps {
            lan: vec![Ipv4Addr::new(192, 168, 1, 42)],
            tailscale: vec![Ipv4Addr::new(100, 64, 1, 9)],
        };
        let cands = build_reachability_candidates(None, None, &ips, 7742, "/imp");
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].kind, CandidateKind::TailscaleHttps);
        assert!(!cands[0].active);
        assert_eq!(cands[1].kind, CandidateKind::LanHttp);
        assert_eq!(cands[1].url.as_deref(), Some("http://192.168.1.42:7742/imp"));
        assert!(cands
            .iter()
            .all(|c| c.url.as_deref().is_none_or(|u| !u.starts_with("http://100."))));

        // Non-interactive refuses to silently select inactive Tailscale or LAN.
        let local = "http://127.0.0.1:7742/imp";
        assert_eq!(
            select_non_interactive_choice(&cands, local),
            SetupChoice::LocalOnly { url: local.into() }
        );

        // Interactive menu: pick LAN [2], retry invalid custom URL -> valid HTTPS, EOF fallback.
        let mut out = Vec::new();
        let lan_pick = prompt_reachability_choice(
            &cands,
            local,
            None,
            &mut Cursor::new(b"2\n"),
            &mut out,
        )
        .unwrap();
        assert_eq!(
            lan_pick,
            SetupChoice::LanHttp {
                url: "http://192.168.1.42:7742/imp".into(),
                bind_ip: Some("192.168.1.42".into()),
            }
        );

        let custom_pick = prompt_reachability_choice(
            &cands,
            local,
            None,
            &mut Cursor::new(b"3\nhttp://100.64.1.9:7742\n3\nhttps://imp.example.com\n"),
            &mut out,
        )
        .unwrap();
        assert_eq!(
            custom_pick,
            SetupChoice::ExplicitUrl {
                url: "https://imp.example.com".into(),
            }
        );

        let eof_pick = prompt_reachability_choice(
            &cands,
            local,
            None,
            &mut Cursor::new(b""),
            &mut out,
        )
        .unwrap();
        assert_eq!(eof_pick, SetupChoice::LocalOnly { url: local.into() });
    }

    #[test]
    fn provider_walkthrough_renders_all_seven_supports_skip_and_writes_config() {
        let entries: Vec<ProviderWalkthroughEntry> = FIRST_RUN_PROVIDERS
            .iter()
            .map(|item| ProviderWalkthroughEntry {
                id: item.id,
                label: item.label,
                recipe_plugin: item.fallback_plugin.to_string(),
                cli_bin: item.cli_bin,
                cli_installed: item.id == "claude" || item.id == "agy",
                cli_authenticated: item.id == "claude",
                has_install_recipe: item.id == "codex",
                login_cmd: if item.id == "claude" {
                    vec!["claude".into(), "auth".into(), "login".into()]
                } else {
                    Vec::new()
                },
                secret_keys: item.secret_keys.iter().map(|k| (*k).to_string()).collect(),
                present_secrets: if item.id == "gemini" {
                    vec!["GEMINI_API_KEY".into()]
                } else {
                    Vec::new()
                },
                enabled: false,
                is_generic_acp: item.is_generic_acp,
                custom_command: None,
            })
            .collect();

        // Enter, 's', 'skip', and EOF all skip cleanly; all 7 providers + Skip are displayed.
        for input in [&b"\n"[..], &b"s\n"[..], &b"skip\n"[..], &b""[..]] {
            let mut out = Vec::new();
            let picked =
                prompt_provider_selection(&entries, false, &mut Cursor::new(input), &mut out)
                    .unwrap();
            assert_eq!(picked, None);
            let text = String::from_utf8(out).unwrap();
            for label in [
                "Claude",
                "Codex",
                "Gemini",
                "Grok (xAI)",
                "agy",
                "OpenCode",
                "Muse",
                "Generic ACP",
            ] {
                assert!(text.contains(label), "missing {label} in:\n{text}");
            }
            let grok_line = text.lines().find(|l| l.contains("Grok (xAI)")).expect("grok line");
            assert!(!grok_line.contains("CLI"), "grok is API-key-only: {grok_line}");
            assert!(grok_line.contains("no credentials"), "{grok_line}");
            assert!(text.contains("CLI installed, signed in"), "{text}");
            assert!(text.contains("GEMINI_API_KEY detected"), "{text}");
            assert!(text.contains("[s] Skip for now"), "{text}");
        }

        // Invalid input re-prompts, then selects agy [5] (grok is [4]).
        assert_eq!(entries[3].id, "grok");
        let mut out = Vec::new();
        let picked =
            prompt_provider_selection(&entries, false, &mut Cursor::new(b"99\n5\n"), &mut out)
                .unwrap();
        assert_eq!(picked, Some(4));
        assert_eq!(entries[4].id, "agy");

        // Action menu: Enable [1], Skip on 's' and EOF.
        assert_eq!(
            prompt_provider_action(&entries[4], &mut Cursor::new(b"1\n"), &mut out).unwrap(),
            ProviderMenuAction::Enable
        );
        assert_eq!(
            prompt_provider_action(&entries[0], &mut Cursor::new(b"2\n"), &mut out).unwrap(),
            ProviderMenuAction::CliLogin
        );
        assert_eq!(
            prompt_provider_action(&entries[0], &mut Cursor::new(b"s\n"), &mut out).unwrap(),
            ProviderMenuAction::Skip
        );
        assert_eq!(
            prompt_provider_action(&entries[0], &mut Cursor::new(b""), &mut out).unwrap(),
            ProviderMenuAction::Skip
        );

        // Generic ACP rejects shell wrappers and control chars, accepts direct binary, allows skip.
        assert!(validate_custom_acp_command("/bin/bash").is_err());
        assert!(validate_custom_acp_command("/usr/bin/env").is_err());
        assert!(validate_custom_acp_command("busybox").is_err());
        assert!(validate_custom_acp_command("my\nacp").is_err());
        let cmd = prompt_generic_acp_command(
            &mut Cursor::new(b"/bin/sh\n/usr/local/bin/my-acp\n"),
            &mut out,
        )
        .unwrap();
        assert_eq!(cmd.as_deref(), Some("/usr/local/bin/my-acp"));
        assert_eq!(
            prompt_generic_acp_command(&mut Cursor::new(b"\n"), &mut out).unwrap(),
            None
        );

        // apply_provider_config preserves comments/keys and writes 0600.
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("config.toml");
        std::fs::write(&cfg, "# keep comment\n[ui]\ndevice_auth = true\n").unwrap();
        #[cfg(all(
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        ))]
        assert!(!has_any_configured_provider(&cfg));

        apply_provider_config(&cfg, "agy", None).unwrap();
        apply_provider_config(&cfg, "acp", Some("/usr/local/bin/my-acp")).unwrap();
        let raw = std::fs::read_to_string(&cfg).unwrap();
        assert!(raw.contains("# keep comment"), "{raw}");
        let doc: toml::Value = toml::from_str(&raw).unwrap();
        assert_eq!(doc["ui"]["device_auth"].as_bool(), Some(true));
        assert_eq!(doc["plugins"]["agy"]["enabled"].as_bool(), Some(true));
        assert_eq!(doc["plugins"]["acp"]["preset"].as_str(), Some("custom"));
        assert_eq!(doc["plugins"]["acp"]["args"].as_array().map(Vec::len), Some(0));
        assert_eq!(doc["plugins"]["acp"]["enabled"].as_bool(), Some(true));
        assert_eq!(
            doc["plugins"]["acp"]["command"].as_str(),
            Some("/usr/local/bin/my-acp")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
        }
        #[cfg(all(
            feature = "pkg-postgres-store",
            feature = "pkg-services",
            feature = "pkg-swarm",
        ))]
        assert!(has_any_configured_provider(&cfg));
    }
}

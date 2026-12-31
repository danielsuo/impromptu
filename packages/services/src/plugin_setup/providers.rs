//! Per-provider setup derivation for ACP-backed presets (`agy`, `opencode`, `muse`),
//! Generic ACP custom-command shaping/validation, direct read-only ACP CLI auth probes,
//! and persistent per-provider model catalogs (`provider_models.json` + `setup.models`).
//!
//! All provider console URLs, install recipes, and secret validation specs are cloned
//! directly from the loaded `acp` [`PluginSpec`] manifest so zero vendor URLs or verbatim
//! onboarding snippets are duplicated outside `plugin.toml`.

use super::onboarding::is_harness_provider;
use super::verify::{
    build_pinned_probe_client, build_probe_headers, parse_and_validate_probe_url,
    resolve_public_addrs, SetupVerifyOptions,
};
use super::{
    evaluate_plugin_setup, find_plugin_entry, is_valid_binary_override, lookup_config_string,
    lookup_config_value, require_trusted_http, run_readonly_probe, sync_plugin_setup_inbox_blocking,
    AuthProbeOutcome, BinarySetupStatus, PluginSetupReport, PluginSetupState, SetupApiEnv,
    SetupApiError, SetupProbe, PROBE_TIMEOUT,
};
use crate::secrets::{
    ensure_private_dir, find_on_path, is_executable_file, write_atomic_0600, SecretStore,
};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::plugin::validate::is_shell_wrapper_cmd;
use impromptu_core::plugin::{
    validate_plugin_name, ManifestSetup, PluginGroupDecl, PluginSpec,
    SetupAuthDecl, SetupAuthProbeFormat, SetupSecretDecl, SetupStepDecl, SetupStepKind,
    SetupValidateKind,
};
use impromptu_core::redact::{is_sensitive_key_name, redact_secrets, should_scrub_env_var};
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use zeroize::Zeroizing;

pub const PROVIDER_MODELS_FILENAME: &str = "provider_models.json";
const PROVIDER_MODELS_SCHEMA_VERSION: u32 = 1;
pub const MAX_CUSTOM_MODELS_PER_PROVIDER: usize = 64;
pub const MAX_DISCOVERED_MODELS_PER_PROVIDER: usize = 64;
const MAX_MODEL_ID_LEN: usize = 128;
const MAX_MODEL_LABEL_LEN: usize = 128;
const MAX_DISCOVERY_BODY_BYTES: usize = 512 * 1024;
const MAX_AUTH_FILE_BYTES: u64 = 256 * 1024;
const MODEL_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const GENERIC_ACP_COMMAND_STEP_ID: &str = "acp_command";
const ACP_AUTH_PROBE_RPC: &str = "agent_runtime/auth_status";

// Mirrors the loader/shell override denylist in `packages/acp/src/config.rs` (kept local to avoid
// an L2 sibling crate dependency from `impromptu_services` on `impromptu_acp`).
const FORBIDDEN_CHILD_ENV_KEYS: &[&str] = &[
    "LD_PRELOAD",
    "LD_LIBRARY_PATH",
    "LD_AUDIT",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "BASH_ENV",
    "ENV",
    "PROMPT_COMMAND",
    "NODE_OPTIONS",
    "PYTHONSTARTUP",
    "PYTHONPATH",
    "RUBYOPT",
    "PERL5OPT",
    "IFS",
    "CDPATH",
];

const STATUS_BOOL_KEYS: &[&str] = &[
    "authenticated",
    "loggedIn",
    "logged_in",
    "signedIn",
    "signed_in",
    "active",
];

/// Origin of a model entry surfaced in [`PluginSetupReport::models`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProviderModelSource {
    Builtin,
    Configured,
    Discovered,
    Custom,
}

fn default_true() -> bool {
    true
}

fn is_true(v: &bool) -> bool {
    *v
}

const MAX_DISABLED_MODELS_PER_PROVIDER: usize =
    MAX_CUSTOM_MODELS_PER_PROVIDER + MAX_DISCOVERED_MODELS_PER_PROVIDER + 16;

/// Plaintext-free model entry exposed by a provider setup report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderModelEntry {
    pub id: String,
    pub label: String,
    pub source: ProviderModelSource,
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_active_default: bool,
}

/// Non-secret custom ACP command configuration projected for the Generic ACP section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderCustomCommandView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub child_env: BTreeMap<String, String>,
}

/// Action requested by `setup.models`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupModelsAction {
    Add,
    Remove,
    Refresh,
    SetDefault,
    Toggle,
}

/// Request payload for `setup.models` (after extracting `plugin`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupModelsBody {
    pub action: SetupModelsAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Response payload for `setup.models`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupModelsResponse {
    pub ok: bool,
    pub plugin: String,
    pub action: SetupModelsAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovered_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub setup: PluginSetupReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredModelItem {
    id: String,
    label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StoredProviderModels {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    custom: Vec<StoredModelItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    discovered: Vec<StoredModelItem>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    disabled: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
}

impl StoredProviderModels {
    fn is_empty(&self) -> bool {
        self.custom.is_empty()
            && self.discovered.is_empty()
            && self.disabled.is_empty()
            && self.default_model.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProviderModelsFile {
    schema_version: u32,
    #[serde(default)]
    providers: BTreeMap<String, StoredProviderModels>,
}

impl Default for ProviderModelsFile {
    fn default() -> Self {
        Self {
            schema_version: PROVIDER_MODELS_SCHEMA_VERSION,
            providers: BTreeMap::new(),
        }
    }
}

pub(super) struct ProviderPresentation {
    pub display_name: &'static str,
    pub sort_order: u32,
    pub transport: Option<&'static str>,
    pub backing_plugin: Option<&'static str>,
    pub builtin_models: &'static [(&'static str, &'static str)],
}

const PROVIDER_PRESENTATIONS: &[(&str, ProviderPresentation)] = &[
    (
        "claude",
        ProviderPresentation {
            display_name: "Claude",
            sort_order: 10,
            transport: None,
            backing_plugin: None,
            builtin_models: &[
                ("sonnet", "Claude Sonnet"),
                ("opus", "Claude Opus"),
                ("haiku", "Claude Haiku"),
            ],
        },
    ),
    (
        "codex",
        ProviderPresentation {
            display_name: "Codex",
            sort_order: 20,
            transport: None,
            backing_plugin: None,
            builtin_models: &[("gpt-5.4", "GPT-5.4")],
        },
    ),
    (
        "gemini",
        ProviderPresentation {
            display_name: "Gemini",
            sort_order: 30,
            transport: None,
            backing_plugin: None,
            builtin_models: &[
                ("gemini-2.5-flash", "Gemini 2.5 Flash"),
                ("gemini-2.5-pro", "Gemini 2.5 Pro"),
                ("gemini-2.5-flash-lite", "Gemini 2.5 Flash-Lite"),
            ],
        },
    ),
    (
        "grok",
        ProviderPresentation {
            display_name: "Grok (xAI)",
            sort_order: 35,
            transport: None,
            backing_plugin: None,
            builtin_models: &[
                ("grok-4.7", "Grok 4.7"),
                ("grok-4.6", "Grok 4.6"),
                ("grok-4.5", "Grok 4.5"),
                ("grok-4.3", "Grok 4.3"),
                ("grok-4.20-reasoning", "Grok 4.20 Reasoning"),
                ("grok-4.20-non-reasoning", "Grok 4.20 Non-Reasoning"),
            ],
        },
    ),
    (
        "agy",
        ProviderPresentation {
            display_name: "AGY",
            sort_order: 40,
            transport: Some("acp"),
            backing_plugin: Some("acp"),
            builtin_models: &[
                ("default", "AGY Default"),
                ("gemini-2.5-pro", "Gemini 2.5 Pro"),
                ("gemini-2.5-flash", "Gemini 2.5 Flash"),
            ],
        },
    ),
    (
        "opencode",
        ProviderPresentation {
            display_name: "OpenCode",
            sort_order: 50,
            transport: Some("acp"),
            backing_plugin: Some("acp"),
            builtin_models: &[("default", "OpenCode Default")],
        },
    ),
    (
        "muse",
        ProviderPresentation {
            display_name: "Muse",
            sort_order: 60,
            transport: Some("acp"),
            backing_plugin: Some("acp"),
            builtin_models: &[("muse-spark-1.2", "Muse Spark 1.2")],
        },
    ),
    (
        "acp",
        ProviderPresentation {
            display_name: "Generic ACP",
            sort_order: 70,
            transport: Some("acp"),
            backing_plugin: None,
            builtin_models: &[("default", "Generic ACP Default")],
        },
    ),
];

struct DerivedAcpPreset {
    id: &'static str,
    display_name: &'static str,
    binary_label: &'static str,
    description: &'static str,
    auth_label: &'static str,
    fallback_login_cmd: &'static [&'static str],
    logout_cmd: &'static [&'static str],
    requires_terminal: bool,
    secret_keys: &'static [&'static str],
    login_hint: &'static str,
}

const DERIVED_ACP_PRESETS: &[DerivedAcpPreset] = &[
    DerivedAcpPreset {
        id: "agy",
        display_name: "AGY",
        binary_label: "AGY CLI",
        description: "AGY CLI provider backed by ACP v1 stdio with isolated credentials.",
        auth_label: "AGY CLI account (OAuth)",
        fallback_login_cmd: &["agy", "login"],
        logout_cmd: &["agy", "logout"],
        requires_terminal: false,
        secret_keys: &["GEMINI_API_KEY"],
        login_hint: "Sign in with `agy login` (or `agy login --no-browser` on a headless/remote host), or save a dedicated GEMINI_API_KEY for AGY.",
    },
    DerivedAcpPreset {
        id: "opencode",
        display_name: "OpenCode",
        binary_label: "OpenCode CLI",
        description: "OpenCode CLI provider backed by ACP v1 stdio with isolated credentials.",
        auth_label: "OpenCode CLI account (OAuth)",
        fallback_login_cmd: &["opencode", "auth", "login"],
        logout_cmd: &[],
        requires_terminal: true,
        secret_keys: &["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "GEMINI_API_KEY"],
        login_hint: "Run `opencode auth login` in an interactive terminal to pick a provider, then click Verify CLI — or save a dedicated provider API key for OpenCode.",
    },
    DerivedAcpPreset {
        id: "muse",
        display_name: "Muse",
        binary_label: "Muse Code CLI",
        description: "Meta Muse Code CLI provider backed by ACP v1 stdio with isolated credentials.",
        auth_label: "Muse Code CLI account",
        fallback_login_cmd: &["muse", "login"],
        logout_cmd: &["muse", "logout"],
        requires_terminal: false,
        secret_keys: &["META_API_KEY"],
        login_hint: "Sign in with `muse login`, or save a dedicated META_API_KEY for Muse.",
    },
];

/// Returns `true` when `name` is one of the dedicated ACP-backed provider entries derived from
/// `packages/acp/plugin.toml` (`agy`, `opencode`, `muse`).
pub fn is_derived_acp_provider(name: &str) -> bool {
    DERIVED_ACP_PRESETS.iter().any(|p| p.id == name)
}

/// Returns `true` when `plugin`'s declared CLI login command opens an interactive TTY picker
/// that cannot run over non-TTY background pipes (e.g. bare `opencode auth login`).
pub(super) fn provider_auth_requires_terminal(plugin: &str) -> bool {
    DERIVED_ACP_PRESETS
        .iter()
        .any(|p| p.id == plugin && p.requires_terminal)
}

pub(super) fn provider_presentation(plugin: &str) -> Option<&'static ProviderPresentation> {
    PROVIDER_PRESENTATIONS
        .iter()
        .find(|(id, _)| *id == plugin)
        .map(|(_, p)| p)
}

/// Returns the canonical built-in default model ID (`<plugin>/<slug>`) for a known provider.
pub fn default_provider_model(plugin: &str) -> Option<String> {
    provider_presentation(plugin)
        .and_then(|p| p.builtin_models.first())
        .map(|(bare, _)| format!("{plugin}/{bare}"))
}

/// Returns the preferred enabled model ID from an evaluated [`PluginSetupReport`].
pub fn pick_report_default_model(report: &PluginSetupReport) -> Option<String> {
    report
        .models
        .iter()
        .find(|m| m.enabled && m.is_default)
        .or_else(|| report.models.iter().find(|m| m.enabled))
        .map(|m| m.id.clone())
}

/// Marks `is_active_default` on `report.models` to match the workspace's configured default model
/// (accepting both `<plugin>/<slug>` and `<plugin>:<slug>`). Returns `true` when any flag changed.
pub fn apply_active_default_model(
    report: &mut PluginSetupReport,
    active_default: Option<&str>,
) -> bool {
    let target = if report.enabled && report.state == PluginSetupState::Ready {
        active_default.and_then(|raw| {
            let trimmed = raw.trim();
            if !crate::plugin_config::model_scheme(trimmed).eq_ignore_ascii_case(&report.plugin) {
                return None;
            }
            canonicalize_provider_model_id(&report.plugin, trimmed).ok()
        })
    } else {
        None
    };
    let mut changed = false;
    for m in &mut report.models {
        let want = m.enabled && target.as_deref() == Some(m.id.as_str());
        if m.is_active_default != want {
            m.is_active_default = want;
            changed = true;
        }
    }
    changed
}

/// Returns `true` when `spec` is the `acp` entry shaped for the standalone Generic ACP section.
pub(super) fn is_generic_acp_spec(spec: &PluginSpec) -> bool {
    spec.name == "acp"
        && spec
            .setup
            .as_ref()
            .is_some_and(|s| s.steps.iter().any(|st| st.id == GENERIC_ACP_COMMAND_STEP_ID))
}

fn derived_preset_config_schema(desc: &DerivedAcpPreset) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "x-section": format!("plugins.{}", desc.id),
        "x-category": "plugins",
        "x-title": desc.display_name,
        "x-description": desc.description,
        "x-reload": "hot",
        "properties": {
            "binary_path": {
                "type": ["string", "null"],
                "minLength": 1,
                "title": format!("{} path override", desc.binary_label),
                "description": format!("Optional executable path override for `{}`.", desc.id),
                "x-reload": "hot",
                "x-advanced": true
            },
            "model": {
                "type": ["string", "null"],
                "minLength": 1,
                "title": "Default model",
                "description": format!("Optional default model ID for {}.", desc.display_name),
                "x-reload": "hot"
            },
            "credential_mode": {
                "type": "string",
                "enum": ["auto", "cli_login", "api_key", "subscription", "enterprise"],
                "default": "auto",
                "title": "Credential mode",
                "description": "Selects auto, cli_login, api_key, subscription, or enterprise for this provider.",
                "x-reload": "hot"
            },
            "extra_args": {
                "type": "array",
                "items": { "type": "string" },
                "default": [],
                "title": "Extra CLI arguments",
                "description": format!("Additional arguments appended when launching `{}`.", desc.id),
                "x-reload": "hot",
                "x-advanced": true
            }
        }
    })
}

fn clone_scoped_secret(
    src: &SetupSecretDecl,
    provider_id: &str,
    display_name: &str,
) -> SetupSecretDecl {
    let mut s = src.clone();
    let mut peers: Vec<String> = Vec::new();
    for peer in src.shared_with.iter().map(String::as_str).chain(["acp"]) {
        if peer != provider_id && !peers.iter().any(|p| p == peer) {
            peers.push(peer.to_string());
        }
    }
    s.shared_with = peers;
    if let Some(ref upd) = s.update_instructions {
        s.update_instructions = Some(upd.replace("--pkg acp", &format!("--pkg {provider_id}")));
    }
    s.description = Some(format!(
        "Optional API key stored strictly for {display_name} (isolated from sibling ACP providers)."
    ));
    s
}

/// Derives independent `agy`, `opencode`, and `muse` [`PluginSpec`] setup entries from a loaded
/// multi-preset `acp` manifest. Each derived entry owns its own `[plugins.<id>]` toggle/config and
/// isolated `SecretScope::Plugin("<id>")` namespace while reusing `acp`'s binary recipes, auth
/// preset metadata, and secret validation declarations.
pub(super) fn derive_acp_provider_specs(acp_spec: &PluginSpec) -> Vec<PluginSpec> {
    if acp_spec.name != "acp" {
        return Vec::new();
    }
    let Some(ref acp_setup) = acp_spec.setup else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for desc in DERIVED_ACP_PRESETS {
        let Some(mut bin) = acp_setup
            .requires_binaries
            .iter()
            .find(|b| b.effective_binary() == desc.id)
            .cloned()
        else {
            continue;
        };
        bin.name = desc.binary_label.to_string();
        bin.optional = false;
        bin.any_of = None;
        bin.config_key = Some("binary_path".to_string());
        let docs_url = bin.docs_url.clone().or_else(|| acp_setup.docs_url.clone());

        let secrets: Vec<SetupSecretDecl> = desc
            .secret_keys
            .iter()
            .filter_map(|key| acp_setup.secrets.iter().find(|s| s.key == *key))
            .map(|s| clone_scoped_secret(s, desc.id, desc.display_name))
            .collect();
        let satisfies_secrets: Vec<String> = secrets.iter().map(|s| s.key.clone()).collect();

        let preset_auth = acp_setup
            .auth
            .as_ref()
            .and_then(|a| a.presets.get(desc.id));
        let login_cmd = preset_auth
            .filter(|p| !p.login_cmd.is_empty())
            .map(|p| p.login_cmd.clone())
            .unwrap_or_else(|| desc.fallback_login_cmd.iter().map(|s| (*s).to_string()).collect());
        let device_login_cmd = preset_auth
            .map(|p| p.device_login_cmd.clone())
            .unwrap_or_default();
        let auth = SetupAuthDecl {
            label: Some(
                preset_auth
                    .and_then(|p| p.label.clone())
                    .unwrap_or_else(|| desc.auth_label.to_string()),
            ),
            probe_rpc: Some(ACP_AUTH_PROBE_RPC.to_string()),
            probe_format: Some(SetupAuthProbeFormat::Json),
            ok_json_path: Some("authenticated".to_string()),
            login_cmd,
            device_login_cmd,
            logout_cmd: desc.logout_cmd.iter().map(|s| (*s).to_string()).collect(),
            loopback_callback: preset_auth.is_some_and(|p| p.loopback_callback),
            oob_code_stdin: preset_auth.is_some_and(|p| p.oob_code_stdin),
            provider_home: preset_auth
                .and_then(|p| p.provider_home.clone())
                .or_else(|| Some(desc.id.to_string())),
            provider_home_env: preset_auth
                .and_then(|p| p.provider_home_env.clone())
                .or_else(|| Some("XDG_CONFIG_HOME".to_string())),
            satisfies_secrets,
            docs_url: docs_url.clone(),
            help: Some(desc.login_hint.to_string()),
            ..SetupAuthDecl::default()
        };

        let steps = vec![
            SetupStepDecl {
                id: "detect".to_string(),
                kind: SetupStepKind::Detect,
                title: format!("Check {} CLI and credentials", desc.display_name),
                body: format!(
                    "Checks for `{}`, active CLI sign-in, and any API key saved for {}.",
                    desc.id, desc.display_name
                ),
                url: None,
                url_label: None,
                secret_key: None,
                optional: false,
            },
            SetupStepDecl {
                id: "install".to_string(),
                kind: SetupStepKind::Install,
                title: format!("Install {}", desc.binary_label),
                body: format!(
                    "Install `{}` on PATH or set a custom binary path in `[plugins.{}]`.",
                    desc.id, desc.id
                ),
                url: docs_url.clone(),
                url_label: Some(format!("{} docs", desc.display_name)),
                secret_key: None,
                optional: false,
            },
            SetupStepDecl {
                id: "auth".to_string(),
                kind: SetupStepKind::Auth,
                title: format!("Sign in with {}", desc.binary_label),
                body: desc.login_hint.to_string(),
                url: docs_url.clone(),
                url_label: Some(format!("{} docs", desc.display_name)),
                secret_key: None,
                optional: false,
            },
            SetupStepDecl {
                id: "secret".to_string(),
                kind: SetupStepKind::Secret,
                title: format!("Add an API key for {} (optional)", desc.display_name),
                body: format!(
                    "Keys saved here stay scoped to {} and never overwrite other ACP providers.",
                    desc.display_name
                ),
                url: None,
                url_label: None,
                secret_key: None,
                optional: true,
            },
            SetupStepDecl {
                id: "verify".to_string(),
                kind: SetupStepKind::Verify,
                title: "Verify connection".to_string(),
                body: format!(
                    "Once ready, {} models appear in the Add agent picker automatically.",
                    desc.display_name
                ),
                url: None,
                url_label: None,
                secret_key: None,
                optional: false,
            },
        ];

        let setup = ManifestSetup {
            require_any_binary: false,
            docs_url,
            last_verified: acp_setup.last_verified.clone(),
            update_instructions: Some(format!(
                "Re-run {} CLI sign-in to switch accounts, or rotate its key here (stored separately from Generic ACP). Disabling keeps saved keys intact.",
                desc.display_name
            )),
            steps,
            requires_binaries: vec![bin],
            auth: Some(auth),
            secrets,
        };

        let mut spec = acp_spec.clone();
        spec.name = desc.id.to_string();
        spec.description = Some(desc.description.to_string());
        spec.default_enabled = Some(false);
        spec.config = json!({});
        spec.group_configs.clear();
        spec.group_config_error = None;
        spec.scoped_secrets.clear();
        spec.config_schema = None;
        spec.groups = vec![PluginGroupDecl {
            name: desc.id.to_string(),
            description: Some(desc.description.to_string()),
            scope: Some("agent".to_string()),
            kind: Some(PluginGroupKind::Capability),
            default_enabled: Some(false),
            config_schema: Some(derived_preset_config_schema(desc)),
            ..PluginGroupDecl::default()
        }];
        spec.setup = Some(setup);
        out.push(spec);
    }
    out
}

/// Shapes the `acp` setup entry into the standalone **Generic ACP** section once dedicated
/// `agy`/`opencode`/`muse` entries have been derived. Keeps `auth.presets` intact for explicit
/// preset callers (such as Gemini CLI OAuth) while removing duplicate preset binary rows.
pub(super) fn shape_generic_acp_spec(acp_spec: &mut PluginSpec) {
    if acp_spec.name != "acp" {
        return;
    }
    let Some(ref mut setup) = acp_spec.setup else {
        return;
    };
    let docs_url = setup.docs_url.clone();
    setup.require_any_binary = false;
    setup.requires_binaries.clear();
    if let Some(ref mut auth) = setup.auth {
        auth.label = Some("Custom ACP server authentication".to_string());
        auth.help = Some(
            "Use your custom ACP CLI's own local login, or save an optional API key scoped to Generic ACP."
                .to_string(),
        );
    }
    for sec in &mut setup.secrets {
        sec.description = Some(
            "Optional API key stored strictly for Generic ACP (isolated from AGY, OpenCode, and Muse). Inline custom commands forward only keys configured via env_passthrough or a named ACP profile."
                .to_string(),
        );
    }
    setup.update_instructions = Some(
        "Update the custom ACP command, arguments, or non-secret env below. Keys saved here stay scoped to Generic ACP; disabling keeps them intact."
            .to_string(),
    );
    setup.steps = vec![
        SetupStepDecl {
            id: "detect".to_string(),
            kind: SetupStepKind::Detect,
            title: "Check custom ACP command".to_string(),
            body: "Checks the configured ACP executable and any API keys saved for Generic ACP."
                .to_string(),
            url: None,
            url_label: None,
            secret_key: None,
            optional: false,
        },
        SetupStepDecl {
            id: GENERIC_ACP_COMMAND_STEP_ID.to_string(),
            kind: SetupStepKind::Install,
            title: "Configure custom ACP binary".to_string(),
            body: "Enter the executable, arguments, and optional non-secret env vars for your ACP v1 stdio server below."
                .to_string(),
            url: docs_url.clone(),
            url_label: Some("ACP specification".to_string()),
            secret_key: None,
            optional: false,
        },
        SetupStepDecl {
            id: "auth".to_string(),
            kind: SetupStepKind::Auth,
            title: "Custom ACP authentication".to_string(),
            body: "Authenticate with your ACP server's own CLI if needed, or choose API key mode below."
                .to_string(),
            url: docs_url,
            url_label: Some("ACP specification".to_string()),
            secret_key: None,
            optional: false,
        },
        SetupStepDecl {
            id: "secret".to_string(),
            kind: SetupStepKind::Secret,
            title: "Add an API key (optional)".to_string(),
            body: "Store optional provider API keys for Generic ACP without affecting AGY, OpenCode, or Muse."
                .to_string(),
            url: None,
            url_label: None,
            secret_key: None,
            optional: true,
        },
        SetupStepDecl {
            id: "verify".to_string(),
            kind: SetupStepKind::Verify,
            title: "Verify and expose models".to_string(),
            body: "Once the custom command is ready, Generic ACP models appear in the Add agent picker."
                .to_string(),
            url: None,
            url_label: None,
            secret_key: None,
            optional: false,
        },
    ];
    acp_spec.description =
        Some("Custom ACP v1 stdio server (configure binary, arguments, and non-secret env).".into());
}

/// Evaluates the configured `[plugins.acp].command` executable for a shaped Generic ACP spec.
pub(super) fn evaluate_generic_acp_command(
    spec: &PluginSpec,
    docs_url: Option<&String>,
    probe: &dyn SetupProbe,
) -> (
    Vec<BinarySetupStatus>,
    Option<(PluginSetupState, String, String)>,
) {
    let Some(cmd) = lookup_config_string(spec, "command") else {
        return (
            Vec::new(),
            Some((
                PluginSetupState::NeedsBinary,
                "Set a custom ACP binary command to connect Generic ACP.".to_string(),
                "Enter a custom ACP executable (and optional args/env) below, then save."
                    .to_string(),
            )),
        );
    };
    let clean_cmd = redact_secrets(cmd);
    let make_status = |state: PluginSetupState, resolved_path: Option<String>, diagnostic: Option<String>| {
        BinarySetupStatus {
            name: "Custom ACP CLI".to_string(),
            binary: "custom-acp".to_string(),
            optional: false,
            any_of: None,
            state,
            resolved_path,
            detected_version: None,
            min_version: None,
            docs_url: docs_url.cloned(),
            manual_uninstall_instructions: None,
            installed_by_imp: false,
            installed_recipe_id: None,
            diagnostic,
            install_recipes: Vec::new(),
            uninstall_recipes: Vec::new(),
        }
    };
    let mut combined_args = Vec::new();
    for key in ["args", "extra_args"] {
        if let Some(arr) = lookup_config_value(spec, key).and_then(Value::as_array) {
            combined_args.extend(arr.iter().filter_map(Value::as_str).map(str::to_string));
        }
    }
    if !is_valid_acp_command(cmd, &combined_args) {
        let msg = format!(
            "Custom ACP command '{clean_cmd}' is invalid or uses a shell/env wrapper."
        );
        return (
            vec![make_status(PluginSetupState::Error, None, Some(msg.clone()))],
            Some((
                PluginSetupState::Error,
                msg,
                "Set a direct executable name or path without shell, env, or busybox wrappers."
                    .to_string(),
            )),
        );
    }
    let path = Path::new(cmd);
    if path.components().count() > 1 || path.is_absolute() {
        if fs::symlink_metadata(path).is_err() {
            let msg = format!("Custom ACP binary '{clean_cmd}' was not found.");
            return (
                vec![make_status(PluginSetupState::NeedsBinary, None, Some(msg.clone()))],
                Some((
                    PluginSetupState::NeedsBinary,
                    msg,
                    "Check the executable path and save the custom ACP command again.".to_string(),
                )),
            );
        }
        if !is_executable_file(path) {
            let msg = format!("Custom ACP binary '{clean_cmd}' is not an executable file.");
            return (
                vec![make_status(PluginSetupState::Error, None, Some(msg.clone()))],
                Some((
                    PluginSetupState::Error,
                    msg,
                    "Mark the file executable or point to a valid ACP binary.".to_string(),
                )),
            );
        }
        return (
            vec![make_status(PluginSetupState::Ready, Some(clean_cmd.clone()), None)],
            None,
        );
    }
    if probe.has_binary(cmd) {
        let resolved = find_on_path(cmd).map(|p| p.display().to_string());
        (vec![make_status(PluginSetupState::Ready, resolved, None)], None)
    } else {
        let msg = format!("Custom ACP binary '{clean_cmd}' not found on PATH.");
        (
            vec![make_status(PluginSetupState::NeedsBinary, None, Some(msg.clone()))],
            Some((
                PluginSetupState::NeedsBinary,
                msg,
                "Install the binary on PATH or enter its full executable path.".to_string(),
            )),
        )
    }
}

/// Reads the non-secret custom ACP command view from a shaped Generic ACP [`PluginSpec`].
pub(super) fn read_custom_command_view(spec: &PluginSpec) -> ProviderCustomCommandView {
    let command = lookup_config_string(spec, "command").map(redact_secrets);
    // Schema validation enforces `args` is an array of strings (or null) on write.
    let args = lookup_config_value(spec, "args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(redact_secrets)
                .collect()
        })
        .unwrap_or_default();
    let mut child_env = BTreeMap::new();
    if let Some(map) = lookup_config_value(spec, "child_env").and_then(Value::as_object) {
        for (k, v) in map {
            if is_sensitive_key_name(k) || should_scrub_env_var(k, &[]) {
                continue;
            }
            if let Some(s) = v.as_str() {
                child_env.insert(k.clone(), redact_secrets(s));
            }
        }
    }
    ProviderCustomCommandView {
        command,
        args,
        child_env,
    }
}

fn is_valid_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_forbidden_child_env_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    FORBIDDEN_CHILD_ENV_KEYS.contains(&upper.as_str())
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
}

fn is_valid_acp_command(cmd: &str, args: &[String]) -> bool {
    if !is_valid_binary_override(cmd) {
        return false;
    }
    // Reject `env` and `busybox` unconditionally (even without `args`) so two-step patches,
    // `env -S`, `env LD_PRELOAD=...`, and `extra_args` cannot bypass shell/loader guards.
    let lower = cmd
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".exe")
        .or_else(|| lower.strip_suffix(".cmd"))
        .unwrap_or(&lower);
    if matches!(stem, "env" | "busybox") {
        return false;
    }
    if !args.is_empty() {
        let mut argv = Vec::with_capacity(1 + args.len());
        argv.push(cmd.to_string());
        argv.extend(args.iter().cloned());
        if is_shell_wrapper_cmd(&argv) {
            return false;
        }
    }
    true
}

fn validate_acp_args(field: &str, val: Option<&Value>) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    if let Some(Value::Array(args)) = val {
        for (i, item) in args.iter().enumerate() {
            if let Some(s) = item.as_str() {
                if s.contains('\0') {
                    return Err(format!("{field}[{i}] must not contain NUL bytes"));
                }
                out.push(s.to_string());
            }
        }
    }
    Ok(out)
}

fn validate_acp_env_map(field: &str, env: &Map<String, Value>) -> Result<(), String> {
    for (k, v) in env {
        if k.trim() != k || !is_valid_env_name(k) {
            return Err(format!("{field}.{k}: invalid environment variable name"));
        }
        if is_forbidden_child_env_name(k) {
            return Err(format!(
                "{field}.{k}: forbidden loader/shell environment override"
            ));
        }
        if is_sensitive_key_name(k) || should_scrub_env_var(k, &[]) {
            return Err(format!(
                "{field}.{k}: secret environment variables are forbidden in config; save keys in the API Key section"
            ));
        }
        if v.as_str().is_some_and(|s| s.contains('\0')) {
            return Err(format!("{field}.{k}: value must not contain NUL bytes"));
        }
    }
    Ok(())
}

fn validate_acp_env_passthrough(field: &str, list: &[Value]) -> Result<(), String> {
    for (i, item) in list.iter().enumerate() {
        if let Some(k) = item.as_str() {
            if k.trim() != k || !is_valid_env_name(k) {
                return Err(format!("{field}[{i}]: invalid environment variable name"));
            }
            if is_forbidden_child_env_name(k) {
                return Err(format!(
                    "{field}[{i}]: forbidden loader/shell environment override"
                ));
            }
        }
    }
    Ok(())
}

/// Validates Generic ACP `command`, `args`, `extra_args`, `child_env`, `env_passthrough`, and
/// `profiles.*` fields in a `plugin.group.config` patch so shell/env wrappers, loader-injection
/// vars, and secret env vars fail closed at the boundary.
pub fn validate_acp_config_patch(patch: &Map<String, Value>) -> Result<(), String> {
    let mut combined_args = validate_acp_args("plugins.acp.args", patch.get("args"))?;
    combined_args.extend(validate_acp_args(
        "plugins.acp.extra_args",
        patch.get("extra_args"),
    )?);
    if let Some(Value::String(raw)) = patch.get("command") {
        let trimmed = raw.trim();
        if !is_valid_acp_command(trimmed, &combined_args) {
            return Err(
                "plugins.acp.command must be a direct executable name or path (no shell, env, or busybox wrappers, or control chars)"
                    .to_string(),
            );
        }
    }
    if let Some(Value::Object(env)) = patch.get("child_env") {
        validate_acp_env_map("plugins.acp.child_env", env)?;
    }
    if let Some(Value::Array(pt)) = patch.get("env_passthrough") {
        validate_acp_env_passthrough("plugins.acp.env_passthrough", pt)?;
    }
    if let Some(Value::Object(profiles)) = patch.get("profiles") {
        for (name, val) in profiles {
            let Some(prof) = val.as_object() else {
                continue;
            };
            let base = format!("plugins.acp.profiles.{name}");
            let prof_args = validate_acp_args(&format!("{base}.args"), prof.get("args"))?;
            if let Some(Value::String(raw)) = prof.get("command") {
                if !is_valid_acp_command(raw.trim(), &prof_args) {
                    return Err(format!(
                        "{base}.command must be a direct executable name or path (no shell, env, or busybox wrappers, or control chars)"
                    ));
                }
            }
            if let Some(Value::Object(env)) = prof.get("env") {
                validate_acp_env_map(&format!("{base}.env"), env)?;
            }
            if let Some(Value::Array(pt)) = prof.get("env_passthrough") {
                validate_acp_env_passthrough(&format!("{base}.env_passthrough"), pt)?;
            }
        }
    }
    Ok(())
}

/// Validates and canonicalizes a provider model ID into `<plugin>/<slug>` so models from distinct
/// providers (for example `gemini/gemini-2.5-pro` and `agy/gemini-2.5-pro`) never collide.
pub fn canonicalize_provider_model_id(plugin: &str, raw: &str) -> Result<String, String> {
    let plugin = validate_plugin_name(plugin)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("model ID must not be empty".to_string());
    }
    if trimmed.len() > MAX_MODEL_ID_LEN {
        return Err(format!("model ID must be at most {MAX_MODEL_ID_LEN} characters"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'-'))
    {
        return Err(
            "model ID may only contain ASCII letters, digits, '.', '_', '-', '/', ':', or '@'"
                .to_string(),
        );
    }
    let mut rest = trimmed.strip_prefix("models/").unwrap_or(trimmed);
    let p_len = plugin.len();
    if rest.len() > p_len
        && rest.is_char_boundary(p_len)
        && rest[..p_len].eq_ignore_ascii_case(&plugin)
        && matches!(rest.as_bytes()[p_len], b'/' | b':')
    {
        rest = &rest[p_len + 1..];
    }
    rest = rest.strip_prefix("models/").unwrap_or(rest);
    if rest.is_empty()
        || rest.starts_with('/')
        || rest.ends_with('/')
        || rest.contains("//")
        || rest.starts_with('-')
        || rest.split('/').any(|seg| matches!(seg, "." | ".."))
    {
        return Err(format!("invalid model ID '{}'", redact_secrets(trimmed)));
    }
    let canonical = format!("{plugin}/{rest}");
    if canonical.len() > MAX_MODEL_ID_LEN {
        return Err(format!("model ID must be at most {MAX_MODEL_ID_LEN} characters"));
    }
    Ok(canonical)
}

fn clean_model_label(raw: Option<&str>, fallback_id: &str, plugin: &str) -> Result<String, String> {
    if let Some(lbl) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if lbl.len() > MAX_MODEL_LABEL_LEN || lbl.chars().any(char::is_control) {
            return Err(format!(
                "model label must be 1..={MAX_MODEL_LABEL_LEN} characters without control chars"
            ));
        }
        return Ok(redact_secrets(lbl));
    }
    let bare = fallback_id
        .strip_prefix(&format!("{plugin}/"))
        .unwrap_or(fallback_id);
    Ok(bare.to_string())
}

fn models_lock(state_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(state_dir.to_path_buf())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

pub fn provider_models_path(state_dir: &Path) -> PathBuf {
    state_dir.join(PROVIDER_MODELS_FILENAME)
}

fn load_models_file_unlocked(path: &Path) -> Result<ProviderModelsFile, String> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ProviderModelsFile::default());
        }
        Err(e) => return Err(format!("stat {}: {e}", path.display())),
    };
    if meta.file_type().is_symlink() {
        return Err(format!(
            "refusing symlink provider models file {}",
            path.display()
        ));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let parsed: ProviderModelsFile = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid provider models {}: {e}", path.display()))?;
    if parsed.schema_version != PROVIDER_MODELS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported provider_models schema_version {}",
            parsed.schema_version
        ));
    }
    Ok(parsed)
}

fn save_models_file_unlocked(
    state_dir: &Path,
    path: &Path,
    file: &ProviderModelsFile,
) -> Result<(), String> {
    ensure_private_dir(state_dir)?;
    let data =
        serde_json::to_vec_pretty(file).map_err(|e| format!("encode provider models: {e}"))?;
    write_atomic_0600(path, &data)
}

fn load_stored_provider_models(
    state_dir: &Path,
    plugin: &str,
) -> Result<StoredProviderModels, String> {
    let path = provider_models_path(state_dir);
    let lk = models_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load_models_file_unlocked(&path)?;
    Ok(file.providers.remove(plugin).unwrap_or_default())
}

fn add_custom_model(
    state_dir: &Path,
    plugin: &str,
    id: &str,
    label: &str,
) -> Result<(), SetupApiError> {
    let path = provider_models_path(state_dir);
    let lk = models_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load_models_file_unlocked(&path).map_err(SetupApiError::Internal)?;
    let entry = file.providers.entry(plugin.to_string()).or_default();
    if let Some(existing) = entry.custom.iter_mut().find(|m| m.id == id) {
        existing.label = label.to_string();
    } else {
        if entry.custom.len() >= MAX_CUSTOM_MODELS_PER_PROVIDER {
            return Err(SetupApiError::BadRequest(format!(
                "provider '{plugin}' already has the maximum of {MAX_CUSTOM_MODELS_PER_PROVIDER} custom models"
            )));
        }
        entry.custom.push(StoredModelItem {
            id: id.to_string(),
            label: label.to_string(),
        });
    }
    entry.disabled.retain(|d| d != id);
    save_models_file_unlocked(state_dir, &path, &file).map_err(SetupApiError::Internal)
}

fn remove_custom_model(state_dir: &Path, plugin: &str, id: &str) -> Result<bool, SetupApiError> {
    let path = provider_models_path(state_dir);
    let lk = models_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load_models_file_unlocked(&path).map_err(SetupApiError::Internal)?;
    let Some(entry) = file.providers.get_mut(plugin) else {
        return Ok(false);
    };
    let before = entry.custom.len();
    entry.custom.retain(|m| m.id != id);
    let removed = entry.custom.len() != before;
    if removed {
        entry.disabled.retain(|d| d != id);
        if entry.default_model.as_deref() == Some(id) {
            entry.default_model = None;
        }
        if entry.is_empty() {
            file.providers.remove(plugin);
        }
        save_models_file_unlocked(state_dir, &path, &file).map_err(SetupApiError::Internal)?;
    }
    Ok(removed)
}

fn set_provider_default_model(
    state_dir: &Path,
    plugin: &str,
    id: &str,
    label: &str,
    add_if_missing: bool,
) -> Result<(), SetupApiError> {
    let path = provider_models_path(state_dir);
    let lk = models_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load_models_file_unlocked(&path).map_err(SetupApiError::Internal)?;
    let entry = file.providers.entry(plugin.to_string()).or_default();
    if add_if_missing && !entry.custom.iter().any(|m| m.id == id) {
        if entry.custom.len() >= MAX_CUSTOM_MODELS_PER_PROVIDER {
            return Err(SetupApiError::BadRequest(format!(
                "provider '{plugin}' already has the maximum of {MAX_CUSTOM_MODELS_PER_PROVIDER} custom models"
            )));
        }
        entry.custom.push(StoredModelItem {
            id: id.to_string(),
            label: label.to_string(),
        });
    }
    entry.disabled.retain(|d| d != id);
    entry.default_model = Some(id.to_string());
    save_models_file_unlocked(state_dir, &path, &file).map_err(SetupApiError::Internal)
}

fn set_provider_model_enabled(
    state_dir: &Path,
    plugin: &str,
    id: &str,
    enabled: bool,
) -> Result<(), SetupApiError> {
    let path = provider_models_path(state_dir);
    let lk = models_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load_models_file_unlocked(&path).map_err(SetupApiError::Internal)?;
    let entry = file.providers.entry(plugin.to_string()).or_default();
    if enabled {
        entry.disabled.retain(|d| d != id);
    } else if !entry.disabled.iter().any(|d| d == id) {
        if entry.disabled.len() >= MAX_DISABLED_MODELS_PER_PROVIDER {
            return Err(SetupApiError::BadRequest(format!(
                "provider '{plugin}' already has the maximum of {MAX_DISABLED_MODELS_PER_PROVIDER} disabled models"
            )));
        }
        entry.disabled.push(id.to_string());
        entry.disabled.sort();
    }
    if entry.is_empty() {
        file.providers.remove(plugin);
    }
    save_models_file_unlocked(state_dir, &path, &file).map_err(SetupApiError::Internal)
}

fn save_discovered_models(
    state_dir: &Path,
    plugin: &str,
    discovered: &[ProviderModelEntry],
    preserve_prior: bool,
) -> Result<(), SetupApiError> {
    let path = provider_models_path(state_dir);
    let lk = models_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = load_models_file_unlocked(&path).map_err(SetupApiError::Internal)?;
    let entry = file.providers.entry(plugin.to_string()).or_default();
    let mut next = Vec::new();
    let mut seen = BTreeSet::new();
    for m in discovered {
        if next.len() >= MAX_DISCOVERED_MODELS_PER_PROVIDER {
            break;
        }
        if seen.insert(m.id.clone()) {
            next.push(StoredModelItem {
                id: m.id.clone(),
                label: m.label.clone(),
            });
        }
    }
    if preserve_prior {
        for prev in &entry.discovered {
            if next.len() >= MAX_DISCOVERED_MODELS_PER_PROVIDER {
                break;
            }
            if seen.insert(prev.id.clone()) {
                next.push(prev.clone());
            }
        }
    }
    entry.discovered = next;
    save_models_file_unlocked(state_dir, &path, &file).map_err(SetupApiError::Internal)
}

/// Resolves the deduplicated model catalog for `spec` from configured defaults, built-in provider
/// defaults, cached discovered models, and user-added custom models in `state_dir`.
pub(super) fn resolve_provider_models(
    spec: &PluginSpec,
    state_dir: &Path,
) -> Result<Vec<ProviderModelEntry>, String> {
    let plugin = spec.name.as_str();
    let stored = load_stored_provider_models(state_dir, plugin)?;
    let disabled: BTreeSet<String> = stored
        .disabled
        .iter()
        .filter_map(|raw| canonicalize_provider_model_id(plugin, raw).ok())
        .collect();
    let stored_default = stored
        .default_model
        .as_deref()
        .and_then(|raw| canonicalize_provider_model_id(plugin, raw).ok());
    let mut out: Vec<ProviderModelEntry> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push = |id: String, label: String, source: ProviderModelSource, _want_default: bool| {
        if !seen.insert(id.clone()) {
            return;
        }
        let enabled = !disabled.contains(&id);
        out.push(ProviderModelEntry {
            id,
            label,
            source,
            enabled,
            is_default: false,
            is_active_default: false,
        });
    };

    let pres = provider_presentation(plugin);
    if let Some(cfg_model) =
        lookup_config_string(spec, "default_model").or_else(|| lookup_config_string(spec, "model"))
    {
        if let Ok(id) = canonicalize_provider_model_id(plugin, cfg_model) {
            let builtin_lbl = pres.and_then(|p| {
                p.builtin_models
                    .iter()
                    .find(|&&(bare, _)| format!("{plugin}/{bare}") == id)
                    .map(|&(_, lbl)| lbl.to_string())
            });
            let label = builtin_lbl
                .unwrap_or_else(|| clean_model_label(None, &id, plugin).unwrap_or_else(|_| id.clone()));
            push(id, label, ProviderModelSource::Configured, true);
        }
    }

    if let Some(pres) = pres {
        for (idx, &(bare, label)) in pres.builtin_models.iter().enumerate() {
            let id = format!("{plugin}/{bare}");
            push(id, label.to_string(), ProviderModelSource::Builtin, idx == 0);
        }
    }

    if plugin == "acp" {
        if let Some(profiles) = lookup_config_value(spec, "profiles").and_then(Value::as_object) {
            for (pname, pval) in profiles {
                let Some(dm) = pval
                    .get("default_model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if let Ok(id) = canonicalize_provider_model_id(plugin, &format!("{pname}/{dm}")) {
                    push(id, format!("{pname}: {dm}"), ProviderModelSource::Configured, false);
                }
            }
        }
    }

    for item in stored.discovered.into_iter().take(MAX_DISCOVERED_MODELS_PER_PROVIDER) {
        if let Ok(id) = canonicalize_provider_model_id(plugin, &item.id) {
            let label = clean_model_label(Some(&item.label), &id, plugin)
                .unwrap_or_else(|_| id.clone());
            push(id, label, ProviderModelSource::Discovered, false);
        }
    }

    for item in stored.custom.into_iter().take(MAX_CUSTOM_MODELS_PER_PROVIDER) {
        if let Ok(id) = canonicalize_provider_model_id(plugin, &item.id) {
            let label = clean_model_label(Some(&item.label), &id, plugin)
                .unwrap_or_else(|_| id.clone());
            push(id, label, ProviderModelSource::Custom, false);
        }
    }

    let default_idx = stored_default
        .as_deref()
        .and_then(|want| out.iter().position(|m| m.enabled && m.id == want))
        .or_else(|| out.iter().position(|m| m.enabled));
    if let Some(idx) = default_idx {
        out[idx].is_default = true;
    }

    Ok(out)
}

/// Expands a manifest `[[setup.secrets]].validate.url` ending in `/models` from a 1-item probe
/// (`pageSize=1` / `limit=1`) into a bounded 100-item catalog listing URL on the exact same origin.
pub fn expand_models_list_url(raw: &Url) -> Option<Url> {
    if !raw.path().trim_end_matches('/').ends_with("/models") {
        return None;
    }
    let pairs: Vec<(String, String)> = raw
        .query_pairs()
        .map(|(k, v)| {
            if k == "pageSize" || k == "limit" {
                (k.into_owned(), "100".to_string())
            } else {
                (k.into_owned(), v.into_owned())
            }
        })
        .collect();
    let mut next = raw.clone();
    if !pairs.is_empty() {
        let mut qp = next.query_pairs_mut();
        qp.clear();
        for (k, v) in pairs {
            qp.append_pair(&k, &v);
        }
    }
    Some(next)
}

/// Parses standard public `/models` JSON responses (`{ "models": [...] }` with `name`/`displayName`
/// or `{ "data": [...] }` with `id`/`display_name`) into canonicalized, deduplicated entries.
pub fn parse_discovered_models_json(plugin: &str, body: &Value) -> Vec<ProviderModelEntry> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |raw_id: &str, raw_label: Option<&str>| {
        if out.len() >= MAX_DISCOVERED_MODELS_PER_PROVIDER {
            return;
        }
        let Ok(id) = canonicalize_provider_model_id(plugin, raw_id) else {
            return;
        };
        if !seen.insert(id.clone()) {
            return;
        }
        let label = clean_model_label(raw_label, &id, plugin)
            .or_else(|_| clean_model_label(None, &id, plugin))
            .unwrap_or_else(|_| id.clone());
        out.push(ProviderModelEntry {
            id,
            label,
            source: ProviderModelSource::Discovered,
            enabled: true,
            is_default: false,
            is_active_default: false,
        });
    };

    if let Some(arr) = body.get("models").and_then(Value::as_array) {
        for item in arr {
            if let Some(methods) = item.get("supportedGenerationMethods").and_then(Value::as_array)
            {
                if !methods.iter().any(|m| m.as_str() == Some("generateContent")) {
                    continue;
                }
            }
            let Some(raw_id) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            else {
                continue;
            };
            let lbl = item
                .get("displayName")
                .or_else(|| item.get("display_name"))
                .and_then(Value::as_str);
            push(raw_id, lbl);
        }
    } else if let Some(arr) = body.get("data").and_then(Value::as_array) {
        for item in arr {
            let Some(raw_id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let lbl = item
                .get("display_name")
                .or_else(|| item.get("displayName"))
                .and_then(Value::as_str);
            push(raw_id, lbl);
        }
    }
    out
}

async fn fetch_models_for_secret(
    plugin: &str,
    decl: &SetupSecretDecl,
    secret_store: &SecretStore,
    opts: &SetupVerifyOptions,
) -> Option<Result<Vec<ProviderModelEntry>, String>> {
    let vspec = decl.validate.as_ref()?;
    if vspec.kind != SetupValidateKind::HttpGet {
        return None;
    }
    let raw_url = vspec.url.as_deref()?;
    let (parsed, host, port) = match parse_and_validate_probe_url(raw_url) {
        Ok(v) => v,
        Err(_) => return None,
    };
    let list_url = expand_models_list_url(&parsed)?;
    let store = secret_store.clone();
    let plugin_owned = plugin.to_string();
    let decl_owned = decl.clone();
    let secret_opt = tokio::task::spawn_blocking(move || {
        store.resolve_plugin_secret_for_probe(&plugin_owned, &decl_owned)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .flatten();
    let (secret, _) = secret_opt?;

    let headers = match build_probe_headers(vspec, secret.as_str()) {
        Ok(h) => h,
        Err(_) => return Some(Err(format!("{} could not be sent for model discovery", decl.key))),
    };
    drop(secret);

    let addrs = match resolve_public_addrs(&host, port, opts, MODEL_DISCOVERY_TIMEOUT).await {
        Ok(a) => a,
        Err((_, msg, _)) => return Some(Err(msg.to_string())),
    };
    let client = match build_pinned_probe_client(&host, addrs, MODEL_DISCOVERY_TIMEOUT) {
        Ok(c) => c,
        Err(_) => return Some(Err("Could not initialize HTTPS client.".to_string())),
    };
    let fetch = async {
        let mut resp = client
            .get(list_url)
            .headers(headers)
            .send()
            .await
            .map_err(|_| "Could not reach provider model catalog endpoint.".to_string())?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!(
                "Provider model catalog returned HTTP {}.",
                status.as_u16()
            ));
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|_| "Failed reading provider model catalog response.".to_string())?
        {
            if buf.len().saturating_add(chunk.len()) > MAX_DISCOVERY_BODY_BYTES {
                return Err("Provider model catalog response exceeded 512 KiB limit.".to_string());
            }
            buf.extend_from_slice(&chunk);
        }
        let val: Value = serde_json::from_slice(&buf)
            .map_err(|_| "Provider model catalog returned invalid JSON.".to_string())?;
        Ok(parse_discovered_models_json(plugin, &val))
    };
    Some(
        tokio::time::timeout(MODEL_DISCOVERY_TIMEOUT, fetch)
            .await
            .unwrap_or_else(|_| Err("Provider model catalog request timed out.".to_string())),
    )
}

async fn discover_provider_models(
    spec: &PluginSpec,
    secret_store: &SecretStore,
    opts: &SetupVerifyOptions,
) -> (Vec<ProviderModelEntry>, bool, bool, Option<String>) {
    let Some(ref setup) = spec.setup else {
        return (Vec::new(), false, false, None);
    };
    let mut attempted = false;
    let mut succeeded = false;
    let mut merged = Vec::new();
    let mut seen = BTreeSet::new();
    let mut last_err: Option<String> = None;
    for decl in &setup.secrets {
        let Some(res) = fetch_models_for_secret(&spec.name, decl, secret_store, opts).await else {
            continue;
        };
        attempted = true;
        match res {
            Ok(items) => {
                succeeded = true;
                for item in items {
                    if merged.len() >= MAX_DISCOVERED_MODELS_PER_PROVIDER {
                        break;
                    }
                    if seen.insert(item.id.clone()) {
                        merged.push(item);
                    }
                }
            }
            Err(msg) => last_err = Some(msg),
        }
    }
    if succeeded {
        let base = if merged.is_empty() {
            "Live catalog returned no models; keeping built-in and custom models.".to_string()
        } else {
            format!("Discovered {} models from provider API.", merged.len())
        };
        let (partial, note) = match last_err {
            Some(err) => (
                true,
                format!("{base} Another endpoint failed ({err}); kept prior cached models."),
            ),
            None => (false, base),
        };
        return (merged, true, partial, Some(note));
    }
    if attempted {
        let msg = last_err.unwrap_or_else(|| "Live model discovery unavailable.".to_string());
        return (
            Vec::new(),
            false,
            false,
            Some(format!("{msg} Keeping cached, built-in, and custom models.")),
        );
    }
    let has_discoverable_endpoint = setup.secrets.iter().any(|decl| {
        decl.validate.as_ref().is_some_and(|v| {
            v.kind == SetupValidateKind::HttpGet
                && v.url
                    .as_deref()
                    .and_then(|u| parse_and_validate_probe_url(u).ok())
                    .and_then(|(parsed, _, _)| expand_models_list_url(&parsed))
                    .is_some()
        })
    });
    let note = if has_discoverable_endpoint {
        "Refreshed readiness and built-in models. Save an API key for live API discovery, or add a custom model ID."
    } else {
        "Refreshed readiness and built-in models. This provider has no live model catalog endpoint; add a custom model ID if needed."
    };
    (Vec::new(), false, false, Some(note.to_string()))
}

/// Executes `setup.models` (`add`, `remove`, or `refresh`) for a configured provider package and
/// returns the freshly evaluated [`PluginSetupReport`].
pub async fn api_update_provider_models(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    plugin_id: &str,
    body: HttpSetupModelsBody,
    opts: &SetupVerifyOptions,
) -> Result<SetupModelsResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "setup.models")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    if spec.setup.as_ref().is_none_or(ManifestSetup::is_empty) {
        return Err(SetupApiError::BadRequest(format!(
            "package '{}' does not declare [setup]",
            spec.name
        )));
    }
    if !is_harness_provider(spec) {
        return Err(SetupApiError::BadRequest(format!(
            "package '{}' is not a model or harness provider",
            spec.name
        )));
    }
    let state_dir = env.secret_store.state_dir().to_path_buf();
    let mut model_out = None;
    let mut discovered_count = None;
    let mut note = None;

    if body.action != SetupModelsAction::Toggle && body.enabled.is_some() {
        return Err(SetupApiError::BadRequest(
            "setup.models 'enabled' is only accepted for action 'toggle'".into(),
        ));
    }

    match body.action {
        SetupModelsAction::Add => {
            let raw = body
                .model
                .as_deref()
                .ok_or_else(|| SetupApiError::BadRequest("setup.models add requires 'model'".into()))?;
            let id = canonicalize_provider_model_id(&spec.name, raw)
                .map_err(SetupApiError::BadRequest)?;
            let label = clean_model_label(body.label.as_deref(), &id, &spec.name)
                .map_err(SetupApiError::BadRequest)?;
            let sd = state_dir.clone();
            let pname = spec.name.clone();
            let id_c = id.clone();
            tokio::task::spawn_blocking(move || add_custom_model(&sd, &pname, &id_c, &label))
                .await
                .map_err(|_| SetupApiError::Internal("model update worker panicked".into()))??;
            model_out = Some(id);
        }
        SetupModelsAction::Remove => {
            let raw = body.model.as_deref().ok_or_else(|| {
                SetupApiError::BadRequest("setup.models remove requires 'model'".into())
            })?;
            let id = canonicalize_provider_model_id(&spec.name, raw)
                .map_err(SetupApiError::BadRequest)?;
            let sd = state_dir.clone();
            let pname = spec.name.clone();
            let id_c = id.clone();
            let removed =
                tokio::task::spawn_blocking(move || remove_custom_model(&sd, &pname, &id_c))
                    .await
                    .map_err(|_| SetupApiError::Internal("model update worker panicked".into()))??;
            if !removed {
                note = Some(format!("Custom model '{id}' was not present."));
            }
            model_out = Some(id);
        }
        SetupModelsAction::Refresh => {
            if body.model.is_some() || body.label.is_some() {
                return Err(SetupApiError::BadRequest(
                    "setup.models refresh does not accept 'model' or 'label'".into(),
                ));
            }
            let (discovered, ok, partial, msg) =
                discover_provider_models(spec, env.secret_store, opts).await;
            if ok {
                discovered_count = Some(discovered.len());
                let sd = state_dir.clone();
                let pname = spec.name.clone();
                tokio::task::spawn_blocking(move || {
                    save_discovered_models(&sd, &pname, &discovered, partial)
                })
                .await
                .map_err(|_| SetupApiError::Internal("model update worker panicked".into()))??;
            }
            note = msg;
        }
        SetupModelsAction::SetDefault => {
            let raw = body.model.as_deref().ok_or_else(|| {
                SetupApiError::BadRequest("setup.models set_default requires 'model'".into())
            })?;
            let id = canonicalize_provider_model_id(&spec.name, raw)
                .map_err(SetupApiError::BadRequest)?;
            let label = clean_model_label(body.label.as_deref(), &id, &spec.name)
                .map_err(SetupApiError::BadRequest)?;
            let sd = state_dir.clone();
            let spec_c = spec.clone();
            let id_c = id.clone();
            tokio::task::spawn_blocking(move || {
                let known = resolve_provider_models(&spec_c, &sd)
                    .map_err(SetupApiError::Internal)?
                    .iter()
                    .any(|m| m.id == id_c);
                set_provider_default_model(&sd, &spec_c.name, &id_c, &label, !known)
            })
            .await
            .map_err(|_| SetupApiError::Internal("model update worker panicked".into()))??;
            model_out = Some(id);
        }
        SetupModelsAction::Toggle => {
            if body.label.is_some() {
                return Err(SetupApiError::BadRequest(
                    "setup.models toggle does not accept 'label'".into(),
                ));
            }
            let raw = body.model.as_deref().ok_or_else(|| {
                SetupApiError::BadRequest("setup.models toggle requires 'model'".into())
            })?;
            let want_enabled = body.enabled.ok_or_else(|| {
                SetupApiError::BadRequest("setup.models toggle requires boolean 'enabled'".into())
            })?;
            let id = canonicalize_provider_model_id(&spec.name, raw)
                .map_err(SetupApiError::BadRequest)?;
            let sd = state_dir.clone();
            let spec_c = spec.clone();
            let id_c = id.clone();
            tokio::task::spawn_blocking(move || {
                let known = resolve_provider_models(&spec_c, &sd)
                    .map_err(SetupApiError::Internal)?
                    .iter()
                    .any(|m| m.id == id_c);
                if !known {
                    return Err(SetupApiError::BadRequest(format!(
                        "unknown model '{id_c}' for provider '{}'",
                        spec_c.name
                    )));
                }
                set_provider_model_enabled(&sd, &spec_c.name, &id_c, want_enabled)
            })
            .await
            .map_err(|_| SetupApiError::Internal("model update worker panicked".into()))??;
            model_out = Some(id);
        }
    }

    let spec_c = spec.clone();
    let en = *enabled;
    let ss = env.secret_store.clone();
    let setup = tokio::task::spawn_blocking(move || {
        evaluate_plugin_setup(&spec_c, en, &ss, probe.as_ref())
    })
    .await
    .map_err(|_| SetupApiError::Internal("setup evaluation worker panicked".into()))?;
    if let Some((st, caller)) = env.store {
        sync_plugin_setup_inbox_blocking(st, &setup, caller);
    }
    Ok(SetupModelsResponse {
        ok: true,
        plugin: spec.name.clone(),
        action: body.action,
        model: model_out,
        active_default_model: None,
        discovered_count,
        note,
        setup,
    })
}

/// Parses read-only CLI login status output (`agy login --status`, `muse auth status`) without
/// retaining or echoing account/token details, matching `packages/acp/src/auth.rs`.
pub(crate) fn parse_cli_status_stdout(stdout: &str) -> Option<bool> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        let val: Value = serde_json::from_str(trimmed).ok()?;
        let obj = val.as_object()?;
        for key in STATUS_BOOL_KEYS {
            if let Some(b) = obj.get(*key).and_then(Value::as_bool) {
                return Some(b);
            }
        }
        return None;
    }
    let lower = Zeroizing::new(trimmed.to_ascii_lowercase());
    if [
        "not signed in",
        "not logged in",
        "not authenticated",
        "unauthenticated",
        "signed out",
        "logged out",
        "no active",
        "token expired",
        "session expired",
        "credentials expired",
        "login expired",
        "authenticated: false",
        "logged in: false",
        "signed in: false",
    ]
    .iter()
    .any(|neg| lower.contains(neg))
    {
        Some(false)
    } else if ["signed in", "logged in", "authenticated"]
        .iter()
        .any(|pos| lower.contains(pos))
    {
        Some(true)
    } else {
        None
    }
}

fn auth_json_has_non_empty_entry(path: &Path, allow_string_tokens: bool) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_AUTH_FILE_BYTES {
        return false;
    }
    let Ok(file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = Zeroizing::new(Vec::new());
    if file
        .take(MAX_AUTH_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .is_err()
        || buf.len() as u64 > MAX_AUTH_FILE_BYTES
    {
        return false;
    }
    let Ok(val) = serde_json::from_slice::<Value>(&buf) else {
        return false;
    };
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj
        .values()
        .any(|v| v.as_object().is_some_and(|inner| !inner.is_empty()))
    {
        return true;
    }
    allow_string_tokens
        && ["access_token", "refresh_token", "id_token"]
            .iter()
            .any(|k| obj.get(*k).and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty()))
}

fn resolve_cli_exe(decl: &SetupAuthDecl, fallback: &str) -> Option<PathBuf> {
    let prog = decl.login_cmd.first().map_or(fallback, String::as_str).trim();
    if !is_valid_binary_override(prog) {
        return None;
    }
    let p = Path::new(prog);
    if p.components().count() > 1 || p.is_absolute() {
        is_executable_file(p).then(|| p.to_path_buf())
    } else {
        find_on_path(prog)
    }
}

fn looks_like_unknown_subcommand(stdout: &str, stderr: &str) -> bool {
    let markers = [
        "unknown command",
        "unknown subcommand",
        "unrecognized command",
        "unrecognized subcommand",
        "no such command",
        "no such subcommand",
    ];
    [stderr, stdout].iter().any(|s| {
        let lower = s.to_ascii_lowercase();
        markers.iter().any(|m| lower.contains(m))
    })
}

/// Parses OpenCode v2 `opencode auth list --format json`, treating only stored
/// `type == "credential"` connections (not `environment` or `needs_auth`) as CLI login.
pub(super) fn parse_opencode_auth_list_json(stdout: &str) -> Option<bool> {
    let val: Value = serde_json::from_str(stdout.trim()).ok()?;
    let items = val.as_array()?;
    let authed = items.iter().any(|entry| {
        entry
            .get("connections")
            .and_then(Value::as_array)
            .is_some_and(|conns| {
                conns.iter().any(|c| {
                    c.get("type").and_then(Value::as_str) == Some("credential")
                        && !matches!(
                            c.pointer("/status/status").and_then(Value::as_str),
                            Some("needs_auth" | "expired" | "error" | "invalid")
                        )
                })
            })
    });
    Some(authed)
}

/// Direct read-only CLI auth probe for derived ACP-backed providers (`agy`, `opencode`, `muse`)
/// when no live `PluginHost` RPC auth probe is attached.
pub(super) fn probe_acp_preset_cli_auth(
    plugin: &str,
    decl: &SetupAuthDecl,
) -> Option<AuthProbeOutcome> {
    match plugin {
        "agy" => {
            let Some(exe) = resolve_cli_exe(decl, "agy") else {
                return Some(AuthProbeOutcome::Unauthenticated {
                    detail: Some("agy binary not found on PATH".to_string()),
                });
            };
            match run_readonly_probe(&exe, &["login", "--status"], PROBE_TIMEOUT) {
                Ok((0, stdout, _)) if parse_cli_status_stdout(&stdout) == Some(true) => {
                    Some(AuthProbeOutcome::Authenticated { detail: None })
                }
                Ok(_) | Err(_) => Some(AuthProbeOutcome::Unauthenticated {
                    detail: Some("Run `agy login` to sign in.".to_string()),
                }),
            }
        }
        "opencode" => {
            let data_dir = std::env::var_os("XDG_DATA_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".local/share")));
            let mut authed = data_dir
                .as_deref()
                .is_some_and(|d| auth_json_has_non_empty_entry(&d.join("opencode/auth.json"), false));
            // OpenCode v2 stores new credentials in SQLite rather than legacy auth.json.
            if !authed {
                if let Some(exe) = resolve_cli_exe(decl, "opencode") {
                    if let Ok((0, stdout, _)) = run_readonly_probe(
                        &exe,
                        &["auth", "list", "--format", "json"],
                        PROBE_TIMEOUT,
                    ) {
                        authed = parse_opencode_auth_list_json(&stdout) == Some(true);
                    }
                }
            }
            Some(if authed {
                AuthProbeOutcome::Authenticated { detail: None }
            } else {
                AuthProbeOutcome::Unauthenticated {
                    detail: Some("Run `opencode auth login` in a terminal to sign in.".to_string()),
                }
            })
        }
        "muse" => {
            if let Some(exe) = resolve_cli_exe(decl, "muse") {
                match run_readonly_probe(&exe, &["auth", "status"], PROBE_TIMEOUT) {
                    Ok((0, stdout, _)) if parse_cli_status_stdout(&stdout) == Some(true) => {
                        return Some(AuthProbeOutcome::Authenticated { detail: None });
                    }
                    Ok((2, _, _)) => {}
                    Ok((1, stdout, stderr)) if looks_like_unknown_subcommand(&stdout, &stderr) => {}
                    Ok(_) | Err(_) => {
                        return Some(AuthProbeOutcome::Unauthenticated {
                            detail: Some("Run `muse login` to sign in.".to_string()),
                        });
                    }
                }
            }
            let cfg_dir = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".config")));
            let authed = cfg_dir
                .as_deref()
                .is_some_and(|d| auth_json_has_non_empty_entry(&d.join("muse/auth.json"), true));
            Some(if authed {
                AuthProbeOutcome::Authenticated { detail: None }
            } else {
                AuthProbeOutcome::Unauthenticated {
                    detail: Some("Run `muse login` to sign in.".to_string()),
                }
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_models_list_url_rewrites_probe_page_size_on_models_paths_only() {
        let gem = Url::parse("https://generativelanguage.googleapis.com/v1beta/models?pageSize=1")
            .unwrap();
        assert_eq!(
            expand_models_list_url(&gem).unwrap().as_str(),
            "https://generativelanguage.googleapis.com/v1beta/models?pageSize=100"
        );
        let ant = Url::parse("https://api.anthropic.com/v1/models?limit=1&beta=true").unwrap();
        assert_eq!(
            expand_models_list_url(&ant).unwrap().as_str(),
            "https://api.anthropic.com/v1/models?limit=100&beta=true"
        );
        let plain = Url::parse("https://api.openai.com/v1/models").unwrap();
        assert_eq!(
            expand_models_list_url(&plain).unwrap().as_str(),
            "https://api.openai.com/v1/models"
        );
        let other = Url::parse("https://api.example.com/v1/whoami?limit=1").unwrap();
        assert_eq!(expand_models_list_url(&other), None);
    }

    #[test]
    fn parse_cli_status_stdout_handles_json_and_plain_text_without_false_positives() {
        assert_eq!(parse_cli_status_stdout(r#"{"authenticated": true}"#), Some(true));
        assert_eq!(parse_cli_status_stdout(r#"{"logged_in": false}"#), Some(false));
        assert_eq!(parse_cli_status_stdout(r#"{"other": 1}"#), None);
        assert_eq!(parse_cli_status_stdout("Not logged in"), Some(false));
        assert_eq!(parse_cli_status_stdout("Signed in as user"), Some(true));
        assert_eq!(parse_cli_status_stdout("unauthenticated"), Some(false));
        assert_eq!(parse_cli_status_stdout("   "), None);
    }

    #[test]
    fn evaluate_generic_acp_command_rejects_env_and_busybox_and_hides_binary_path() {
        struct AlwaysFound;
        impl SetupProbe for AlwaysFound {
            fn has_binary(&self, _: &str) -> bool {
                true
            }
            fn probe_binary(
                &self,
                _: &impromptu_core::plugin::SetupBinaryDecl,
                _: Option<&str>,
            ) -> super::super::BinaryProbeOutcome {
                super::super::BinaryProbeOutcome::Missing
            }
            fn probe_auth(&self, _: &str, _: &SetupAuthDecl) -> AuthProbeOutcome {
                AuthProbeOutcome::Unauthenticated { detail: None }
            }
        }
        for bad in ["/usr/bin/env", "env", "busybox", "/bin/BusyBox.exe"] {
            let spec = PluginSpec {
                name: "acp".into(),
                config: json!({ "command": bad }),
                ..PluginSpec::default()
            };
            let (bins, err) = evaluate_generic_acp_command(&spec, None, &AlwaysFound);
            assert_eq!(bins.len(), 1);
            assert_eq!(bins[0].binary, "custom-acp");
            assert_eq!(bins[0].state, PluginSetupState::Error, "{bad}");
            assert_eq!(err.unwrap().0, PluginSetupState::Error, "{bad}");
        }
    }

    #[test]
    fn save_discovered_models_preserves_prior_only_on_partial_failure() {
        let tmp = tempfile::tempdir().unwrap();
        let mk = |id: &str| ProviderModelEntry {
            id: id.to_string(),
            label: id.to_string(),
            source: ProviderModelSource::Discovered,
            enabled: true,
            is_default: false,
            is_active_default: false,
        };
        save_discovered_models(tmp.path(), "opencode", &[mk("opencode/a"), mk("opencode/b")], false)
            .unwrap();
        save_discovered_models(tmp.path(), "opencode", &[mk("opencode/c"), mk("opencode/a")], true)
            .unwrap();
        let partial = load_stored_provider_models(tmp.path(), "opencode").unwrap();
        assert_eq!(
            partial.discovered.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["opencode/c", "opencode/a", "opencode/b"]
        );
        save_discovered_models(tmp.path(), "opencode", &[mk("opencode/c")], false).unwrap();
        let full = load_stored_provider_models(tmp.path(), "opencode").unwrap();
        assert_eq!(
            full.discovered.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            vec!["opencode/c"]
        );
    }

    #[test]
    fn parse_opencode_auth_list_json_and_unknown_subcommand_helpers() {
        assert_eq!(
            parse_opencode_auth_list_json(
                r#"[{"id":"anthropic","connections":[{"type":"credential","status":{"status":"connected"}}]}]"#
            ),
            Some(true)
        );
        assert_eq!(
            parse_opencode_auth_list_json(
                r#"[{"id":"openai","connections":[{"type":"environment"},{"type":"credential","status":{"status":"needs_auth"}}]}]"#
            ),
            Some(false)
        );
        assert_eq!(parse_opencode_auth_list_json("[]"), Some(false));
        assert_eq!(parse_opencode_auth_list_json("not json"), None);
        assert!(looks_like_unknown_subcommand("", "Error: unknown command \"auth\" for \"muse\""));
        assert!(!looks_like_unknown_subcommand("", "Not logged in"));
        for bad_status in ["expired", "error", "invalid"] {
            let payload = format!(
                r#"[{{"id":"openai","connections":[{{"type":"credential","status":{{"status":"{bad_status}"}}}}]}}]"#
            );
            assert_eq!(parse_opencode_auth_list_json(&payload), Some(false), "{bad_status}");
        }
        for neg in [
            "Signed in (token expired)",
            "Session expired",
            "Credentials expired",
            "Login expired",
            "Authenticated: false",
            "Logged in: false",
            "Signed in: false",
        ] {
            assert_eq!(parse_cli_status_stdout(neg), Some(false), "{neg}");
        }
        assert_eq!(parse_cli_status_stdout("Signed in as dev"), Some(true));
    }

    #[tokio::test]
    async fn canonicalize_rejects_flags_and_traversal_and_discovery_notes_missing_endpoint() {
        for bad in [
            "--dangerously-skip-permissions",
            "-m",
            "claude/--help",
            "..",
            ".",
            "../secret",
            "gemini/../../v1/other",
            "a/./b",
            "   ",
        ] {
            assert!(
                canonicalize_provider_model_id("claude", bad).is_err(),
                "expected rejection for '{bad}'"
            );
        }
        assert_eq!(
            canonicalize_provider_model_id("opencode", "anthropic/claude-sonnet-4-6").unwrap(),
            "opencode/anthropic/claude-sonnet-4-6"
        );
        assert_eq!(
            canonicalize_provider_model_id("gemini", "gemini:gemini-2.5-pro").unwrap(),
            "gemini/gemini-2.5-pro"
        );

        let tmp = tempfile::tempdir().unwrap();
        let store = SecretStore::vault_only(tmp.path().to_path_buf());
        let spec = PluginSpec {
            name: "muse".into(),
            setup: Some(ManifestSetup {
                secrets: vec![SetupSecretDecl {
                    key: "META_API_KEY".into(),
                    optional: true,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..PluginSpec::default()
        };
        let (items, ok, partial, note) =
            discover_provider_models(&spec, &store, &SetupVerifyOptions::default()).await;
        assert!(items.is_empty() && !ok && !partial);
        assert!(
            note.as_deref().is_some_and(|n| n.contains("no live model catalog endpoint")),
            "unexpected note: {note:?}"
        );
    }
}

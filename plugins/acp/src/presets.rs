//! Built-in declarative Wave 1 ACP v1 agent presets (`agy`, `gemini`, `opencode`, `muse`)
//! and `[setup] require_any_binary = true` readiness evaluation.
//!
//! Every preset command, argument, environment variable, and authentication default is verified
//! against upstream CLI documentation and the official ACP v1 Registry
//! (`https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json`):
//! - `agy`: `agy` ACP CLI — `agy acp` (`https://agentclientprotocol.com/`; optional
//!   `--process-per-session` via `extra_args`; auth via `agy acp --login` or `GEMINI_API_KEY`).
//! - `gemini`: Gemini CLI — `gemini --acp` (`https://github.com/google-gemini/gemini-cli`,
//!   registry `gemini`; auth via interactive OAuth or `GEMINI_API_KEY`).
//! - `opencode`: OpenCode CLI — `opencode acp` (`https://opencode.ai/docs/cli/acp/`, registry
//!   `opencode`; auth via `opencode auth login` / `opencode-login` or provider API keys).
//! - `muse`: Meta Muse Code CLI — verified ACP-native `muse acp` with
//!   `MUSE_EXPERIMENTAL_ACP=on` (`https://dev.meta.ai/docs/muse-code`, `/auth`, `/changelog`,
//!   and ACP Registry `muse-code` v1.5.5; `muse acp` is enabled by default in 1.5.x and
//!   `MUSE_EXPERIMENTAL_ACP=on` keeps earlier experimental builds working; default model
//!   `muse-spark-1.2`; auth via `muse login` / `muse auth set` subscription or `META_API_KEY`).
//!   Explicitly distinct from `specs/meta-muse.md`, which is a draft outbound personal `muse.ai`
//!   cloud companion connector into a self-hosted `imp` swarm, not a local coding CLI.

use crate::auth::{default_auth_mode_none, AcpPresetAuthStatus};
use crate::config::AcpCredentialMode;
use impromptu_agents::wire::{AgentToolPolicy, DefaultAgentPreset, SessionIsolation};
use impromptu_agents::{AgentProfileConfig, ApiKeySource};
use impromptu_core::plugin::ManifestSetup;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Closed catalog of built-in Wave 1 ACP v1 presets shipped by `plugins/acp`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinPreset {
    /// `agy` ACP CLI (`agy acp`).
    Agy,
    /// Gemini CLI (`gemini --acp`, ACP Registry `gemini`).
    Gemini,
    /// OpenCode CLI (`opencode acp`, ACP Registry `opencode`).
    Opencode,
    /// Meta Muse Code local coding CLI (`muse acp` + `MUSE_EXPERIMENTAL_ACP=on`, ACP Registry
    /// `muse-code`; distinct from the `specs/meta-muse.md` personal cloud connector).
    Muse,
}

/// Static declarative specification for a built-in ACP v1 preset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcpPresetSpec {
    pub preset: BuiltinPreset,
    pub id: &'static str,
    pub registry_id: &'static str,
    pub display_name: &'static str,
    pub binary: &'static str,
    pub binary_config_key: &'static str,
    pub args: &'static [&'static str],
    pub env: &'static [(&'static str, &'static str)],
    pub version_args: &'static [&'static str],
    pub provider_family: &'static str,
    pub default_model: Option<&'static str>,
    pub api_key_envs: &'static [(&'static str, &'static str)],
    /// Optional ACP `authenticate` `methodId` that reads the preset's API key from the child
    /// process environment when `session/*` returns `auth_required` (`-32000`).
    pub api_key_auth_method: Option<&'static str>,
    pub login_cmd: &'static [&'static str],
    pub default_subscription_windows: &'static [&'static str],
    pub docs_url: &'static str,
    pub notes: &'static str,
}

const PRESET_AGY: AcpPresetSpec = AcpPresetSpec {
    preset: BuiltinPreset::Agy,
    id: "agy",
    registry_id: "agy-acp",
    display_name: "AGY CLI",
    binary: "agy",
    binary_config_key: "agy_binary_path",
    args: &["acp"],
    env: &[],
    version_args: &["--version"],
    provider_family: "google",
    default_model: None,
    api_key_envs: &[("GEMINI_API_KEY", "google")],
    api_key_auth_method: Some("gemini-api-key"),
    login_cmd: &["agy", "acp", "--login"],
    default_subscription_windows: &["window_5h", "window_7d"],
    docs_url: "https://agentclientprotocol.com/",
    notes: "Runs `agy acp` (ACP v1 stdio); add `extra_args = [\"--process-per-session\"]` for per-session worker isolation.",
};

const PRESET_GEMINI: AcpPresetSpec = AcpPresetSpec {
    preset: BuiltinPreset::Gemini,
    id: "gemini",
    registry_id: "gemini",
    display_name: "Gemini CLI",
    binary: "gemini",
    binary_config_key: "gemini_binary_path",
    args: &["--acp"],
    env: &[],
    version_args: &["--version"],
    provider_family: "google",
    default_model: None,
    api_key_envs: &[("GEMINI_API_KEY", "google")],
    api_key_auth_method: Some("gemini-api-key"),
    login_cmd: &["gemini"],
    default_subscription_windows: &["daily"],
    docs_url: "https://github.com/google-gemini/gemini-cli",
    notes: "Runs `gemini --acp` (ACP v1 stdio); supports cached OAuth sign-in or shared `GEMINI_API_KEY`.",
};

const PRESET_OPENCODE: AcpPresetSpec = AcpPresetSpec {
    preset: BuiltinPreset::Opencode,
    id: "opencode",
    registry_id: "opencode",
    display_name: "OpenCode CLI",
    binary: "opencode",
    binary_config_key: "opencode_binary_path",
    args: &["acp"],
    env: &[],
    version_args: &["--version"],
    provider_family: "opencode",
    default_model: None,
    api_key_envs: &[
        ("ANTHROPIC_API_KEY", "anthropic"),
        ("OPENAI_API_KEY", "openai"),
        ("GEMINI_API_KEY", "google"),
    ],
    api_key_auth_method: None,
    login_cmd: &["opencode", "auth", "login"],
    default_subscription_windows: &["rolling"],
    docs_url: "https://opencode.ai/docs/cli/acp/",
    notes: "Runs `opencode acp` (ACP v1 stdio); authenticates via `opencode auth login` (`opencode-login`) or configured provider API key.",
};

const PRESET_MUSE: AcpPresetSpec = AcpPresetSpec {
    preset: BuiltinPreset::Muse,
    id: "muse",
    registry_id: "muse-code",
    display_name: "Meta Muse Code CLI",
    binary: "muse",
    binary_config_key: "muse_binary_path",
    args: &["acp"],
    env: &[("MUSE_EXPERIMENTAL_ACP", "on")],
    version_args: &["--version"],
    provider_family: "meta",
    default_model: Some("muse-spark-1.2"),
    api_key_envs: &[("META_API_KEY", "meta")],
    api_key_auth_method: None,
    login_cmd: &["muse", "login"],
    default_subscription_windows: &["window_5h"],
    docs_url: "https://dev.meta.ai/docs/muse-code",
    notes: "Verified ACP-native local coding CLI (`muse acp` with `MUSE_EXPERIMENTAL_ACP=on` per ACP Registry `muse-code` v1.5.5 and dev.meta.ai/docs/muse-code; `muse acp` is default-on in 1.5.x while remaining experimental); auth via `muse login` / `muse auth set` subscription or `META_API_KEY`. Distinct from `specs/meta-muse.md` outbound personal cloud companion connector.",
};

pub const ALL_BUILTIN_PRESETS: &[BuiltinPreset] = &[
    BuiltinPreset::Agy,
    BuiltinPreset::Gemini,
    BuiltinPreset::Opencode,
    BuiltinPreset::Muse,
];

impl BuiltinPreset {
    pub const fn parse(raw: &str) -> Option<Self> {
        match raw.as_bytes() {
            b"agy" => Some(Self::Agy),
            b"gemini" => Some(Self::Gemini),
            b"opencode" => Some(Self::Opencode),
            b"muse" => Some(Self::Muse),
            _ => None,
        }
    }

    pub const fn spec(self) -> &'static AcpPresetSpec {
        match self {
            Self::Agy => &PRESET_AGY,
            Self::Gemini => &PRESET_GEMINI,
            Self::Opencode => &PRESET_OPENCODE,
            Self::Muse => &PRESET_MUSE,
        }
    }

    pub const fn as_str(self) -> &'static str {
        self.spec().id
    }
}

/// Serializable preset descriptor returned by `acp/presets` for both built-in and custom profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcpPresetSummary {
    pub id: String,
    pub display_name: String,
    pub builtin: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    pub command: String,
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    pub provider_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub api_key_envs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_binary: Option<String>,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Builds a [`DefaultAgentPreset`] for a built-in Wave 1 ACP preset.
pub fn builtin_default_preset(preset: BuiltinPreset) -> DefaultAgentPreset {
    let s = preset.spec();
    DefaultAgentPreset {
        agent_id: s.id.to_string(),
        display_name: Some(s.display_name.to_string()),
        model: s.default_model.map(str::to_string),
        effort: None,
        mcp_capabilities: Vec::new(),
        system_prompt_append: None,
        isolation: SessionIsolation::Shared,
        tool_policy: AgentToolPolicy::default(),
    }
}

/// Builds `[agents.<preset>]` profiles binding all four Wave 1 ACP presets (`agy`, `gemini`,
/// `opencode`, `muse`) to `runtime = "acp"` with `runtime_config = { preset = "<id>" }`.
pub fn builtin_agent_profiles(runtime_id: &str) -> BTreeMap<String, AgentProfileConfig> {
    ALL_BUILTIN_PRESETS
        .iter()
        .map(|p| {
            let s = p.spec();
            let cfg = AgentProfileConfig {
                runtime: runtime_id.to_string(),
                enabled: true,
                display_name: Some(s.display_name.to_string()),
                model: s.default_model.map(str::to_string),
                effort: None,
                mcp_capabilities: None,
                system_prompt_append: None,
                isolation: None,
                account_id: None,
                tool_policy: None,
                runtime_config: json!({ "preset": s.id }),
            };
            (s.id.to_string(), cfg)
        })
        .collect()
}

/// Resolves an executable name or explicit path against `search_dirs` (or ambient `PATH`).
pub fn find_executable_in_dirs(program: &str, search_dirs: &[PathBuf]) -> Option<PathBuf> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = Path::new(trimmed);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return is_executable_file(candidate).then(|| candidate.to_path_buf());
    }
    for dir in search_dirs {
        let joined = dir.join(trimmed);
        if is_executable_file(&joined) {
            return Some(joined);
        }
    }
    None
}

/// Splits an OS `PATH` value into candidate search directories.
pub fn ambient_path_dirs() -> Vec<PathBuf> {
    std::env::var_os("PATH")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Closed 6-state setup readiness matching `specs/plugin-setup.md` §4.1 (`PluginSetupState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AcpSetupState {
    Ready,
    NeedsBinary,
    Outdated,
    NeedsAuth,
    NeedsSecret,
    Error,
}

/// Snapshot of `plugins/acp` binary and credential readiness across the 4 built-in presets and
/// any configured custom profiles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcpSetupReport {
    pub state: AcpSetupState,
    pub require_any_binary: bool,
    pub installed_presets: Vec<String>,
    pub missing_presets: Vec<String>,
    pub present_secret_keys: Vec<String>,
    pub cli_authenticated: bool,
    #[serde(default)]
    pub api_key_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_source: Option<ApiKeySource>,
    #[serde(default)]
    pub credential_mode: AcpCredentialMode,
    #[serde(default = "default_auth_mode_none")]
    pub mode: String,
    #[serde(default)]
    pub presets: Vec<AcpPresetAuthStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Evaluates canonical [`ManifestSetup`] readiness deterministically against explicit
/// `search_dirs`, optional per-binary `config_key` path overrides, present secret keys, and CLI
/// auth probe status.
///
/// Enforces `specs/plugin-setup.md` §4.1: when `require_any_binary = true` (or all binaries share
/// an `any_of` group) and zero listed preset binaries are installed, the state is strictly
/// [`AcpSetupState::NeedsBinary`] — never falling through to `NeedsAuth` or `Ready`.
pub fn evaluate_setup_readiness(
    setup: &ManifestSetup,
    config_overrides: &BTreeMap<String, String>,
    search_dirs: &[PathBuf],
    present_secrets: &BTreeSet<String>,
    cli_authenticated: bool,
) -> AcpSetupReport {
    let mut installed = Vec::new();
    let mut missing = Vec::new();
    let mut any_of_groups: BTreeMap<&str, usize> = BTreeMap::new();

    for entry in &setup.requires_binaries {
        let bin = entry.effective_binary();
        if let Some(group) = entry.any_of.as_deref() {
            any_of_groups.entry(group).or_insert(0);
        }
        if let Some(override_path) = entry
            .config_key
            .as_deref()
            .and_then(|k| config_overrides.get(k))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            if find_executable_in_dirs(override_path, search_dirs).is_none() {
                return AcpSetupReport {
                    state: AcpSetupState::Error,
                    require_any_binary: setup.require_any_binary,
                    installed_presets: installed,
                    missing_presets: missing,
                    present_secret_keys: Vec::new(),
                    cli_authenticated,
                    api_key_present: false,
                    api_key_source: None,
                    credential_mode: AcpCredentialMode::Auto,
                    mode: default_auth_mode_none(),
                    presets: Vec::new(),
                    error_code: Some("invalid_binary_path".into()),
                    detail: Some(format!(
                        "configured override for '{bin}' is not an executable file"
                    )),
                };
            }
            installed.push(bin.to_string());
            if let Some(group) = entry.any_of.as_deref() {
                *any_of_groups.entry(group).or_insert(0) += 1;
            }
            continue;
        }

        if find_executable_in_dirs(bin, search_dirs).is_some() {
            installed.push(bin.to_string());
            if let Some(group) = entry.any_of.as_deref() {
                *any_of_groups.entry(group).or_insert(0) += 1;
            }
        } else {
            missing.push(bin.to_string());
            if !entry.optional {
                return AcpSetupReport {
                    state: AcpSetupState::NeedsBinary,
                    require_any_binary: setup.require_any_binary,
                    installed_presets: installed,
                    missing_presets: missing,
                    present_secret_keys: Vec::new(),
                    cli_authenticated,
                    api_key_present: false,
                    api_key_source: None,
                    credential_mode: AcpCredentialMode::Auto,
                    mode: default_auth_mode_none(),
                    presets: Vec::new(),
                    error_code: None,
                    detail: Some(format!("required binary '{bin}' is not installed")),
                };
            }
        }
    }

    let present_secret_keys: Vec<String> = setup
        .secrets
        .iter()
        .filter(|s| present_secrets.contains(s.key.as_str()))
        .map(|s| s.key.clone())
        .collect();

    let empty_any_of = any_of_groups.iter().find(|(_, count)| **count == 0);
    if (setup.require_any_binary && !setup.requires_binaries.is_empty() && installed.is_empty())
        || empty_any_of.is_some()
    {
        let expected: Vec<&str> = setup
            .requires_binaries
            .iter()
            .map(|b| b.effective_binary())
            .collect();
        let api_key_present = !present_secret_keys.is_empty();
        return AcpSetupReport {
            state: AcpSetupState::NeedsBinary,
            require_any_binary: setup.require_any_binary,
            installed_presets: installed,
            missing_presets: missing,
            present_secret_keys,
            cli_authenticated,
            api_key_present,
            api_key_source: None,
            credential_mode: AcpCredentialMode::Auto,
            mode: default_auth_mode_none(),
            presets: Vec::new(),
            error_code: None,
            detail: Some(format!(
                "install at least one ACP CLI binary ({})",
                expected.join(", ")
            )),
        };
    }

    if let Some(auth) = &setup.auth {
        // Gate secret satisfaction on secrets actually accepted by at least one installed preset
        // (falling back to the full `auth.satisfies_secrets` list only for non-builtin entries),
        // so e.g. `ANTHROPIC_API_KEY` alone does not mark a `gemini`-only or `muse`-only host Ready.
        let satisfies_set: BTreeSet<&str> =
            auth.satisfies_secrets.iter().map(String::as_str).collect();
        let mut accepted_for_installed: BTreeSet<&str> = BTreeSet::new();
        for bin in &installed {
            if let Some(spec) = ALL_BUILTIN_PRESETS
                .iter()
                .map(|p| p.spec())
                .find(|s| s.binary == bin)
            {
                for (env_key, _) in spec.api_key_envs {
                    if satisfies_set.contains(env_key) {
                        accepted_for_installed.insert(env_key);
                    }
                }
            } else {
                accepted_for_installed.extend(satisfies_set.iter().copied());
            }
        }
        let satisfied_by_secret = accepted_for_installed
            .iter()
            .any(|k| present_secrets.contains(*k));
        if !cli_authenticated && !satisfied_by_secret {
            let api_key_present = !present_secret_keys.is_empty();
            return AcpSetupReport {
                state: AcpSetupState::NeedsAuth,
                require_any_binary: setup.require_any_binary,
                installed_presets: installed,
                missing_presets: missing,
                present_secret_keys,
                cli_authenticated,
                api_key_present,
                api_key_source: None,
                credential_mode: AcpCredentialMode::Auto,
                mode: default_auth_mode_none(),
                presets: Vec::new(),
                error_code: None,
                detail: Some(
                    "sign in via your selected ACP CLI or store a declared API key secret".into(),
                ),
            };
        }
    }

    if let Some(missing_secret) = setup
        .secrets
        .iter()
        .find(|s| !s.optional && !present_secrets.contains(s.key.as_str()))
    {
        let api_key_present = !present_secret_keys.is_empty();
        return AcpSetupReport {
            state: AcpSetupState::NeedsSecret,
            require_any_binary: setup.require_any_binary,
            installed_presets: installed,
            missing_presets: missing,
            present_secret_keys,
            cli_authenticated,
            api_key_present,
            api_key_source: None,
            credential_mode: AcpCredentialMode::Auto,
            mode: default_auth_mode_none(),
            presets: Vec::new(),
            error_code: None,
            detail: Some(format!("missing required secret '{}'", missing_secret.key)),
        };
    }

    let api_key_present = !present_secret_keys.is_empty();
    let mode = if cli_authenticated {
        "cli_login".to_string()
    } else if api_key_present {
        "api_key".to_string()
    } else {
        default_auth_mode_none()
    };
    AcpSetupReport {
        state: AcpSetupState::Ready,
        require_any_binary: setup.require_any_binary,
        installed_presets: installed,
        missing_presets: missing,
        present_secret_keys,
        cli_authenticated,
        api_key_present,
        api_key_source: None,
        credential_mode: AcpCredentialMode::Auto,
        mode,
        presets: Vec::new(),
        error_code: None,
        detail: None,
    }
}

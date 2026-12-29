//! Fail-closed `[plugins.acp]`, `[plugins.acp.profiles.<name>]`, and `[agents.<id>].runtime_config`
//! parsing, secret/loader-env boundary validation, and session command/credential resolution.

use crate::bridge::{
    compute_key_fp8, effective_bucket_key, select_effective_credential, validate_key_fp8,
    ApiKeySource, EffectiveCredentialMode, RuntimeCredentialMode,
};
use crate::presets::{
    ambient_path_dirs, find_executable_in_dirs, AcpPresetSummary, BuiltinPreset,
    ALL_BUILTIN_PRESETS,
};
use impromptu_core::agent::wire::{validate_identifier_slug, AgentSessionSpec, CredentialBinding};
use impromptu_core::plugin::{parse_plugin_manifest_str, ManifestSetup};
use impromptu_core::redact::should_scrub_env_var;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub const DEFAULT_PRESET: &str = "gemini";
pub const DEFAULT_HANDSHAKE_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_TURN_TIMEOUT_MS: u64 = 1_800_000;
pub const DEFAULT_SHUTDOWN_GRACE_MS: u64 = 3_000;
pub const DEFAULT_INTERACTION_TIMEOUT_MS: u64 = 300_000;
pub const MAX_HANDSHAKE_TIMEOUT_MS: u64 = 300_000;
pub const MAX_TURN_TIMEOUT_MS: u64 = 86_400_000;
pub const MAX_SHUTDOWN_GRACE_MS: u64 = 60_000;
pub const MAX_INTERACTION_TIMEOUT_MS: u64 = 3_600_000;

/// Declared `[[setup.secrets]]` keys for `packages/acp` (forbidden in plaintext config `env`).
pub const DECLARED_SECRET_ENV_KEYS: &[&str] = &[
    "GEMINI_API_KEY",
    "META_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
];

/// Loader / shell-startup environment keys forbidden in both `env` overrides and `env_passthrough`.
const FORBIDDEN_ENV_KEYS: &[&str] = &[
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

/// Advertised ACP v1 `clientCapabilities` flags (only capabilities implemented by `impromptu-acp`;
/// unimplemented client-hosted `fs/*` and `terminal/*` callbacks remain `false`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AcpClientCapabilitiesConfig {
    pub elicitation: bool,
}

/// Optional partial overlay for `client_capabilities` inside custom profiles.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AcpClientCapabilitiesPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elicitation: Option<bool>,
}

impl AcpClientCapabilitiesPatch {
    pub fn apply(self, mut base: AcpClientCapabilitiesConfig) -> AcpClientCapabilitiesConfig {
        if let Some(v) = self.elicitation {
            base.elicitation = v;
        }
        base
    }
}

/// Credential selection and usage/quota binding strategy for an ACP session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AcpCredentialMode {
    /// Stored `SecretStore` API key > active CLI login > ambient `env:` API key; falls back to
    /// `enterprise_pool_key` (if set) or an isolated per-preset `Subscription` bucket.
    #[default]
    Auto,
    /// CLI subscription/OAuth login: scrubs all `api_key_envs`, never invokes
    /// `api_key_auth_method`, and binds `acp:sub:<preset>.<account>:<window>`.
    CliLogin,
    /// Requires a real matching API key (fails closed without cached-OAuth fallback) and binds
    /// shared `<provider_family>:api_key:<key_fp8>:<scope>`.
    ApiKey,
    /// Backward-compatible alias for [`Self::CliLogin`]: scrubs API keys and binds an isolated
    /// `acp:sub:<preset>.<account>:<window>` subscription bucket (`billed_usd = None`,
    /// `shadow_usd` tracked separately).
    Subscription,
    /// Shared `<provider_family>:<surface>:<pool_id>` enterprise or cloud capacity pool.
    Enterprise,
}

impl AcpCredentialMode {
    pub const fn is_cli_login(self) -> bool {
        matches!(self, Self::CliLogin | Self::Subscription)
    }
}

fn default_custom_provider() -> String {
    "custom".into()
}

/// User-defined ACP v1 profile under `[plugins.acp.profiles.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomAcpProfile {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_passthrough: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default = "default_custom_provider")]
    pub provider_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub subscription_windows: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_capabilities: Option<AcpClientCapabilitiesPatch>,
}

/// Typed `[plugins.acp]` and merged `[agents.<id>].runtime_config` configuration (1:1 with
/// `packages/acp/plugin.toml` `[groups.config_schema]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AcpRuntimeConfig {
    pub preset: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agy_binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gemini_binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opencode_binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub muse_binary_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// Uses `child_env` rather than `env` so `[plugins.acp]` never collides with the
    /// host-reserved `PLUGIN_POLICY_KEYS` entry `env` (stripped by the host before RPC delivery).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub child_env: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub env_passthrough: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_mode: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub config_options: BTreeMap<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_family: Option<String>,
    pub credential_mode: AcpCredentialMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_fp8: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_plan: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub subscription_windows: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enterprise_pool_key: Option<String>,
    pub handshake_timeout_ms: u64,
    pub turn_timeout_ms: u64,
    pub shutdown_grace_ms: u64,
    pub interaction_timeout_ms: u64,
    pub client_capabilities: AcpClientCapabilitiesConfig,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, CustomAcpProfile>,
}

impl Default for AcpRuntimeConfig {
    fn default() -> Self {
        Self {
            preset: Some(DEFAULT_PRESET.into()),
            agy_binary_path: None,
            gemini_binary_path: None,
            opencode_binary_path: None,
            muse_binary_path: None,
            command: None,
            args: None,
            extra_args: Vec::new(),
            child_env: BTreeMap::new(),
            env_passthrough: Vec::new(),
            default_mode: None,
            config_options: BTreeMap::new(),
            provider_family: None,
            credential_mode: AcpCredentialMode::Auto,
            api_key_fp8: None,
            api_key_scope: None,
            subscription_plan: None,
            subscription_windows: Vec::new(),
            enterprise_pool_key: None,
            handshake_timeout_ms: DEFAULT_HANDSHAKE_TIMEOUT_MS,
            turn_timeout_ms: DEFAULT_TURN_TIMEOUT_MS,
            shutdown_grace_ms: DEFAULT_SHUTDOWN_GRACE_MS,
            interaction_timeout_ms: DEFAULT_INTERACTION_TIMEOUT_MS,
            client_capabilities: AcpClientCapabilitiesConfig::default(),
            profiles: BTreeMap::new(),
        }
    }
}

fn validate_non_empty_no_nul(path: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() || s.contains('\0') {
        return Err(format!(
            "{path}: must be a non-empty string without NUL bytes"
        ));
    }
    Ok(s.to_string())
}

fn validate_argv(path: &str, args: &[String]) -> Result<(), String> {
    for (i, a) in args.iter().enumerate() {
        if a.contains('\0') {
            return Err(format!("{path}[{i}]: must not contain NUL bytes"));
        }
    }
    Ok(())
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

fn is_forbidden_env_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    FORBIDDEN_ENV_KEYS.contains(&upper.as_str())
        || upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
}

fn validate_non_secret_env_map(path: &str, env: &BTreeMap<String, String>) -> Result<(), String> {
    for (k, v) in env {
        if k.trim() != k || !is_valid_env_name(k) {
            return Err(format!("{path}.{k}: invalid environment variable name"));
        }
        if is_forbidden_env_name(k) {
            return Err(format!(
                "{path}.{k}: forbidden loader/shell environment override"
            ));
        }
        if DECLARED_SECRET_ENV_KEYS
            .iter()
            .any(|s| s.eq_ignore_ascii_case(k))
            || should_scrub_env_var(k, &[])
        {
            return Err(format!(
                "{path}.{k}: secret environment variables are forbidden in config (use `imp secret set` / SecretStore)"
            ));
        }
        if v.contains('\0') {
            return Err(format!("{path}.{k}: value must not contain NUL bytes"));
        }
    }
    Ok(())
}

fn validate_env_passthrough(path: &str, keys: &[String]) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(keys.len());
    for (i, raw) in keys.iter().enumerate() {
        let k = raw.trim();
        if !is_valid_env_name(k) {
            return Err(format!(
                "{path}[{i}]: '{raw}' must be an exact POSIX env var name (wildcards forbidden)"
            ));
        }
        if is_forbidden_env_name(k) {
            return Err(format!(
                "{path}[{i}]: '{k}' is a forbidden loader/shell environment variable"
            ));
        }
        if seen.insert(k.to_string()) {
            out.push(k.to_string());
        }
    }
    Ok(out)
}

fn validate_windows(path: &str, windows: &[String]) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(windows.len());
    for (i, w) in windows.iter().enumerate() {
        let slug = validate_identifier_slug("subscription_window", w)
            .map_err(|e| format!("{path}[{i}]: {e}"))?;
        if seen.insert(slug.clone()) {
            out.push(slug);
        }
    }
    Ok(out)
}

fn check_range(path: &str, val: u64, min: u64, max: u64) -> Result<(), String> {
    if !(min..=max).contains(&val) {
        return Err(format!("{path}: {val} must be in {min}..={max}"));
    }
    Ok(())
}

fn overlay_profile_object(existing: &mut Map<String, Value>, patch: &Map<String, Value>) {
    for (pk, pv) in patch {
        match pk.as_str() {
            "env" | "client_capabilities" => {
                if let Value::Object(sub) = pv {
                    let mut base_sub = existing
                        .remove(pk)
                        .and_then(|v| match v {
                            Value::Object(m) => Some(m),
                            _ => None,
                        })
                        .unwrap_or_default();
                    for (sk, sv) in sub {
                        base_sub.insert(sk.clone(), sv.clone());
                    }
                    existing.insert(pk.clone(), Value::Object(base_sub));
                } else {
                    existing.insert(pk.clone(), pv.clone());
                }
            }
            "env_passthrough" => {
                if let Some(arr) = pv.as_array() {
                    if arr.iter().all(Value::is_string) {
                        let mut combined: Vec<Value> = existing
                            .remove(pk)
                            .and_then(|v| match v {
                                Value::Array(a) => Some(a),
                                _ => None,
                            })
                            .unwrap_or_default();
                        for item in arr {
                            if !combined.contains(item) {
                                combined.push(item.clone());
                            }
                        }
                        existing.insert(pk.clone(), Value::Array(combined));
                        continue;
                    }
                }
                existing.insert(pk.clone(), pv.clone());
            }
            _ => {
                existing.insert(pk.clone(), pv.clone());
            }
        }
    }
}

impl AcpRuntimeConfig {
    /// Parses a JSON value into [`AcpRuntimeConfig`] and validates all boundaries (fail-closed).
    pub fn parse_value(value: &Value, base_path: &str) -> Result<Self, String> {
        if !value.is_object() {
            return Err(format!("{base_path}: expected JSON object"));
        }
        let cfg: Self =
            serde_json::from_value(value.clone()).map_err(|e| format!("{base_path}: {e}"))?;
        cfg.validated_at(base_path)
    }

    /// Layers a per-agent / per-session `runtime_config` JSON object on top of this validated
    /// `[plugins.acp]` base config without clobbering plugin-level `profiles`, `*_binary_path`,
    /// `child_env`, `env_passthrough`, `config_options`, `client_capabilities`, or timeouts.
    ///
    /// Fails closed if `override_val` is not a JSON object or any merged field violates schema or
    /// secret/loader-env boundaries.
    pub fn overlay_value(&self, override_val: &Value, base_path: &str) -> Result<Self, String> {
        let Some(ov_obj) = override_val.as_object() else {
            return Err(format!("{base_path}: expected JSON object"));
        };
        if ov_obj.is_empty() {
            return self.clone().validated_at(base_path);
        }
        let mut merged = match serde_json::to_value(self)
            .map_err(|e| format!("{base_path}: serialize base config: {e}"))?
        {
            Value::Object(map) => map,
            _ => Map::new(),
        };

        // If the session explicitly selects a `preset` without providing `command`/`args`, drop
        // any inherited plugin-level direct `command`/`args` override so the chosen preset runs.
        let switches_to_preset = ov_obj.get("preset").is_some_and(|v| !v.is_null());
        if switches_to_preset && !ov_obj.contains_key("command") {
            merged.remove("command");
        }
        if switches_to_preset && !ov_obj.contains_key("args") {
            merged.remove("args");
        }

        for (key, val) in ov_obj {
            match key.as_str() {
                "child_env" | "config_options" | "client_capabilities" => {
                    if let Value::Object(patch) = val {
                        let mut base_map = merged
                            .remove(key)
                            .and_then(|v| match v {
                                Value::Object(m) => Some(m),
                                _ => None,
                            })
                            .unwrap_or_default();
                        for (pk, pv) in patch {
                            base_map.insert(pk.clone(), pv.clone());
                        }
                        merged.insert(key.clone(), Value::Object(base_map));
                    } else {
                        merged.insert(key.clone(), val.clone());
                    }
                }
                "profiles" => {
                    if let Value::Object(patch_profiles) = val {
                        let mut base_profiles = merged
                            .remove(key)
                            .and_then(|v| match v {
                                Value::Object(m) => Some(m),
                                _ => None,
                            })
                            .unwrap_or_default();
                        for (pname, pval) in patch_profiles {
                            if let (Some(Value::Object(existing)), Value::Object(pfields)) =
                                (base_profiles.get_mut(pname), pval)
                            {
                                overlay_profile_object(existing, pfields);
                            } else {
                                base_profiles.insert(pname.clone(), pval.clone());
                            }
                        }
                        merged.insert(key.clone(), Value::Object(base_profiles));
                    } else {
                        merged.insert(key.clone(), val.clone());
                    }
                }
                "env_passthrough" => {
                    if let Some(arr) = val.as_array() {
                        if arr.iter().all(Value::is_string) {
                            let mut combined: Vec<Value> = merged
                                .remove(key)
                                .and_then(|v| match v {
                                    Value::Array(a) => Some(a),
                                    _ => None,
                                })
                                .unwrap_or_default();
                            for item in arr {
                                if !combined.contains(item) {
                                    combined.push(item.clone());
                                }
                            }
                            merged.insert(key.clone(), Value::Array(combined));
                            continue;
                        }
                    }
                    merged.insert(key.clone(), val.clone());
                }
                _ => {
                    merged.insert(key.clone(), val.clone());
                }
            }
        }

        Self::parse_value(&Value::Object(merged), base_path)
    }

    pub fn validated(self) -> Result<Self, String> {
        self.validated_at("plugins.acp")
    }

    pub fn validated_at(mut self, base: &str) -> Result<Self, String> {
        check_range(
            &format!("{base}.handshake_timeout_ms"),
            self.handshake_timeout_ms,
            100,
            MAX_HANDSHAKE_TIMEOUT_MS,
        )?;
        check_range(
            &format!("{base}.turn_timeout_ms"),
            self.turn_timeout_ms,
            100,
            MAX_TURN_TIMEOUT_MS,
        )?;
        check_range(
            &format!("{base}.shutdown_grace_ms"),
            self.shutdown_grace_ms,
            50,
            MAX_SHUTDOWN_GRACE_MS,
        )?;
        check_range(
            &format!("{base}.interaction_timeout_ms"),
            self.interaction_timeout_ms,
            100,
            MAX_INTERACTION_TIMEOUT_MS,
        )?;

        for (field, slot) in [
            ("agy_binary_path", &mut self.agy_binary_path),
            ("gemini_binary_path", &mut self.gemini_binary_path),
            ("opencode_binary_path", &mut self.opencode_binary_path),
            ("muse_binary_path", &mut self.muse_binary_path),
            ("command", &mut self.command),
            ("default_mode", &mut self.default_mode),
        ] {
            if let Some(raw) = slot.as_deref() {
                *slot = Some(validate_non_empty_no_nul(&format!("{base}.{field}"), raw)?);
            }
        }

        if let Some(args) = &self.args {
            validate_argv(&format!("{base}.args"), args)?;
        }
        validate_argv(&format!("{base}.extra_args"), &self.extra_args)?;
        validate_non_secret_env_map(&format!("{base}.child_env"), &self.child_env)?;
        self.env_passthrough =
            validate_env_passthrough(&format!("{base}.env_passthrough"), &self.env_passthrough)?;

        for (k, v) in &self.config_options {
            validate_non_empty_no_nul(&format!("{base}.config_options.{k}"), k)?;
            if !(v.is_string() || v.is_boolean() || v.is_number()) {
                return Err(format!(
                    "{base}.config_options.{k}: expected string, boolean, or number"
                ));
            }
        }

        if let Some(pf) = &self.provider_family {
            self.provider_family = Some(
                validate_identifier_slug("provider_family", pf)
                    .map_err(|e| format!("{base}.provider_family: {e}"))?,
            );
        }
        if let Some(fp) = &self.api_key_fp8 {
            self.api_key_fp8 =
                Some(validate_key_fp8(fp).map_err(|e| format!("{base}.api_key_fp8: {e}"))?);
        }
        if let Some(sc) = &self.api_key_scope {
            self.api_key_scope = Some(
                validate_identifier_slug("api_key_scope", sc)
                    .map_err(|e| format!("{base}.api_key_scope: {e}"))?,
            );
        }
        if let Some(plan) = &self.subscription_plan {
            self.subscription_plan = Some(
                validate_identifier_slug("subscription_plan", plan)
                    .map_err(|e| format!("{base}.subscription_plan: {e}"))?,
            );
        }
        self.subscription_windows = validate_windows(
            &format!("{base}.subscription_windows"),
            &self.subscription_windows,
        )?;
        if let Some(pk) = &self.enterprise_pool_key {
            let trimmed = validate_non_empty_no_nul(&format!("{base}.enterprise_pool_key"), pk)?;
            if trimmed
                .bytes()
                .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
            {
                return Err(format!(
                    "{base}.enterprise_pool_key: must not contain whitespace or control chars"
                ));
            }
            self.enterprise_pool_key = Some(trimmed);
        }
        if let Some(pool) = &self.enterprise_pool_key {
            let pf = self.provider_family.as_deref().unwrap_or("custom");
            effective_bucket_key(
                pf,
                "acp",
                &CredentialBinding::Enterprise {
                    pool_key: pool.clone(),
                    account_id: None,
                },
            )
            .map_err(|e| format!("{base}.enterprise_pool_key: {e}"))?;
        }
        if self.credential_mode == AcpCredentialMode::Enterprise
            && self.enterprise_pool_key.is_none()
        {
            return Err(format!(
                "{base}.enterprise_pool_key: required when credential_mode = \"enterprise\""
            ));
        }

        let mut validated_profiles = BTreeMap::new();
        for (name, mut prof) in self.profiles {
            let pbase = format!("{base}.profiles.{name}");
            let slug =
                validate_identifier_slug("profile", &name).map_err(|e| format!("{pbase}: {e}"))?;
            if BuiltinPreset::parse(&slug).is_some() {
                return Err(format!(
                    "{pbase}: cannot shadow built-in preset '{slug}' (use `{slug}_binary_path` or a distinct profile name)"
                ));
            }
            prof.command = validate_non_empty_no_nul(&format!("{pbase}.command"), &prof.command)?;
            validate_argv(&format!("{pbase}.args"), &prof.args)?;
            validate_non_secret_env_map(&format!("{pbase}.env"), &prof.env)?;
            prof.env_passthrough = validate_env_passthrough(
                &format!("{pbase}.env_passthrough"),
                &prof.env_passthrough,
            )?;
            prof.provider_family =
                validate_identifier_slug("provider_family", &prof.provider_family)
                    .map_err(|e| format!("{pbase}.provider_family: {e}"))?;
            if let Some(dn) = &prof.display_name {
                prof.display_name = Some(validate_non_empty_no_nul(
                    &format!("{pbase}.display_name"),
                    dn,
                )?);
            }
            if let Some(dm) = &prof.default_model {
                prof.default_model = Some(validate_non_empty_no_nul(
                    &format!("{pbase}.default_model"),
                    dm,
                )?);
            }
            if let Some(md) = &prof.default_mode {
                prof.default_mode = Some(validate_non_empty_no_nul(
                    &format!("{pbase}.default_mode"),
                    md,
                )?);
            }
            if let Some(ak) = &prof.api_key_env {
                let k = ak.trim();
                if !is_valid_env_name(k) || is_forbidden_env_name(k) {
                    return Err(format!("{pbase}.api_key_env: invalid env var name '{ak}'"));
                }
                prof.api_key_env = Some(k.to_string());
            }
            prof.subscription_windows = validate_windows(
                &format!("{pbase}.subscription_windows"),
                &prof.subscription_windows,
            )?;
            validated_profiles.insert(slug, prof);
        }
        self.profiles = validated_profiles;

        match &self.preset {
            Some(raw) => {
                let slug = validate_identifier_slug("preset", raw)
                    .map_err(|e| format!("{base}.preset: {e}"))?;
                if BuiltinPreset::parse(&slug).is_none()
                    && !self.profiles.contains_key(&slug)
                    && self.command.is_none()
                {
                    return Err(format!(
                        "{base}.preset: unknown ACP preset '{slug}' (expected built-in agy|gemini|opencode|muse or a key in `profiles`)"
                    ));
                }
                self.preset = Some(slug);
            }
            None if self.command.is_none() => {
                return Err(format!(
                    "{base}: either `preset` or `command` must be specified"
                ));
            }
            None => {}
        }

        Ok(self)
    }

    pub fn builtin_binary_override(&self, preset: BuiltinPreset) -> Option<&str> {
        match preset {
            BuiltinPreset::Agy => self.agy_binary_path.as_deref(),
            BuiltinPreset::Gemini => self.gemini_binary_path.as_deref(),
            BuiltinPreset::Opencode => self.opencode_binary_path.as_deref(),
            BuiltinPreset::Muse => self.muse_binary_path.as_deref(),
        }
    }

    pub fn binary_override_map(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for p in ALL_BUILTIN_PRESETS {
            if let Some(v) = self.builtin_binary_override(*p) {
                out.insert(p.spec().binary_config_key.to_string(), v.to_string());
            }
        }
        out
    }

    /// Lists all 4 built-in Wave 1 presets plus any configured custom `[plugins.acp.profiles.*]`,
    /// annotated with live executable resolution against `search_dirs`.
    pub fn list_presets(&self, search_dirs: &[PathBuf]) -> Vec<AcpPresetSummary> {
        let mut out = Vec::with_capacity(ALL_BUILTIN_PRESETS.len() + self.profiles.len());
        for preset in ALL_BUILTIN_PRESETS {
            let s = preset.spec();
            let cmd = self
                .builtin_binary_override(*preset)
                .unwrap_or(s.binary)
                .to_string();
            let resolved = find_executable_in_dirs(&cmd, search_dirs)
                .map(|p| p.to_string_lossy().into_owned());
            out.push(AcpPresetSummary {
                id: s.id.to_string(),
                display_name: s.display_name.to_string(),
                builtin: true,
                registry_id: Some(s.registry_id.to_string()),
                command: cmd,
                args: s.args.iter().map(|a| (*a).to_string()).collect(),
                env: s
                    .env
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                    .collect(),
                provider_family: s.provider_family.to_string(),
                default_model: s.default_model.map(str::to_string),
                api_key_envs: s
                    .api_key_envs
                    .iter()
                    .map(|(k, _)| (*k).to_string())
                    .collect(),
                login_cmd: s.login_cmd.iter().map(|a| (*a).to_string()).collect(),
                docs_url: Some(s.docs_url.to_string()),
                installed: resolved.is_some(),
                resolved_binary: resolved,
                notes: Some(s.notes.to_string()),
            });
        }
        for (id, p) in &self.profiles {
            let resolved = find_executable_in_dirs(&p.command, search_dirs)
                .map(|path| path.to_string_lossy().into_owned());
            out.push(AcpPresetSummary {
                id: id.clone(),
                display_name: p.display_name.clone().unwrap_or_else(|| id.clone()),
                builtin: false,
                registry_id: None,
                command: p.command.clone(),
                args: p.args.clone(),
                env: p.env.clone(),
                provider_family: p.provider_family.clone(),
                default_model: p.default_model.clone(),
                api_key_envs: p.api_key_env.iter().cloned().collect(),
                login_cmd: Vec::new(),
                docs_url: None,
                installed: resolved.is_some(),
                resolved_binary: resolved,
                notes: None,
            });
        }
        out
    }

    /// Resolves the concrete child command, scrubbed/passthrough environment, client capabilities,
    /// and canonical [`CredentialBinding`] for an opening session.
    pub fn resolve_launch(
        &self,
        spec: &AgentSessionSpec,
        host_salt: &[u8],
        env_lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Result<ResolvedAcpLaunch, String> {
        self.resolve_launch_with_auth(
            spec,
            host_salt,
            env_lookup,
            &|_| ApiKeySource::Environment,
            &|_, _| false,
        )
    }

    /// Resolves launch parameters with explicit API-key provenance (`stored` vs `environment`)
    /// and a lazy CLI-login probe invoked only when `credential_mode = "auto"` sees an ambient
    /// `env:` API key on a built-in preset.
    pub(crate) fn resolve_launch_with_auth(
        &self,
        spec: &AgentSessionSpec,
        host_salt: &[u8],
        env_lookup: &dyn Fn(&str) -> Option<String>,
        secret_source: &dyn Fn(&str) -> ApiKeySource,
        probe_cli_auth: &dyn Fn(BuiltinPreset, &str) -> bool,
    ) -> Result<ResolvedAcpLaunch, String> {
        let mut env = BTreeMap::new();
        let mut passthrough = Vec::new();
        let mut client_capabilities = self.client_capabilities;
        let mut api_key_candidates: Vec<(String, String)> = Vec::new();
        let mut default_model: Option<String> = None;
        let mut default_mode: Option<String> = None;
        let mut default_windows: Vec<String> = Vec::new();

        let (preset_id, builtin_preset, base_cmd, base_args, base_provider) =
            match self.preset.as_deref() {
                Some(id) => {
                    if let Some(bp) = BuiltinPreset::parse(id) {
                        let s = bp.spec();
                        for (k, v) in s.env {
                            env.insert((*k).to_string(), (*v).to_string());
                        }
                        for (k, pf) in s.api_key_envs {
                            passthrough.push((*k).to_string());
                            api_key_candidates.push(((*k).to_string(), (*pf).to_string()));
                        }
                        default_model = s.default_model.map(str::to_string);
                        default_windows = s
                            .default_subscription_windows
                            .iter()
                            .map(|w| (*w).to_string())
                            .collect();
                        let cmd = self
                            .builtin_binary_override(bp)
                            .unwrap_or(s.binary)
                            .to_string();
                        let args: Vec<String> = s.args.iter().map(|a| (*a).to_string()).collect();
                        (
                            s.id.to_string(),
                            Some(bp),
                            cmd,
                            args,
                            s.provider_family.to_string(),
                        )
                    } else if let Some(prof) = self.profiles.get(id) {
                        for (k, v) in &prof.env {
                            env.insert(k.clone(), v.clone());
                        }
                        passthrough.extend(prof.env_passthrough.iter().cloned());
                        if let Some(ak) = &prof.api_key_env {
                            if !passthrough.contains(ak) {
                                passthrough.push(ak.clone());
                            }
                            api_key_candidates.push((ak.clone(), prof.provider_family.clone()));
                        }
                        if let Some(patch) = prof.client_capabilities {
                            client_capabilities = patch.apply(client_capabilities);
                        }
                        default_model = prof.default_model.clone();
                        default_mode = prof.default_mode.clone();
                        default_windows = prof.subscription_windows.clone();
                        (
                            id.to_string(),
                            None,
                            prof.command.clone(),
                            prof.args.clone(),
                            prof.provider_family.clone(),
                        )
                    } else if let Some(cmd) = &self.command {
                        (
                            id.to_string(),
                            None,
                            cmd.clone(),
                            Vec::new(),
                            "custom".to_string(),
                        )
                    } else {
                        return Err(format!("unknown ACP preset '{id}'"));
                    }
                }
                None => {
                    let cmd = self
                        .command
                        .clone()
                        .ok_or_else(|| "ACP launch requires `preset` or `command`".to_string())?;
                    (
                        "custom".to_string(),
                        None,
                        cmd,
                        Vec::new(),
                        "custom".to_string(),
                    )
                }
            };

        let command = self.command.clone().unwrap_or(base_cmd);
        let mut args = self.args.clone().unwrap_or(base_args);
        args.extend(self.extra_args.iter().cloned());

        for (k, v) in &self.child_env {
            env.insert(k.clone(), v.clone());
        }
        for k in &self.env_passthrough {
            if !passthrough.contains(k) {
                passthrough.push(k.clone());
            }
        }

        let mut matched_stored: Option<(String, String, String, ApiKeySource)> = None;
        let mut matched_env: Option<(String, String, String, ApiKeySource)> = None;
        if !self.credential_mode.is_cli_login()
            && self.credential_mode != AcpCredentialMode::Enterprise
        {
            for (k, pf) in &api_key_candidates {
                let Some(val) = env_lookup(k) else {
                    continue;
                };
                let trimmed = val.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let src = secret_source(k);
                let entry = (k.clone(), pf.clone(), trimmed.to_string(), src);
                match src {
                    ApiKeySource::Stored if matched_stored.is_none() => {
                        matched_stored = Some(entry);
                        break;
                    }
                    ApiKeySource::Environment if matched_env.is_none() => {
                        matched_env = Some(entry);
                    }
                    _ => {}
                }
            }
        }
        let matched_api_env = matched_stored.or(matched_env);

        let windows = if !self.subscription_windows.is_empty() {
            self.subscription_windows.clone()
        } else if !default_windows.is_empty() {
            default_windows
        } else {
            vec!["rolling".into()]
        };

        let subscription_account =
            scoped_subscription_account(&preset_id, spec.account_id.as_deref())?;

        let (credential, allow_api_keys, stored_only_api_keys) = match self.credential_mode {
            AcpCredentialMode::ApiKey => {
                let Some((_, _, ref secret, _)) = matched_api_env else {
                    let expected: Vec<&str> =
                        api_key_candidates.iter().map(|(k, _)| k.as_str()).collect();
                    let hint = if expected.is_empty() {
                        "configure `api_key_env` and store a matching key via `imp secret set <KEY> --plugin acp`".to_string()
                    } else {
                        format!(
                            "store one of [{}] via `imp secret set <KEY> --plugin acp`",
                            expected.join(", ")
                        )
                    };
                    return Err(format!(
                        "ACP preset '{preset_id}' configured with credential_mode = \"api_key\" \
                         requires a real API key ({hint}); `api_key_fp8` alone is insufficient. \
                         Refusing to fall back to cached CLI OAuth login."
                    ));
                };
                let key_fp8 = match &self.api_key_fp8 {
                    Some(fp) => fp.clone(),
                    None => compute_key_fp8(host_salt, secret)?,
                };
                (
                    CredentialBinding::ApiKey {
                        key_fp8,
                        scope: self.api_key_scope.clone(),
                    },
                    true,
                    false,
                )
            }
            AcpCredentialMode::CliLogin | AcpCredentialMode::Subscription => (
                CredentialBinding::Subscription {
                    account_id: subscription_account,
                    plan_tier: self.subscription_plan.clone(),
                    windows,
                },
                false,
                false,
            ),
            AcpCredentialMode::Enterprise => {
                let pool_key = self.enterprise_pool_key.clone().ok_or_else(|| {
                    "enterprise_pool_key required for credential_mode = \"enterprise\"".to_string()
                })?;
                (
                    CredentialBinding::Enterprise {
                        pool_key,
                        account_id: spec.account_id.clone(),
                    },
                    false,
                    false,
                )
            }
            AcpCredentialMode::Auto => {
                let api_src = matched_api_env.as_ref().map(|(_, _, _, src)| *src);
                let cli_authed = match (api_src, builtin_preset) {
                    (Some(ApiKeySource::Environment), Some(bp)) => probe_cli_auth(bp, &command),
                    (None, Some(bp)) if self.enterprise_pool_key.is_some() => {
                        probe_cli_auth(bp, &command)
                    }
                    _ => false,
                };
                match (
                    select_effective_credential(RuntimeCredentialMode::Auto, api_src, cli_authed),
                    &matched_api_env,
                ) {
                    (Some(EffectiveCredentialMode::ApiKey), Some((_, _, secret, src))) => {
                        let key_fp8 = match &self.api_key_fp8 {
                            Some(fp) => fp.clone(),
                            None => compute_key_fp8(host_salt, secret)?,
                        };
                        (
                            CredentialBinding::ApiKey {
                                key_fp8,
                                scope: self.api_key_scope.clone(),
                            },
                            true,
                            *src == ApiKeySource::Stored,
                        )
                    }
                    _ => {
                        if let Some(pool_key) =
                            self.enterprise_pool_key.as_ref().filter(|_| !cli_authed)
                        {
                            (
                                CredentialBinding::Enterprise {
                                    pool_key: pool_key.clone(),
                                    account_id: spec.account_id.clone(),
                                },
                                false,
                                false,
                            )
                        } else {
                            (
                                CredentialBinding::Subscription {
                                    account_id: subscription_account,
                                    plan_tier: self.subscription_plan.clone(),
                                    windows,
                                },
                                false,
                                false,
                            )
                        }
                    }
                }
            }
        };

        let mut scrubbed_set = BTreeSet::new();
        if !allow_api_keys {
            for k in DECLARED_SECRET_ENV_KEYS {
                scrubbed_set.insert((*k).to_string());
            }
            scrubbed_set.insert("GOOGLE_API_KEY".to_string());
            for (k, _) in &api_key_candidates {
                scrubbed_set.insert(k.clone());
            }
        } else if stored_only_api_keys {
            for (k, _) in &api_key_candidates {
                if secret_source(k) == ApiKeySource::Environment {
                    scrubbed_set.insert(k.clone());
                }
            }
        }
        if !scrubbed_set.is_empty() {
            passthrough.retain(|k| !scrubbed_set.contains(k));
        }

        let active_api_env = if allow_api_keys {
            matched_api_env
        } else {
            None
        };
        let provider_family = self
            .provider_family
            .clone()
            .or_else(|| {
                if base_provider == "opencode" {
                    active_api_env.as_ref().map(|(_, pf, _, _)| pf.clone())
                } else {
                    None
                }
            })
            .unwrap_or(base_provider);

        let effective_model = spec
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(default_model);

        Ok(ResolvedAcpLaunch {
            preset_id,
            builtin_preset,
            command,
            args,
            env,
            env_passthrough: passthrough,
            scrubbed_api_key_envs: scrubbed_set.into_iter().collect(),
            provider_family,
            default_model: effective_model,
            default_mode: self.default_mode.clone().or(default_mode),
            config_options: self.config_options.clone(),
            credential_mode: self.credential_mode,
            credential,
            matched_api_key_env: active_api_env.map(|(k, _, _, _)| k),
            client_capabilities,
            handshake_timeout_ms: self.handshake_timeout_ms,
            turn_timeout_ms: self.turn_timeout_ms,
            shutdown_grace_ms: self.shutdown_grace_ms,
            interaction_timeout_ms: self.interaction_timeout_ms,
        })
    }
}

/// Resolved, validated launch parameters for an ACP v1 child session.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAcpLaunch {
    pub preset_id: String,
    pub builtin_preset: Option<BuiltinPreset>,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub env_passthrough: Vec<String>,
    pub scrubbed_api_key_envs: Vec<String>,
    pub provider_family: String,
    pub default_model: Option<String>,
    pub default_mode: Option<String>,
    pub config_options: BTreeMap<String, Value>,
    pub credential_mode: AcpCredentialMode,
    pub credential: CredentialBinding,
    pub matched_api_key_env: Option<String>,
    pub client_capabilities: AcpClientCapabilitiesConfig,
    pub handshake_timeout_ms: u64,
    pub turn_timeout_ms: u64,
    pub shutdown_grace_ms: u64,
    pub interaction_timeout_ms: u64,
}

/// Builds an isolated per-preset subscription account slug (`<preset>.<account>`) so distinct ACP
/// presets (`agy`, `gemini`, `opencode`, `muse`, custom) never collide inside
/// `acp:sub:<account>:<window>`.
pub fn scoped_subscription_account(
    preset_id: &str,
    account_id: Option<&str>,
) -> Result<String, String> {
    let preset = validate_identifier_slug("preset", preset_id)?;
    let raw_acct = account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let acct = validate_identifier_slug("account_id", raw_acct)?;
    let prefix = format!("{preset}.");
    if acct.starts_with(&prefix) {
        return Ok(acct);
    }
    let max_acct = 64usize.saturating_sub(prefix.len());
    if max_acct == 0 {
        return Err(format!(
            "preset slug '{preset}' leaves no room for subscription account suffix"
        ));
    }
    let trimmed_acct = if acct.len() > max_acct {
        &acct[..max_acct]
    } else {
        &acct
    };
    validate_identifier_slug(
        "subscription.account_id",
        &format!("{prefix}{trimmed_acct}"),
    )
}

/// Extracts `[groups.config_schema]` directly from `packages/acp/plugin.toml` (single source of
/// truth shared with `AgentRuntimeDescriptor.config_schema`).
pub fn runtime_config_schema_from_manifest(plugin_toml: &str) -> Result<Value, String> {
    let doc: toml::Value =
        toml::from_str(plugin_toml).map_err(|e| format!("parse plugin.toml: {e}"))?;
    let schema_toml = doc
        .get("groups")
        .and_then(toml::Value::as_array)
        .and_then(|g| g.first())
        .and_then(|g| g.get("config_schema"))
        .ok_or_else(|| "packages/acp/plugin.toml missing groups[0].config_schema".to_string())?;
    serde_json::to_value(schema_toml).map_err(|e| format!("convert config_schema to JSON: {e}"))
}

/// Extracts `[setup]` directly from `packages/acp/plugin.toml`.
/// Parses and validates the canonical `[setup]` section via `core::plugin::parse_plugin_manifest_str`.
pub fn manifest_setup_from_toml(plugin_toml: &str) -> Result<ManifestSetup, String> {
    let (spec, _) = parse_plugin_manifest_str(
        "packages/acp/plugin.toml",
        Path::new("packages/acp"),
        plugin_toml,
        None,
    )
    .map_err(|e| format!("parse plugin.toml: {e}"))?;
    spec.setup
        .ok_or_else(|| "packages/acp/plugin.toml: missing [setup] section".into())
}

/// Sparse default config JSON object for `AgentRuntimeDescriptor.default_config`.
///
/// Kept as `{}` (every field in `[groups.config_schema]` is optional and carries its default) so
/// `AgentRegistry` composition only forwards explicitly configured overrides and never clobbers
/// hot-reloaded `[plugins.acp]` defaults (timeouts, `client_capabilities`, `preset`, `profiles`)
/// layered inside `AcpRuntime::open_session`.
pub fn default_runtime_config_value() -> Value {
    Value::Object(Map::new())
}

/// Collects ambient declared API key names without copying or storing plaintext values.
pub fn ambient_present_secret_keys(
    setup: &ManifestSetup,
    env_lookup: &dyn Fn(&str) -> Option<String>,
) -> BTreeSet<String> {
    setup
        .secrets
        .iter()
        .filter(|s| {
            env_lookup(s.effective_env_var())
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
        })
        .map(|s| s.key.clone())
        .collect()
}

/// Convenience helper returning ambient `PATH` directories for default preset probes.
pub fn default_search_dirs() -> Vec<PathBuf> {
    ambient_path_dirs()
}

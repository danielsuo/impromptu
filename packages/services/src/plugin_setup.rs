//! Platform-wide `plugin.toml [setup]` readiness evaluator (`PluginSetupState`), `DoorClass::OneWay`
//! binary install/uninstall executor with receipt tracking (`setup_receipts.json`), 1:1 deduped
//! auto-clearing `INBOX_KIND_SETUP_REQUIRED` Store `Inbox` cards, and shared write-only setup/secret
//! API handlers.

mod auth;
mod loopback;
mod onboarding;
mod providers;
mod sealed;
mod verify;
pub(crate) use providers::parse_cli_status_stdout;
pub use auth::{
    api_cancel_setup_auth, api_get_setup_auth_status, api_setup_auth_action,
    api_setup_auth_callback, AuthCompleteHook, HttpSetupAuthBody, HttpSetupAuthCallbackBody,
    HttpSetupAuthCancelBody, HttpSetupAuthCancelQuery, SetupAuthAction, SetupAuthCallbackMode,
    SetupAuthCallbackOptions, SetupAuthCallbackResponse, SetupAuthChallenge, SetupAuthExecOptions,
    SetupAuthExecRequest, SetupAuthManager, SetupAuthResponse, SetupAuthSessionState,
    SetupAuthSessionView, DEFAULT_AUTH_SESSION_TTL,
};
pub use loopback::{
    is_reserved_loopback_port, validate_callback_url, validate_oob_code,
    verify_bound_listener_owner, LoopbackCallbackBinding, SetupAuthCallbackError,
    ValidatedCallback, CALLBACK_BIND_RETRY_MAX, CALLBACK_EXCHANGE_WAIT, CALLBACK_REPLAY_TIMEOUT,
    E_CALLBACK_ALREADY_REDEEMED, E_CALLBACK_EXPIRED, E_CALLBACK_FORBIDDEN, E_CALLBACK_HOST_DENIED,
    E_CALLBACK_INVALID_STATE, E_CALLBACK_LISTENER_GONE, E_CALLBACK_LOCKED, E_CALLBACK_MALFORMED,
    E_CALLBACK_NOT_FOUND, E_CALLBACK_OAUTH_ERROR, E_CALLBACK_PARAM_DENIED,
    E_CALLBACK_PATH_MISMATCH, E_CALLBACK_PORT_MISMATCH, E_CALLBACK_SCHEME_DENIED,
    E_CALLBACK_STATE_MISMATCH, MAX_CALLBACK_ATTEMPTS, MAX_CALLBACK_BODY_BYTES,
    MAX_CALLBACK_CODE_BYTES, MAX_CALLBACK_PATH_BYTES, MAX_CALLBACK_RESPONSE_DRAIN_BYTES,
    MAX_CALLBACK_STATE_BYTES, MAX_CALLBACK_URL_BYTES, MAX_OOB_CODE_BYTES,
    MIN_CALLBACK_STATE_BYTES, MIN_OOB_CODE_BYTES, RESERVED_LOOPBACK_PORTS,
};
pub use providers::{
    api_update_provider_models, apply_active_default_model, canonicalize_provider_model_id,
    default_provider_model, expand_models_list_url, is_derived_acp_provider,
    parse_discovered_models_json, pick_report_default_model, provider_models_path,
    validate_acp_config_patch, HttpSetupModelsBody, ProviderCustomCommandView, ProviderModelEntry,
    ProviderModelSource, SetupModelsAction, SetupModelsResponse, MAX_CUSTOM_MODELS_PER_PROVIDER,
    MAX_DISCOVERED_MODELS_PER_PROVIDER, PROVIDER_MODELS_FILENAME,
};
use providers::{
    evaluate_generic_acp_command, is_generic_acp_spec, probe_acp_preset_cli_auth,
    provider_auth_requires_terminal, provider_presentation, read_custom_command_view,
    resolve_provider_models,
};
pub use sealed::{
    api_setup_auth_callback_sealed, api_setup_secret_set_sealed, SealedAuthCallbackPayload,
    SealedCommandMeta, SealedSecretScope, SealedSecretSetPayload, MAX_SEALED_CALLBACK_CT_BYTES,
    MAX_SEALED_SECRET_CT_BYTES, OP_SETUP_AUTH_CALLBACK_SEALED, OP_SETUP_SECRET_SET_SEALED,
};
pub use onboarding::{
    audit_provider_onboarding, check_secret_format_hint, evaluate_onboarding_freshness,
    is_harness_provider, is_harness_provider_contracts, is_headless_host_env,
    manifest_default_enabled, parse_iso_date_ymd, resolve_credential_mode,
    validate_setup_onboarding, ApiAccessStatus, AutoDetectedAuthSource, CliAccessStatus,
    CredentialMode, EffectiveAccess, OnboardingFreshness, OnboardingFreshnessStatus,
    SetupAutoDetect, SetupOnboardingReport, SetupStepStatus, SetupStepView,
    MAX_PROBE_EXTRA_HEADERS, ONBOARDING_FRESHNESS_MAX_AGE_DAYS, ONBOARDING_FUTURE_SKEW_DAYS,
    PROVIDER_CONTRACTS,
};
pub use verify::{
    api_verify_plugin_setup, append_builtin_setup_entries, execute_setup_verify,
    insert_registered_builtin_setup_specs, is_blocked_probe_host, is_blocked_probe_ip,
    load_merged_config_root, parse_and_validate_probe_url, reconcile_setup_entries_with_overlay,
    HttpSetupVerifyBody, ReqwestVerifyTransport, SetupVerifyCheck, SetupVerifyOptions,
    SetupVerifyRequest, SetupVerifyResponse, SetupVerifyStatus, SetupVerifyTarget,
    SetupVerifyTrack, SystemDnsResolver, VerifyDnsResolver, VerifyHttpError, VerifyHttpRequest,
    VerifyHttpTransport, VerifyRpcFn, DEFAULT_VERIFY_CONNECT_TIMEOUT, DEFAULT_VERIFY_TIMEOUT,
    MAX_VERIFY_TIMEOUT,
};
use onboarding::{
    annotate_secret_auth_flags, api_key_mode_missing_secret_gate, auth_alt_keys_satisfied,
    build_dual_track_projection, build_onboarding_report, matches_identity_pattern,
    OnboardingInputs,
};

use crate::inbox::{
    canonical_inbox_tags, AttentionReason, InboxItemKind, InboxItemStatus, InboxNode,
    INBOX_KIND_SETUP_REQUIRED, SETUP_REQUIRED_EVENT, SETUP_RESOLVED_EVENT,
};
use crate::secrets::{
    ensure_private_dir, find_on_path, is_executable_file, validate_secret_key, write_atomic_0600,
    OneWayGate, PluginSecretStatus, SecretMetadata, SecretScope, SecretStore, SecretStoreHealth,
    SetSecretOptions,
};
use crate::local_io::child::{
    run_command_pgid, scrub_std_child_env, ChildProcessGroup, CommandRunOutcome,
};
use impromptu_core::tool::ChildStdio;
use impromptu_core::plugin::validate::is_shell_wrapper_cmd;
use impromptu_core::plugin::{
    validate_plugin_name, ManifestSetup, PluginSpec, SetupAuthDecl, SetupAuthProbeFormat,
    SetupBinaryDecl, SetupOsRecipes, SetupRecipe,
};
use impromptu_core::redact::{is_sensitive_key_name, redact_secrets, REDACTED};
use impromptu_core::state::{
    epoch_now_ms, Caller, CommitError, CommitOp, Node, NodeQuery, Precondition, StoreBackend,
    StoreBackendExt,
};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

thread_local! {
    static ACTIVE_PROBE_CANCEL: RefCell<Option<CancellationToken>> = const { RefCell::new(None) };
}

struct ProbeCancelGuard {
    prev: Option<CancellationToken>,
}

impl ProbeCancelGuard {
    fn enter(cancel: Option<&CancellationToken>) -> Self {
        let prev = ACTIVE_PROBE_CANCEL.with(|slot| slot.replace(cancel.cloned()));
        Self { prev }
    }
}

impl Drop for ProbeCancelGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_PROBE_CANCEL.with(|slot| {
            slot.replace(prev);
        });
    }
}

fn active_probe_cancel_token() -> Option<CancellationToken> {
    ACTIVE_PROBE_CANCEL.with(|slot| slot.borrow().clone())
}

fn probe_cancelled(cancel: Option<&CancellationToken>) -> bool {
    cancel.is_some_and(CancellationToken::is_cancelled)
}

pub const SETUP_RECEIPTS_FILENAME: &str = "setup_receipts.json";
pub const SETUP_INBOX_TAG_PREFIX: &str = "setup_plugin:";
const RECEIPTS_SCHEMA_VERSION: u32 = 1;
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const DEFAULT_RECIPE_TIMEOUT: Duration = Duration::from_secs(300);

/// Closed 6-state readiness status of a plugin declaring `[setup]`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum PluginSetupState {
    Ready,
    NeedsBinary,
    Outdated,
    NeedsAuth,
    NeedsSecret,
    Error,
}

impl PluginSetupState {
    pub const ALL: [Self; 6] = [
        Self::Ready,
        Self::NeedsBinary,
        Self::Outdated,
        Self::NeedsAuth,
        Self::NeedsSecret,
        Self::Error,
    ];

    pub const fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::NeedsBinary => "needs_binary",
            Self::Outdated => "outdated",
            Self::NeedsAuth => "needs_auth",
            Self::NeedsSecret => "needs_secret",
            Self::Error => "error",
        }
    }

    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::NeedsBinary => "Needs CLI",
            Self::Outdated => "Update Required",
            Self::NeedsAuth => "Sign In Required",
            Self::NeedsSecret => "Secret Required",
            Self::Error => "Setup Error",
        }
    }
}

impl std::fmt::Display for PluginSetupState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Human-previewable descriptor of a `DoorClass::OneWay` install or uninstall recipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupRecipeView {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    pub command: String,
    pub uses_shell: bool,
    pub door: DoorClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_bin: Option<String>,
    pub prerequisite_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
}

/// Evaluated status of one `[[setup.requires_binaries]]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BinarySetupStatus {
    pub name: String,
    pub binary: String,
    pub optional: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub any_of: Option<String>,
    pub state: PluginSetupState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_uninstall_instructions: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub installed_by_imp: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_recipe_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub install_recipes: Vec<SetupRecipeView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uninstall_recipes: Vec<SetupRecipeView>,
}

const fn default_auth_door() -> DoorClass {
    DoorClass::TwoWay
}

/// Evaluated status of `[setup.auth]` (CLI sign-in/sign-out is reversible `DoorClass::TwoWay`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AuthSetupStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub authenticated: bool,
    pub satisfied_by_secret: bool,
    #[serde(default = "default_auth_door")]
    pub door: DoorClass,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_terminal: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub device_login_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logout_cmd: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub satisfies_secrets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// Complete write-only readiness report for a single plugin (never contains plaintext secrets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PluginSetupReport {
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort_order: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backing_plugin: Option<String>,
    pub enabled: bool,
    #[serde(default)]
    pub default_enabled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_harness_provider: bool,
    pub has_setup: bool,
    pub state: PluginSetupState,
    pub badge: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_any_binary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<BinarySetupStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthSetupStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<PluginSecretStatus>,
    #[serde(default)]
    pub cli_access: CliAccessStatus,
    #[serde(default)]
    pub api_access: ApiAccessStatus,
    #[serde(default)]
    pub both_configured: bool,
    #[serde(default)]
    pub credential_mode: CredentialMode,
    #[serde(default)]
    pub effective_access: EffectiveAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precedence_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onboarding: Option<SetupOnboardingReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_command: Option<ProviderCustomCommandView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ProviderModelEntry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub models_exposed: bool,
    pub checked_at_ms: i64,
}

/// Persistent receipt recorded when Impromptu installs a binary with `DoorClass::OneWay` approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstallReceipt {
    pub plugin: String,
    pub binary: String,
    pub os: String,
    pub recipe_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manager: Option<String>,
    pub uses_shell: bool,
    pub installed_by_imp: bool,
    pub installed_at_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptFile {
    schema_version: u32,
    receipts: Vec<InstallReceipt>,
}

/// Read-only binary probe result (`DoorClass::Read`, never installs or mutates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinaryProbeOutcome {
    Missing,
    Found { path: String, version_output: String },
    Error(String),
}

/// Read-only authentication probe result (`DoorClass::Read`, never opens a browser).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthProbeOutcome {
    Authenticated { detail: Option<String> },
    Unauthenticated { detail: Option<String> },
    Error(String),
}

/// Side-effect-free probe interface (`DoorClass::Read`) for evaluating `PluginSetupState`.
pub trait SetupProbe: Send + Sync {
    fn target_os(&self) -> &'static str {
        SetupOsRecipes::current_os()
    }
    fn has_binary(&self, binary: &str) -> bool;
    fn probe_binary(&self, decl: &SetupBinaryDecl, override_path: Option<&str>) -> BinaryProbeOutcome;
    fn probe_auth(&self, plugin: &str, decl: &SetupAuthDecl) -> AuthProbeOutcome;
    /// Returns `true` when this probe can evaluate `[setup.auth] probe_rpc` before spawning.
    fn has_rpc_auth_probe(&self) -> bool {
        false
    }
}

/// Optional callback resolving `[setup.auth] probe_rpc = "..."` against a live plugin host.
pub type RpcAuthProbeFn =
    Arc<dyn Fn(&str, &str) -> AuthProbeOutcome + Send + Sync>;

/// Production read-only host prober (direct `argv` only, scrubbed env, `<= 3s` timeout).
#[derive(Clone, Default)]
pub struct HostSetupProbe {
    rpc_probe: Option<RpcAuthProbeFn>,
}

impl HostSetupProbe {
    pub fn new() -> Self {
        Self { rpc_probe: None }
    }

    pub fn with_rpc_probe(mut self, f: RpcAuthProbeFn) -> Self {
        self.rpc_probe = Some(f);
        self
    }
}

impl SetupProbe for HostSetupProbe {
    fn has_binary(&self, binary: &str) -> bool {
        find_on_path(binary.trim()).is_some()
    }

    fn probe_binary(
        &self,
        decl: &SetupBinaryDecl,
        override_path: Option<&str>,
    ) -> BinaryProbeOutcome {
        let resolved = match override_path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(custom) => {
                let p = PathBuf::from(custom);
                if p.components().count() > 1 {
                    if fs::symlink_metadata(&p).is_err() {
                        return BinaryProbeOutcome::Missing;
                    }
                    if !is_executable_file(&p) {
                        return BinaryProbeOutcome::Error(format!(
                            "configured binary path '{}' is not an executable file",
                            redact_secrets(custom)
                        ));
                    }
                    p
                } else {
                    match find_on_path(custom) {
                        Some(found) => found,
                        None => return BinaryProbeOutcome::Missing,
                    }
                }
            }
            None => match find_on_path(decl.effective_binary()) {
                Some(p) => p,
                None => return BinaryProbeOutcome::Missing,
            },
        };
        let args = decl.effective_version_args();
        match run_readonly_probe(&resolved, &args, PROBE_TIMEOUT) {
            Ok((code, stdout, stderr)) => {
                let combined = merge_probe_output(&stdout, &stderr);
                if code != 0 && combined.is_empty() {
                    return BinaryProbeOutcome::Error(format!(
                        "'{}' exited with status {code}",
                        resolved.display()
                    ));
                }
                BinaryProbeOutcome::Found {
                    path: resolved.display().to_string(),
                    version_output: combined,
                }
            }
            Err(e) => BinaryProbeOutcome::Error(redact_secrets(&e)),
        }
    }

    fn has_rpc_auth_probe(&self) -> bool {
        self.rpc_probe.is_some()
    }

    fn probe_auth(&self, plugin: &str, decl: &SetupAuthDecl) -> AuthProbeOutcome {
        if let Some(ref rpc) = decl.probe_rpc {
            return match &self.rpc_probe {
                Some(f) => f(plugin, rpc),
                None => probe_acp_preset_cli_auth(plugin, decl).unwrap_or_else(|| {
                    AuthProbeOutcome::Unauthenticated {
                        detail: Some(format!("sign-in not yet verified via '{rpc}'")),
                    }
                }),
            };
        }
        let Some((prog, args)) = decl.probe_cmd.split_first() else {
            return AuthProbeOutcome::Unauthenticated { detail: None };
        };
        if !is_valid_binary_override(prog)
            || args.iter().any(|a| a.bytes().any(|b| b < 0x20 || b == 0x7f))
            || is_shell_wrapper_cmd(&decl.probe_cmd)
        {
            return AuthProbeOutcome::Error(format!(
                "configured auth probe command for '{}' is invalid or uses a shell wrapper",
                redact_secrets(plugin)
            ));
        }
        let prog_path = Path::new(prog);
        let exe = if prog_path.components().count() > 1 {
            if !is_executable_file(prog_path) {
                return AuthProbeOutcome::Error(format!(
                    "configured auth probe binary '{}' is not an executable file",
                    redact_secrets(prog)
                ));
            }
            prog_path.to_path_buf()
        } else {
            let Some(found) = find_on_path(prog) else {
                return AuthProbeOutcome::Unauthenticated {
                    detail: Some(format!("auth probe binary '{prog}' not found on PATH")),
                };
            };
            found
        };
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let (code, stdout, stderr) = match run_readonly_probe(&exe, &arg_refs, PROBE_TIMEOUT) {
            Ok(res) => res,
            Err(e) => return AuthProbeOutcome::Error(redact_secrets(&e)),
        };
        match decl.probe_format {
            Some(SetupAuthProbeFormat::Json) => {
                evaluate_json_auth_probe(code, &stdout, &stderr, decl.ok_json_path.as_deref())
            }
            Some(SetupAuthProbeFormat::ExitCode) | None => {
                if code == 0 {
                    AuthProbeOutcome::Authenticated { detail: None }
                } else {
                    let msg = merge_probe_output(&stdout, &stderr);
                    AuthProbeOutcome::Unauthenticated {
                        detail: (!msg.is_empty()).then_some(msg),
                    }
                }
            }
        }
    }
}

/// Evaluates a JSON reply from `[setup.auth] probe_rpc` (e.g. `agent_runtime/auth_status`) for the
/// CLI-login track into an [`AuthProbeOutcome`], redacting any optional `detail` string.
pub fn evaluate_rpc_auth_probe_value(
    val: &Value,
    ok_json_path: Option<&str>,
) -> AuthProbeOutcome {
    evaluate_rpc_probe_value(val, ok_json_path, true)
}

/// Shared RPC JSON probe evaluator for both CLI-track (`cli_track = true`) and API-track
/// (`cli_track = false`) checks. On the CLI track, when `ok_json_path` is omitted or
/// `"authenticated"` and the runtime emits a boolean `cli_authenticated` field (e.g. `acp`,
/// `claude`, `codex`), `cli_authenticated` is authoritative so an API-key-only runtime never
/// falsely reports an active CLI login (while preserving `mode == "enterprise"` readiness).
pub(super) fn evaluate_rpc_probe_value(
    val: &Value,
    ok_json_path: Option<&str>,
    cli_track: bool,
) -> AuthProbeOutcome {
    let detail = val
        .get("detail")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets);
    let norm_path = ok_json_path.map(str::trim).filter(|s| !s.is_empty());
    if cli_track && matches!(norm_path, None | Some("authenticated")) {
        if let Some(cli_ok) = val.get("cli_authenticated").and_then(Value::as_bool) {
            let enterprise_ok = val.get("mode").and_then(Value::as_str) == Some("enterprise")
                && val.get("authenticated").and_then(Value::as_bool) == Some(true);
            return if cli_ok || enterprise_ok {
                AuthProbeOutcome::Authenticated { detail }
            } else {
                AuthProbeOutcome::Unauthenticated {
                    detail: detail.or_else(|| Some("CLI login is not authenticated".into())),
                }
            };
        }
    }
    if let Some(path) = norm_path {
        return if json_path_is_truthy(val, path) {
            AuthProbeOutcome::Authenticated { detail }
        } else {
            AuthProbeOutcome::Unauthenticated {
                detail: detail.or_else(|| Some(format!("auth probe field '{path}' is not truthy"))),
            }
        };
    }
    for field in ["authenticated", "ok", "valid", "loggedIn"] {
        if let Some(flag) = val.get(field).and_then(Value::as_bool) {
            return if flag {
                AuthProbeOutcome::Authenticated { detail }
            } else {
                AuthProbeOutcome::Unauthenticated { detail }
            };
        }
    }
    AuthProbeOutcome::Error("RPC auth probe returned an unexpected JSON shape".into())
}

pub(super) fn json_path_is_truthy(val: &Value, path: &str) -> bool {
    let target = path.split('.').try_fold(val, |cur, seg| cur.get(seg));
    match target {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Number(n)) => n.as_i64() != Some(0),
        _ => false,
    }
}

fn evaluate_json_auth_probe(
    code: i32,
    stdout: &str,
    stderr: &str,
    ok_json_path: Option<&str>,
) -> AuthProbeOutcome {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return if code == 0 && ok_json_path.is_none() {
            AuthProbeOutcome::Authenticated { detail: None }
        } else {
            let msg = redact_secrets(stderr.trim());
            AuthProbeOutcome::Unauthenticated { detail: (!msg.is_empty()).then_some(msg) }
        };
    }
    let val: Value = match serde_json::from_str(trimmed) {
        Ok(v) => v,
        Err(e) => {
            if code != 0 && providers::parse_cli_status_stdout(trimmed) == Some(false) {
                return AuthProbeOutcome::Unauthenticated {
                    detail: Some(redact_secrets(trimmed)),
                };
            }
            return AuthProbeOutcome::Error(format!(
                "auth probe returned invalid JSON: {}",
                redact_secrets(&e.to_string())
            ));
        }
    };
    if let Some(path) = ok_json_path.map(str::trim).filter(|s| !s.is_empty()) {
        return if json_path_is_truthy(&val, path) {
            AuthProbeOutcome::Authenticated { detail: None }
        } else {
            AuthProbeOutcome::Unauthenticated {
                detail: Some(format!("auth probe field '{path}' is not truthy")),
            }
        };
    }
    if code == 0 {
        AuthProbeOutcome::Authenticated { detail: None }
    } else {
        AuthProbeOutcome::Unauthenticated { detail: None }
    }
}

fn merge_probe_output(stdout: &str, stderr: &str) -> String {
    let raw = if !stdout.trim().is_empty() { stdout.trim() } else { stderr.trim() };
    let first_line = raw.lines().next().unwrap_or("").trim();
    let capped: String = first_line.chars().take(240).collect();
    redact_secrets(&capped)
}

fn spawn_bounded_pipe_drain<R: Read + Send + 'static>(
    pipe: Option<R>,
) -> (Arc<Mutex<Vec<u8>>>, std::sync::mpsc::Receiver<()>) {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let Some(mut reader) = pipe else {
        let _ = tx.send(());
        return (buf, rx);
    };
    let out = Arc::clone(&buf);
    let _ = std::thread::Builder::new().name("imp-probe-drain".into()).spawn(move || {
        let mut chunk = [0u8; 4096];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let mut g = impromptu_core::lock_or_recover(&out);
                    let rem = (64 * 1024usize).saturating_sub(g.len());
                    g.extend_from_slice(&chunk[..n.min(rem)]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        let _ = tx.send(());
    });
    (buf, rx)
}

pub(super) fn run_readonly_probe(
    program: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<(i32, String, String), String> {
    let cancel = active_probe_cancel_token();
    run_readonly_probe_with_cancel(program, args, timeout, cancel.as_ref())
}

fn run_readonly_probe_with_cancel(
    program: &Path,
    args: &[&str],
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<(i32, String, String), String> {
    if probe_cancelled(cancel) {
        return Err(format!("probe '{}' cancelled", program.display()));
    }
    let mut cmd = Command::new(program);
    cmd.args(args);
    scrub_std_child_env(&mut cmd, &[]);
    let mut group = ChildProcessGroup::spawn_with_stdio(
        cmd, true, Some(ChildStdio::Null), Some(ChildStdio::Piped), Some(ChildStdio::Piped),
    )
    .map_err(|e| format!("spawn '{}': {e}", program.display()))?;
    let (_, stdout, stderr) = group.take_std_pipes();
    let (out_buf, out_done) = spawn_bounded_pipe_drain(stdout);
    let (err_buf, err_done) = spawn_bounded_pipe_drain(stderr);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if probe_cancelled(cancel) {
            group.kill_group();
            let _ = group.wait();
            group.disarm();
            return Err(format!("probe '{}' cancelled", program.display()));
        }
        match group.try_wait().map_err(|e| format!("wait '{}': {e}", program.display()))? {
            Some(st) => break st,
            None if Instant::now() >= deadline => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                return Err(format!(
                    "probe '{}' timed out after {}ms",
                    program.display(),
                    timeout.as_millis()
                ));
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    group.kill_group();
    group.disarm();
    let finish = |buf: Arc<Mutex<Vec<u8>>>, done: std::sync::mpsc::Receiver<()>| {
        loop {
            if probe_cancelled(cancel) {
                return Err(format!("probe '{}' cancelled", program.display()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let step = if cancel.is_some() {
                remaining.min(Duration::from_millis(10))
            } else {
                remaining
            };
            match done.recv_timeout(step) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            }
        }
        Ok(String::from_utf8_lossy(&impromptu_core::lock_or_recover(&buf)).into_owned())
    };
    Ok((status.code().unwrap_or(1), finish(out_buf, out_done)?, finish(err_buf, err_done)?))
}

/// Output of a `DoorClass::OneWay` install or uninstall command execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRecipeOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Executor interface for `DoorClass::OneWay` install/uninstall recipes.
pub trait RecipeExecutor: Send + Sync {
    fn execute(
        &self,
        recipe: &SetupRecipe,
        timeout: Duration,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RawRecipeOutput, String>> + Send + '_>,
    >;
}

/// Production recipe executor running inside a scrubbed `ChildProcessGroup` (zero plugin secrets).
#[derive(Debug, Default, Clone, Copy)]
pub struct HostRecipeExecutor;

impl RecipeExecutor for HostRecipeExecutor {
    fn execute(
        &self,
        recipe: &SetupRecipe,
        timeout: Duration,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RawRecipeOutput, String>> + Send + '_>,
    > {
        let recipe = recipe.clone();
        Box::pin(async move {
            let mut cmd = if let Some(ref sh) = recipe.shell {
                #[cfg(windows)]
                let mut c = {
                    let mut c = Command::new("cmd");
                    c.args(["/C", sh]);
                    c
                };
                #[cfg(not(windows))]
                let c = {
                    let mut c = Command::new("/bin/sh");
                    c.args(["-c", sh]);
                    c
                };
                c
            } else {
                let (prog, args) = recipe
                    .cmd
                    .split_first()
                    .ok_or_else(|| format!("recipe '{}' has empty command", recipe.id))?;
                let mut c = Command::new(prog);
                c.args(args);
                c
            };
            scrub_std_child_env(&mut cmd, &[]);
            match run_command_pgid(cmd, None, timeout, None)
                .await
                .map_err(|e| format!("run recipe '{}': {e}", recipe.id))?
            {
                CommandRunOutcome::Exited { code, stdout, stderr } => Ok(RawRecipeOutput {
                    exit_code: code,
                    stdout: redact_secrets(&String::from_utf8_lossy(&stdout)),
                    stderr: redact_secrets(&String::from_utf8_lossy(&stderr)),
                }),
                CommandRunOutcome::TimedOut => {
                    Err(format!("recipe '{}' timed out after {}s", recipe.id, timeout.as_secs()))
                }
                CommandRunOutcome::Cancelled => Err(format!("recipe '{}' cancelled", recipe.id)),
            }
        })
    }
}

/// Request to execute a `DoorClass::OneWay` binary install recipe.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SetupInstallRequest {
    pub binary: String,
    #[serde(default)]
    pub recipe_id: Option<String>,
    pub gate: OneWayGate,
    #[serde(default)]
    pub dry_run: bool,
}

/// Request to execute a `DoorClass::OneWay` binary uninstall recipe (receipt-matched by default).
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SetupUninstallRequest {
    pub binary: String,
    #[serde(default)]
    pub recipe_id: Option<String>,
    pub gate: OneWayGate,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub dry_run: bool,
}

/// Result of a `DoorClass::OneWay` binary install or uninstall operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RecipeActionResult {
    pub plugin: String,
    pub binary: String,
    pub action: String,
    pub recipe: SetupRecipeView,
    pub executed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<InstallReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<PluginSetupReport>,
}

/// Outcome of synchronizing a plugin's 1:1 `INBOX_KIND_SETUP_REQUIRED` Store card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupInboxSyncOutcome {
    Opened(String),
    Updated(String),
    Unchanged(String),
    Resolved(Vec<String>),
    Noop,
}

/// Evaluates `PluginSetupState` purely through read-only `probe` + `secret_store` metadata (never
/// auto-executes install, uninstall, or login commands).
pub fn evaluate_plugin_setup(
    spec: &PluginSpec,
    enabled: bool,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
) -> PluginSetupReport {
    evaluate_plugin_setup_with_cancel(spec, enabled, secret_store, probe, None)
}

/// Evaluates `PluginSetupState` with an optional cooperative shutdown [`CancellationToken`].
/// When `cancel` fires, active `HostSetupProbe` subprocess groups are killed and reaped promptly,
/// and any remaining binary/auth probes are skipped.
pub(crate) fn evaluate_plugin_setup_with_cancel(
    spec: &PluginSpec,
    enabled: bool,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
    cancel: Option<&CancellationToken>,
) -> PluginSetupReport {
    let _cancel_guard = ProbeCancelGuard::enter(cancel);
    let checked_at_ms = epoch_now_ms();
    let default_enabled = manifest_default_enabled(spec);
    let harness_provider = is_harness_provider(spec);
    let Some(ref setup) = spec.setup else {
        return ready_report(&spec.name, enabled, default_enabled, harness_provider, false, checked_at_ms);
    };
    if setup.is_empty() {
        return ready_report(&spec.name, enabled, default_enabled, harness_provider, false, checked_at_ms);
    }
    if probe_cancelled(cancel) {
        let mut rep = ready_report(
            &spec.name,
            enabled,
            default_enabled,
            harness_provider,
            true,
            checked_at_ms,
        );
        rep.state = PluginSetupState::Error;
        rep.badge = PluginSetupState::Error.badge_label().into();
        rep.summary = format!("Plugin '{}' setup check cancelled", spec.name);
        return rep;
    }
    if let Err(e) = validate_setup_onboarding(&spec.name, setup) {
        let mut rep =
            ready_report(&spec.name, enabled, default_enabled, harness_provider, true, checked_at_ms);
        rep.state = PluginSetupState::Error;
        rep.badge = PluginSetupState::Error.badge_label().into();
        rep.summary = redact_secrets(&e);
        rep.next_action = Some(format!("Fix [setup] in plugin '{}' manifest", spec.name));
        rep.cli_access.declared = setup.auth.is_some();
        rep.api_access.declared = !setup.secrets.is_empty();
        return rep;
    }
    let credential_mode = match resolve_credential_mode(spec) {
        Ok(mode) => mode,
        Err(e) => {
            let mut rep = ready_report(
                &spec.name,
                enabled,
                default_enabled,
                harness_provider,
                true,
                checked_at_ms,
            );
            rep.state = PluginSetupState::Error;
            rep.badge = PluginSetupState::Error.badge_label().into();
            rep.summary = redact_secrets(&e);
            rep.next_action = Some(format!(
                "Set [plugins.{}].credential_mode to one of: auto, cli_login, api_key, subscription, enterprise",
                spec.name
            ));
            rep.cli_access.declared = setup.auth.is_some();
            rep.api_access.declared = !setup.secrets.is_empty();
            return rep;
        }
    };
    let generic_acp = is_generic_acp_spec(spec);
    let custom_command = generic_acp.then(|| read_custom_command_view(spec));
    let models_res = if harness_provider {
        resolve_provider_models(spec, secret_store.state_dir())
    } else {
        Ok(Vec::new())
    };
    let (models, models_err) = match models_res {
        Ok(list) => (list, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let meta = |binaries_ready: bool| ReportMeta {
        plugin: &spec.name,
        enabled,
        default_enabled,
        is_harness_provider: harness_provider,
        setup,
        binaries_ready,
        credential_mode,
        headless_or_remote: is_headless_host_env(),
        custom_command: custom_command.as_ref(),
        models: &models,
        checked_at_ms,
    };
    if let Some(e) = models_err {
        let msg = redact_secrets(&e);
        return build_report(
            meta(false),
            PluginSetupState::Error,
            format!("Plugin '{}' provider model catalog check failed: {msg}", spec.name),
            Some(format!(
                "Inspect or remove {} and refresh provider setup.",
                PROVIDER_MODELS_FILENAME
            )),
            Vec::new(),
            None,
            Vec::new(),
        );
    }

    let receipts = match load_receipts(secret_store.state_dir()) {
        Ok(store) => store,
        Err(e) => {
            let msg = redact_secrets(&e);
            return build_report(
                meta(false),
                PluginSetupState::Error,
                format!("Plugin '{}' setup receipt store check failed: {msg}", spec.name),
                Some(format!("Run `imp status --check` or `imp pkg setup {}`", spec.name)),
                Vec::new(),
                None,
                Vec::new(),
            );
        }
    };
    let os = probe.target_os();
    let mut binaries: Vec<BinarySetupStatus> = Vec::with_capacity(setup.requires_binaries.len());
    for decl in &setup.requires_binaries {
        if probe_cancelled(cancel) {
            return build_report(
                meta(false),
                PluginSetupState::Error,
                format!("Plugin '{}' setup check cancelled", spec.name),
                None,
                binaries,
                None,
                Vec::new(),
            );
        }
        binaries.push(evaluate_binary(spec, decl, os, &receipts, probe));
    }
    if probe_cancelled(cancel) {
        return build_report(
            meta(false),
            PluginSetupState::Error,
            format!("Plugin '{}' setup check cancelled", spec.name),
            None,
            binaries,
            None,
            Vec::new(),
        );
    }
    let binary_gate = if generic_acp {
        let (cmd_bins, gate) =
            evaluate_generic_acp_command(spec, setup.docs_url.as_ref(), probe);
        binaries = cmd_bins;
        gate
    } else {
        resolve_binary_gate(&spec.name, setup, &binaries)
    };
    let binaries_ready = binary_gate.is_none();

    let secrets = match secret_store.inspect_plugin_secrets(&spec.name, setup) {
        Ok(list) => list,
        Err(e) => {
            let msg = redact_secrets(&e);
            return build_report(
                meta(binaries_ready),
                PluginSetupState::Error,
                format!("Plugin '{}' secret check failed: {msg}", spec.name),
                Some(format!("Run `imp status --check` or `imp pkg setup {}`", spec.name)),
                binaries,
                None,
                Vec::new(),
            );
        }
    };

    let allow_secret_for_auth =
        !matches!(credential_mode, CredentialMode::CliLogin | CredentialMode::Subscription);
    let allow_auth_for_secret = credential_mode != CredentialMode::ApiKey;

    if let Some((bin_state, summary, next)) = binary_gate {
        let auth = setup.auth.as_ref().map(|a| {
            let resolved = resolve_auth_decl(a, spec, &setup.requires_binaries);
            unprobed_auth_status(&spec.name, &resolved, &secrets, allow_secret_for_auth)
        });
        return build_report(
            meta(false),
            bin_state,
            summary,
            Some(next),
            binaries,
            auth,
            secrets,
        );
    }

    let mut auth_satisfied_keys: BTreeSet<&str> = BTreeSet::new();
    let mut auth_status: Option<AuthSetupStatus> = None;
    if let Some(ref auth_decl) = setup.auth {
        if probe_cancelled(cancel) {
            return build_report(
                meta(true),
                PluginSetupState::Error,
                format!("Plugin '{}' setup check cancelled", spec.name),
                None,
                binaries,
                None,
                secrets,
            );
        }
        let alt_keys_satisfied =
            allow_secret_for_auth && auth_alt_keys_satisfied(auth_decl, &secrets);
        let resolved_auth = resolve_auth_decl(auth_decl, spec, &setup.requires_binaries);

        let (ast, gate_err) = evaluate_auth(&spec.name, &resolved_auth, alt_keys_satisfied, probe);
        if probe_cancelled(cancel) {
            return build_report(
                meta(true),
                PluginSetupState::Error,
                format!("Plugin '{}' setup check cancelled", spec.name),
                None,
                binaries,
                Some(ast),
                secrets,
            );
        }
        if (allow_auth_for_secret && ast.authenticated) || ast.satisfied_by_secret {
            for sk in &auth_decl.satisfies_secrets {
                auth_satisfied_keys.insert(sk.as_str());
            }
        }
        auth_status = Some(ast);
        let defer_to_api_key =
            !allow_auth_for_secret && !auth_decl.satisfies_secrets.is_empty();
        // Custom ACP binaries in `auto` mode may manage their own local/stdio auth when no live
        // RPC auth probe is attached; `api_key` and `cli_login` modes remain strictly gated.
        let allow_generic_acp_self_auth = generic_acp
            && credential_mode == CredentialMode::Auto
            && !probe.has_rpc_auth_probe();
        if let Some((st, summary, next)) = gate_err.filter(|(st, _, _)| {
            !(defer_to_api_key
                || (allow_generic_acp_self_auth && *st == PluginSetupState::NeedsAuth))
        }) {
            return build_report(
                meta(true),
                st,
                summary,
                Some(next),
                binaries,
                auth_status,
                secrets,
            );
        }
    }

    for sec in &secrets {
        if sec.optional || sec.present || auth_satisfied_keys.contains(sec.key.as_str()) {
            continue;
        }
        let summary = if sec.grant_required {
            format!(
                "Plugin '{}' requires an explicit share grant (or dedicated key) for secret '{}'",
                spec.name, sec.key
            )
        } else {
            format!("Plugin '{}' requires secret '{}'", spec.name, sec.key)
        };
        let next = format!("Run `imp secret set {} --pkg {}`", sec.key, spec.name);
        return build_report(
            meta(true),
            PluginSetupState::NeedsSecret,
            summary,
            Some(next),
            binaries,
            auth_status,
            secrets,
        );
    }

    if let Some((st, summary, next)) = api_key_mode_missing_secret_gate(
        &spec.name,
        credential_mode,
        setup.auth.as_ref(),
        &secrets,
    ) {
        return build_report(meta(true), st, summary, Some(next), binaries, auth_status, secrets);
    }

    build_report(
        meta(true),
        PluginSetupState::Ready,
        format!("Plugin '{}' is ready", spec.name),
        None,
        binaries,
        auth_status,
        secrets,
    )
}

fn ready_report(
    plugin: &str,
    enabled: bool,
    default_enabled: bool,
    is_harness_provider: bool,
    has_setup: bool,
    ts: i64,
) -> PluginSetupReport {
    let pres = if is_harness_provider { provider_presentation(plugin) } else { None };
    PluginSetupReport {
        plugin: plugin.to_string(),
        display_name: pres.map(|p| p.display_name.to_string()),
        sort_order: pres.map(|p| p.sort_order),
        transport: pres.and_then(|p| p.transport.map(str::to_string)),
        backing_plugin: pres.and_then(|p| p.backing_plugin.map(str::to_string)),
        enabled,
        default_enabled,
        is_harness_provider,
        has_setup,
        state: PluginSetupState::Ready,
        badge: PluginSetupState::Ready.badge_label().into(),
        summary: format!("Plugin '{plugin}' is ready"),
        next_action: None,
        require_any_binary: false,
        binaries: Vec::new(),
        auth: None,
        secrets: Vec::new(),
        cli_access: CliAccessStatus::default(),
        api_access: ApiAccessStatus::default(),
        both_configured: false,
        credential_mode: CredentialMode::Auto,
        effective_access: EffectiveAccess::Unconfigured,
        precedence_note: None,
        onboarding: None,
        custom_command: None,
        models: Vec::new(),
        models_exposed: false,
        checked_at_ms: ts,
    }
}

struct ReportMeta<'a> {
    plugin: &'a str,
    enabled: bool,
    default_enabled: bool,
    is_harness_provider: bool,
    setup: &'a ManifestSetup,
    binaries_ready: bool,
    credential_mode: CredentialMode,
    headless_or_remote: bool,
    custom_command: Option<&'a ProviderCustomCommandView>,
    models: &'a [ProviderModelEntry],
    checked_at_ms: i64,
}

fn build_report(
    meta: ReportMeta<'_>,
    state: PluginSetupState,
    summary: String,
    next_action: Option<String>,
    binaries: Vec<BinarySetupStatus>,
    auth: Option<AuthSetupStatus>,
    mut secrets: Vec<PluginSecretStatus>,
) -> PluginSetupReport {
    annotate_secret_auth_flags(
        &mut secrets,
        auth.as_ref(),
        meta.credential_mode != CredentialMode::ApiKey,
    );
    let dual = build_dual_track_projection(
        meta.setup,
        auth.as_ref(),
        &secrets,
        meta.credential_mode,
        meta.headless_or_remote,
    );
    let onboarding = build_onboarding_report(&OnboardingInputs {
        setup: meta.setup,
        is_harness_provider: meta.is_harness_provider,
        state,
        binaries_ready: meta.binaries_ready,
        binaries: &binaries,
        auth: auth.as_ref(),
        secrets: &secrets,
        credential_mode: meta.credential_mode,
        checked_at_ms: meta.checked_at_ms,
    });
    let pres = if meta.is_harness_provider {
        provider_presentation(meta.plugin)
    } else {
        None
    };
    let models = meta.models.to_vec();
    let models_exposed =
        meta.enabled && state == PluginSetupState::Ready && models.iter().any(|m| m.enabled);
    PluginSetupReport {
        plugin: meta.plugin.to_string(),
        display_name: pres.map(|p| p.display_name.to_string()),
        sort_order: pres.map(|p| p.sort_order),
        transport: pres.and_then(|p| p.transport.map(str::to_string)),
        backing_plugin: pres.and_then(|p| p.backing_plugin.map(str::to_string)),
        enabled: meta.enabled,
        default_enabled: meta.default_enabled,
        is_harness_provider: meta.is_harness_provider,
        has_setup: true,
        state,
        badge: state.badge_label().into(),
        summary: redact_secrets(&summary),
        next_action: next_action.map(|s| redact_secrets(&s)),
        require_any_binary: meta.setup.require_any_binary,
        binaries,
        auth,
        secrets,
        cli_access: dual.cli_access,
        api_access: dual.api_access,
        both_configured: dual.both_configured,
        credential_mode: dual.credential_mode,
        effective_access: dual.effective_access,
        precedence_note: dual.precedence_note,
        onboarding,
        custom_command: meta.custom_command.cloned(),
        models,
        models_exposed,
        checked_at_ms: meta.checked_at_ms,
    }
}

/// Applies an HTTP/session remote-client hint to a report so remote browsers recommend
/// `device_login_cmd` even when the host itself has a local desktop display.
pub fn apply_remote_auth_hint(report: &mut PluginSetupReport, remote_session: bool) {
    if remote_session && report.cli_access.has_device_login {
        report.cli_access.device_auth_recommended = true;
    }
}

fn rank_recipe_views(recipes: &[SetupRecipe], probe: &dyn SetupProbe) -> Vec<SetupRecipeView> {
    let mut views: Vec<SetupRecipeView> = recipes
        .iter()
        .map(|r| {
            let prereq_ok = r.requires_bin.as_deref().is_none_or(|b| probe.has_binary(b));
            SetupRecipeView {
                id: r.id.clone(),
                label: r.label.clone(),
                manager: r.manager.clone(),
                command: r.display_command(),
                uses_shell: r.uses_shell(),
                door: DoorClass::OneWay,
                requires_bin: r.requires_bin.clone(),
                prerequisite_present: prereq_ok,
                docs_url: r.docs_url.clone(),
            }
        })
        .collect();
    // Prefer available direct-argv package managers over piped shell installers.
    views.sort_by_key(|v| (!v.prerequisite_present, v.uses_shell));
    views
}

pub(super) fn lookup_config_value<'a>(spec: &'a PluginSpec, key: &str) -> Option<&'a Value> {
    spec.config
        .get(key)
        .or_else(|| spec.group_configs.get(&spec.name).and_then(|g| g.config.get(key)))
        .or_else(|| spec.group_configs.values().find_map(|g| g.config.get(key)))
}

pub(super) fn lookup_config_string<'a>(spec: &'a PluginSpec, key: &str) -> Option<&'a str> {
    lookup_config_value(spec, key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn is_valid_binary_override(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.starts_with('-')
        && !raw.bytes().any(|b| b < 0x20 || b == 0x7f)
        && !is_shell_wrapper_cmd(&[raw.to_string()])
}

fn evaluate_binary(
    spec: &PluginSpec,
    decl: &SetupBinaryDecl,
    os: &str,
    receipts: &[InstallReceipt],
    probe: &dyn SetupProbe,
) -> BinarySetupStatus {
    let plugin = spec.name.as_str();
    let bin = decl.effective_binary().to_string();
    let override_path = decl
        .config_key
        .as_deref()
        .and_then(|k| lookup_config_string(spec, k));
    let receipt = receipts
        .iter()
        .find(|r| r.plugin == plugin && r.binary == bin && r.installed_by_imp);
    let install_recipes = rank_recipe_views(decl.install.for_os(os), probe);
    let uninstall_recipes = rank_recipe_views(decl.uninstall.for_os(os), probe);

    let (state, resolved_path, detected_version, diagnostic) =
        match probe.probe_binary(decl, override_path) {
            BinaryProbeOutcome::Missing => (
                PluginSetupState::NeedsBinary,
                None,
                None,
                Some(format!("binary '{bin}' not found on PATH")),
            ),
            BinaryProbeOutcome::Error(err) => {
                (PluginSetupState::Error, None, None, Some(redact_secrets(&err)))
            }
            BinaryProbeOutcome::Found { path, version_output } => {
                check_found_binary(&bin, decl, path, &version_output)
            }
        };

    BinarySetupStatus {
        name: decl.name.clone(),
        binary: bin,
        optional: decl.optional,
        any_of: decl.any_of.clone(),
        state,
        resolved_path,
        detected_version,
        min_version: decl.min_version.clone(),
        docs_url: decl.docs_url.clone(),
        manual_uninstall_instructions: decl.manual_uninstall_instructions.clone(),
        installed_by_imp: receipt.is_some(),
        installed_recipe_id: receipt.map(|r| r.recipe_id.clone()),
        diagnostic,
        install_recipes,
        uninstall_recipes,
    }
}

fn check_found_binary(
    bin: &str,
    decl: &SetupBinaryDecl,
    path: String,
    version_output: &str,
) -> (PluginSetupState, Option<String>, Option<String>, Option<String>) {
    if let Some(ref id_pat) = decl.identity_match {
        if !matches_identity_pattern(version_output, id_pat) {
            return (
                PluginSetupState::Error,
                Some(path.clone()),
                None,
                Some(format!(
                    "binary '{bin}' at '{path}' failed identity check (output did not match expected tool)"
                )),
            );
        }
    }

    let extracted = match extract_semver(version_output, decl.version_regex.as_deref()) {
        Ok(v) => v,
        Err(e) => return (PluginSetupState::Error, Some(path), None, Some(e)),
    };
    let detected_str = extracted.as_ref().map(ToString::to_string);

    if let Some(ref min_raw) = decl.min_version {
        let Ok(min_ver) = Version::parse(min_raw.trim()) else {
            return (
                PluginSetupState::Error,
                Some(path),
                detected_str,
                Some(format!("invalid min_version '{min_raw}' for '{bin}'")),
            );
        };
        let Some(det) = extracted else {
            return (
                PluginSetupState::Error,
                Some(path),
                None,
                Some(format!(
                    "could not parse SemVer from '{bin}' output ('{}') to verify >= {min_ver}",
                    redact_secrets(version_output)
                )),
            );
        };
        if det < min_ver {
            return (
                PluginSetupState::Outdated,
                Some(path),
                Some(det.to_string()),
                Some(format!("binary '{bin}' version {det} is older than required {min_ver}")),
            );
        }
    }

    (PluginSetupState::Ready, Some(path), detected_str, None)
}

/// Strict SemVer 2.0.0 version (`MAJOR.MINOR.PATCH[-prerelease][+build]`) with RFC §11 ordering
/// (release > prerelease; numeric prerelease identifiers compare numerically before alphanumeric;
/// `+build` metadata is preserved in formatting and ignored in precedence).
#[derive(Debug, Clone)]
struct Version {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<PreIdent>,
    raw: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PreIdent {
    Num(u64),
    Alpha(String),
}

impl Ord for PreIdent {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            (Self::Num(_), Self::Alpha(_)) => std::cmp::Ordering::Less,
            (Self::Alpha(_), Self::Num(_)) => std::cmp::Ordering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreIdent {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for Version {}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch)).then_with(
            || match (self.pre.is_empty(), other.pre.is_empty()) {
                (true, true) => std::cmp::Ordering::Equal,
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            },
        )
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.raw)
    }
}

impl Version {
    fn parse(raw: &str) -> Result<Self, ()> {
        let parse_num = |p: &str| -> Result<u64, ()> {
            if p.is_empty() || (p.len() > 1 && p.starts_with('0')) || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            p.parse::<u64>().map_err(|_| ())
        };
        let (no_build, build) = match raw.split_once('+') {
            Some((a, b)) => (a, Some(b)),
            None => (raw, None),
        };
        if let Some(b) = build {
            if b.is_empty() || b.split('.').any(|s| s.is_empty() || !s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')) {
                return Err(());
            }
        }
        let (core, pre_raw) = match no_build.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (no_build, None),
        };
        let mut parts = core.split('.');
        let (Some(maj), Some(min), Some(pat), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(());
        };
        let (major, minor, patch) = (parse_num(maj)?, parse_num(min)?, parse_num(pat)?);
        let mut pre = Vec::new();
        if let Some(pr) = pre_raw {
            if pr.is_empty() {
                return Err(());
            }
            for seg in pr.split('.') {
                if seg.is_empty() || !seg.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-') {
                    return Err(());
                }
                if seg.bytes().all(|c| c.is_ascii_digit()) {
                    pre.push(PreIdent::Num(parse_num(seg)?));
                } else {
                    pre.push(PreIdent::Alpha(seg.to_string()));
                }
            }
        }
        Ok(Self { major, minor, patch, pre, raw: raw.to_string() })
    }
}

/// Scans `s` in O(n) (zero regex / zero ReDoS) for the first valid SemVer 2.0.0 token
/// `MAJOR.MINOR.PATCH[-prerelease][+build]`.
fn scan_first_semver(s: &str) -> Option<Version> {
    let bytes = s.as_bytes();
    let is_ver_tail = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+');
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() && (i == 0 || !bytes[i - 1].is_ascii_digit()) {
            let mut end = i;
            while end < bytes.len() && is_ver_tail(bytes[end]) {
                end += 1;
            }
            let tok = s[i..end].trim_end_matches(['.', '-', '+']);
            if let Ok(v) = Version::parse(tok) {
                return Some(v);
            }
            i = end;
        } else {
            i += 1;
        }
    }
    None
}

fn extract_semver(output: &str, custom_pattern: Option<&str>) -> Result<Option<Version>, String> {
    let Some(pat) = custom_pattern else {
        return Ok(scan_first_semver(output));
    };
    let anchor = pat.split(['(', '\\', '[']).next().unwrap_or("").trim_start_matches('^');
    if anchor.is_empty() {
        return Ok(scan_first_semver(output));
    }
    let Some(idx) = output.find(anchor) else {
        return Ok(None);
    };
    Ok(scan_first_semver(&output[idx + anchor.len()..]))
}

fn resolve_binary_gate(
    plugin: &str,
    setup: &ManifestSetup,
    binaries: &[BinarySetupStatus],
) -> Option<(PluginSetupState, String, String)> {
    let next = format!("Run `imp pkg setup {plugin}`");
    // 1. Standalone required binaries (`!optional && any_of.is_none()`).
    for b in binaries.iter().filter(|b| !b.optional && b.any_of.is_none()) {
        if !b.state.is_ready() {
            let summary = match b.state {
                PluginSetupState::NeedsBinary => {
                    format!("Plugin '{plugin}' requires CLI binary '{}' ({})", b.binary, b.name)
                }
                PluginSetupState::Outdated => format!(
                    "Plugin '{plugin}' binary '{}' is outdated (detected {}, requires >= {})",
                    b.binary,
                    b.detected_version.as_deref().unwrap_or("unknown"),
                    b.min_version.as_deref().unwrap_or("unknown"),
                ),
                _ => format!(
                    "Plugin '{plugin}' binary '{}' check failed: {}",
                    b.binary,
                    b.diagnostic.as_deref().unwrap_or("probe error")
                ),
            };
            return Some((b.state, summary, next));
        }
    }

    // 2. Named `any_of` groups (at least 1 healthy binary required per group, even if all entries
    // are individually `optional = true`).
    let mut groups: BTreeMap<&str, Vec<&BinarySetupStatus>> = BTreeMap::new();
    for b in binaries {
        if let Some(ref g) = b.any_of {
            groups.entry(g.as_str()).or_default().push(b);
        }
    }
    for (group, members) in groups {
        if let Some((st, msg)) = evaluate_any_of_group(plugin, Some(group), &members) {
            return Some((st, msg, next));
        }
    }

    // 3. Top-level `require_any_binary = true` across all `requires_binaries` (including all-optional sets).
    if setup.require_any_binary && !binaries.is_empty() {
        let refs: Vec<&BinarySetupStatus> = binaries.iter().collect();
        if let Some((st, msg)) = evaluate_any_of_group(plugin, None, &refs) {
            return Some((st, msg, next));
        }
    }
    None
}

fn evaluate_any_of_group(
    plugin: &str,
    group: Option<&str>,
    members: &[&BinarySetupStatus],
) -> Option<(PluginSetupState, String)> {
    if members.iter().any(|b| b.state.is_ready()) {
        return None;
    }
    let names: Vec<&str> = members.iter().map(|b| b.binary.as_str()).collect();
    let joined = names.join(", ");
    let scope_lbl = match group {
        Some(g) => format!("group '{g}' ({joined})"),
        None => format!("one of [{joined}]"),
    };
    if let Some(out) = members.iter().find(|b| b.state == PluginSetupState::Outdated) {
        return Some((
            PluginSetupState::Outdated,
            format!(
                "Plugin '{plugin}' requires {scope_lbl}; found '{}' {} (< {})",
                out.binary,
                out.detected_version.as_deref().unwrap_or("unknown"),
                out.min_version.as_deref().unwrap_or("unknown")
            ),
        ));
    }
    if let Some(err) = members.iter().find(|b| b.state == PluginSetupState::Error) {
        return Some((
            PluginSetupState::Error,
            format!(
                "Plugin '{plugin}' requires {scope_lbl}; '{}' failed: {}",
                err.binary,
                err.diagnostic.as_deref().unwrap_or("probe error")
            ),
        ));
    }
    Some((
        PluginSetupState::NeedsBinary,
        format!("Plugin '{plugin}' requires at least one installed binary from {scope_lbl}"),
    ))
}

fn unprobed_auth_status(
    plugin: &str,
    decl: &SetupAuthDecl,
    secrets: &[PluginSecretStatus],
    allow_secret_for_auth: bool,
) -> AuthSetupStatus {
    let sat = allow_secret_for_auth && auth_alt_keys_satisfied(decl, secrets);
    AuthSetupStatus {
        label: decl.label.clone(),
        authenticated: false,
        satisfied_by_secret: sat,
        door: DoorClass::TwoWay,
        requires_terminal: provider_auth_requires_terminal(plugin),
        login_cmd: decl.login_cmd.clone(),
        device_login_cmd: decl.device_login_cmd.clone(),
        logout_cmd: decl.logout_cmd.clone(),
        satisfies_secrets: decl.satisfies_secrets.clone(),
        docs_url: decl.docs_url.clone(),
        help: decl.help.clone(),
        diagnostic: None,
    }
}

fn substitute_binary_override(
    argv: &mut [String],
    spec: &PluginSpec,
    requires_binaries: &[SetupBinaryDecl],
) {
    let Some(prog) = argv.first().map(String::as_str) else {
        return;
    };
    let override_path = requires_binaries.iter().find_map(|bin| {
        if bin.effective_binary() != prog {
            return None;
        }
        bin.config_key
            .as_deref()
            .and_then(|k| lookup_config_string(spec, k))
    });
    if let Some(custom) = override_path.filter(|c| is_valid_binary_override(c)) {
        argv[0] = custom.to_string();
    }
}

/// Substitutes validated `[[setup.requires_binaries]].config_key` override paths consistently
/// across `probe_cmd`, `login_cmd`, `device_login_cmd`, and `logout_cmd` whenever `argv[0]` names
/// that binary (e.g. `[plugins.claude].binary_path`).
pub(super) fn resolve_auth_decl<'a>(
    decl: &'a SetupAuthDecl,
    spec: &PluginSpec,
    requires_binaries: &[SetupBinaryDecl],
) -> std::borrow::Cow<'a, SetupAuthDecl> {
    let mut cloned = decl.clone();
    substitute_binary_override(&mut cloned.probe_cmd, spec, requires_binaries);
    substitute_binary_override(&mut cloned.login_cmd, spec, requires_binaries);
    substitute_binary_override(&mut cloned.device_login_cmd, spec, requires_binaries);
    substitute_binary_override(&mut cloned.logout_cmd, spec, requires_binaries);
    for preset in cloned.presets.values_mut() {
        substitute_binary_override(&mut preset.login_cmd, spec, requires_binaries);
        substitute_binary_override(&mut preset.device_login_cmd, spec, requires_binaries);
    }
    if cloned == *decl {
        std::borrow::Cow::Borrowed(decl)
    } else {
        std::borrow::Cow::Owned(cloned)
    }
}

fn evaluate_auth(
    plugin: &str,
    decl: &SetupAuthDecl,
    alt_keys_satisfied: bool,
    probe: &dyn SetupProbe,
) -> (AuthSetupStatus, Option<(PluginSetupState, String, String)>) {
    let outcome = probe.probe_auth(plugin, decl);
    let mut base = AuthSetupStatus {
        label: decl.label.clone(),
        authenticated: false,
        satisfied_by_secret: alt_keys_satisfied,
        door: DoorClass::TwoWay,
        requires_terminal: provider_auth_requires_terminal(plugin),
        login_cmd: decl.login_cmd.clone(),
        device_login_cmd: decl.device_login_cmd.clone(),
        logout_cmd: decl.logout_cmd.clone(),
        satisfies_secrets: decl.satisfies_secrets.clone(),
        docs_url: decl.docs_url.clone(),
        help: decl.help.clone(),
        diagnostic: None,
    };
    let next = if !decl.login_cmd.is_empty() {
        format!("Run `{}` or `imp pkg setup {plugin}`", decl.login_cmd.join(" "))
    } else {
        format!("Run `imp pkg setup {plugin}`")
    };
    match outcome {
        AuthProbeOutcome::Authenticated { detail } => {
            base.authenticated = true;
            base.diagnostic = detail.map(|d| redact_secrets(&d));
            (base, None)
        }
        AuthProbeOutcome::Unauthenticated { detail } => {
            base.diagnostic = detail.map(|d| redact_secrets(&d));
            if alt_keys_satisfied {
                return (base, None);
            }
            let summary = if decl.satisfies_secrets.is_empty() {
                format!("Plugin '{plugin}' requires authentication")
            } else {
                format!(
                    "Plugin '{plugin}' requires sign-in or API key ({})",
                    decl.satisfies_secrets.join(", ")
                )
            };
            (base, Some((PluginSetupState::NeedsAuth, summary, next)))
        }
        AuthProbeOutcome::Error(err) => {
            let clean = redact_secrets(&err);
            base.diagnostic = Some(clean.clone());
            if alt_keys_satisfied {
                return (base, None);
            }
            (
                base,
                Some((
                    PluginSetupState::Error,
                    format!("Plugin '{plugin}' auth probe failed: {clean}"),
                    next,
                )),
            )
        }
    }
}

fn receipt_lock(state_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut g = map.lock().unwrap_or_else(|e| e.into_inner());
    g.entry(state_dir.to_path_buf()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

pub fn receipts_path(state_dir: &Path) -> PathBuf {
    state_dir.join(SETUP_RECEIPTS_FILENAME)
}

pub fn load_receipts(state_dir: &Path) -> Result<Vec<InstallReceipt>, String> {
    let path = receipts_path(state_dir);
    let lk = receipt_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    load_receipts_unlocked(&path)
}

fn load_receipts_unlocked(path: &Path) -> Result<Vec<InstallReceipt>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let meta = fs::symlink_metadata(path).map_err(|e| format!("stat {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink receipt file {}", path.display()));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let parsed: ReceiptFile = serde_json::from_str(&raw)
        .map_err(|e| format!("invalid setup receipts {}: {e}", path.display()))?;
    if parsed.schema_version != RECEIPTS_SCHEMA_VERSION {
        return Err(format!(
            "unsupported setup_receipts schema_version {}",
            parsed.schema_version
        ));
    }
    Ok(parsed.receipts)
}

fn upsert_receipt(state_dir: &Path, receipt: InstallReceipt) -> Result<(), String> {
    let lk = receipt_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    ensure_private_dir(state_dir)?;
    let path = receipts_path(state_dir);
    let mut list = load_receipts_unlocked(&path)?;
    list.retain(|r| !(r.plugin == receipt.plugin && r.binary == receipt.binary));
    list.push(receipt);
    let file = ReceiptFile { schema_version: RECEIPTS_SCHEMA_VERSION, receipts: list };
    let data = serde_json::to_vec_pretty(&file).map_err(|e| format!("encode receipts: {e}"))?;
    write_atomic_0600(&path, &data)
}

fn remove_receipt(state_dir: &Path, plugin: &str, binary: &str) -> Result<bool, String> {
    let lk = receipt_lock(state_dir);
    let _guard = lk.lock().unwrap_or_else(|e| e.into_inner());
    let path = receipts_path(state_dir);
    if !path.exists() {
        return Ok(false);
    }
    let mut list = load_receipts_unlocked(&path)?;
    let before = list.len();
    list.retain(|r| !(r.plugin == plugin && r.binary == binary));
    let removed = list.len() != before;
    if removed {
        let file = ReceiptFile { schema_version: RECEIPTS_SCHEMA_VERSION, receipts: list };
        let data = serde_json::to_vec_pretty(&file).map_err(|e| format!("encode receipts: {e}"))?;
        write_atomic_0600(&path, &data)?;
    }
    Ok(removed)
}

fn select_install_recipe<'a>(
    plugin: &str,
    bin: &str,
    decl: &'a SetupBinaryDecl,
    os: &str,
    requested_id: Option<&str>,
    probe: &dyn SetupProbe,
) -> Result<(&'a SetupRecipe, SetupRecipeView), String> {
    let list = decl.install.for_os(os);
    if list.is_empty() {
        return Err(format!(
            "plugin '{plugin}' binary '{bin}' has no install recipes declared for '{os}'"
        ));
    }
    let chosen = if let Some(id) = requested_id.map(str::trim).filter(|s| !s.is_empty()) {
        list.iter().find(|r| r.id == id).ok_or_else(|| {
            format!("plugin '{plugin}' binary '{bin}' has no install.{os} recipe '{id}'")
        })?
    } else {
        let ranked = rank_recipe_views(list, probe);
        let best_id = &ranked[0].id;
        list.iter().find(|r| r.id == *best_id).unwrap_or(&list[0])
    };
    let prereq_ok = chosen.requires_bin.as_deref().is_none_or(|b| probe.has_binary(b));
    if !prereq_ok {
        return Err(format!(
            "install recipe '{}' requires '{}' on PATH",
            chosen.id,
            chosen.requires_bin.as_deref().unwrap_or("")
        ));
    }
    let view = SetupRecipeView {
        id: chosen.id.clone(),
        label: chosen.label.clone(),
        manager: chosen.manager.clone(),
        command: chosen.display_command(),
        uses_shell: chosen.uses_shell(),
        door: DoorClass::OneWay,
        requires_bin: chosen.requires_bin.clone(),
        prerequisite_present: prereq_ok,
        docs_url: chosen.docs_url.clone(),
    };
    Ok((chosen, view))
}

/// Executes (or previews when `dry_run = true`) a `DoorClass::OneWay` install recipe and persists
/// its [`InstallReceipt`] in `state_dir/setup_receipts.json`.
pub async fn execute_setup_install(
    spec: &PluginSpec,
    req: &SetupInstallRequest,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
    executor: &dyn RecipeExecutor,
) -> Result<RecipeActionResult, String> {
    let setup = spec
        .setup
        .as_ref()
        .ok_or_else(|| format!("plugin '{}' does not declare [setup]", spec.name))?;
    let target_bin = req.binary.trim();
    let bin_decl = setup
        .requires_binaries
        .iter()
        .find(|b| b.effective_binary() == target_bin || b.name == target_bin)
        .ok_or_else(|| {
            format!("plugin '{}' does not declare setup binary '{target_bin}'", spec.name)
        })?;
    let canon_bin = bin_decl.effective_binary().to_string();
    let os = probe.target_os();
    let (recipe, view) = select_install_recipe(
        &spec.name,
        &canon_bin,
        bin_decl,
        os,
        req.recipe_id.as_deref(),
        probe,
    )?;

    if req.dry_run {
        return Ok(RecipeActionResult {
            plugin: spec.name.clone(),
            binary: canon_bin,
            action: "install".into(),
            recipe: view,
            executed: false,
            exit_code: None,
            stdout: None,
            stderr: None,
            receipt: None,
            setup: None,
        });
    }

    req.gate.require(&format!(
        "install binary '{canon_bin}' for plugin '{}' via recipe '{}'",
        spec.name, recipe.id
    ))?;

    let out = executor.execute(recipe, DEFAULT_RECIPE_TIMEOUT).await?;
    if out.exit_code != 0 {
        return Err(format!(
            "install recipe '{}' for '{canon_bin}' failed (exit {}): {}",
            recipe.id,
            out.exit_code,
            redact_secrets(out.stderr.trim())
        ));
    }
    let receipt = InstallReceipt {
        plugin: spec.name.clone(),
        binary: canon_bin.clone(),
        os: os.to_string(),
        recipe_id: recipe.id.clone(),
        manager: recipe.manager.clone(),
        uses_shell: view.uses_shell,
        installed_by_imp: true,
        installed_at_ms: epoch_now_ms(),
    };
    upsert_receipt(secret_store.state_dir(), receipt.clone())?;
    let updated = evaluate_plugin_setup(spec, true, secret_store, probe);
    Ok(RecipeActionResult {
        plugin: spec.name.clone(),
        binary: canon_bin,
        action: "install".into(),
        recipe: view,
        executed: true,
        exit_code: Some(out.exit_code),
        stdout: (!out.stdout.is_empty()).then_some(out.stdout),
        stderr: (!out.stderr.is_empty()).then_some(out.stderr),
        receipt: Some(receipt),
        setup: Some(updated),
    })
}

/// Executes (or previews) the receipt-matched `DoorClass::OneWay` uninstall recipe and deletes the
/// [`InstallReceipt`] on success. Never deletes pre-existing user binaries unless `force = true`.
pub async fn execute_setup_uninstall(
    spec: &PluginSpec,
    req: &SetupUninstallRequest,
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
    executor: &dyn RecipeExecutor,
) -> Result<RecipeActionResult, String> {
    let setup = spec
        .setup
        .as_ref()
        .ok_or_else(|| format!("plugin '{}' does not declare [setup]", spec.name))?;
    let target_bin = req.binary.trim();
    let bin_decl = setup
        .requires_binaries
        .iter()
        .find(|b| b.effective_binary() == target_bin || b.name == target_bin)
        .ok_or_else(|| {
            format!("plugin '{}' does not declare setup binary '{target_bin}'", spec.name)
        })?;
    let canon_bin = bin_decl.effective_binary().to_string();
    let receipts = load_receipts(secret_store.state_dir())?;
    let existing = receipts
        .iter()
        .find(|r| r.plugin == spec.name && r.binary == canon_bin && r.installed_by_imp);

    if existing.is_none() && !req.force {
        return Err(format!(
            "E_NOT_INSTALLED_BY_IMP: refusing to uninstall binary '{canon_bin}' for plugin '{}' without an Impromptu install receipt (pass force=true to override)",
            spec.name
        ));
    }

    let os = probe.target_os();
    let desired_id = req
        .recipe_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| existing.map(|r| r.recipe_id.as_str()));
    let list = bin_decl.uninstall.for_os(os);
    if list.is_empty() {
        if let Some(ref manual) = bin_decl.manual_uninstall_instructions {
            return Err(format!(
                "binary '{canon_bin}' requires manual uninstall: {}",
                manual.trim()
            ));
        }
        return Err(format!(
            "plugin '{}' binary '{canon_bin}' has no uninstall recipes for '{os}'",
            spec.name
        ));
    }
    let recipe = match desired_id {
        Some(id) => list.iter().find(|r| r.id == id).ok_or_else(|| {
            format!("plugin '{}' binary '{canon_bin}' has no uninstall.{os} recipe '{id}'", spec.name)
        })?,
        None => &list[0],
    };
    let prereq_ok = recipe.requires_bin.as_deref().is_none_or(|b| probe.has_binary(b));
    let view = SetupRecipeView {
        id: recipe.id.clone(),
        label: recipe.label.clone(),
        manager: recipe.manager.clone(),
        command: recipe.display_command(),
        uses_shell: recipe.uses_shell(),
        door: DoorClass::OneWay,
        requires_bin: recipe.requires_bin.clone(),
        prerequisite_present: prereq_ok,
        docs_url: recipe.docs_url.clone(),
    };

    if req.dry_run {
        return Ok(RecipeActionResult {
            plugin: spec.name.clone(),
            binary: canon_bin,
            action: "uninstall".into(),
            recipe: view,
            executed: false,
            exit_code: None,
            stdout: None,
            stderr: None,
            receipt: existing.cloned(),
            setup: None,
        });
    }

    req.gate.require(&format!(
        "uninstall binary '{canon_bin}' for plugin '{}' via recipe '{}'",
        spec.name, recipe.id
    ))?;
    if !prereq_ok {
        return Err(format!(
            "uninstall recipe '{}' requires '{}' on PATH",
            recipe.id,
            recipe.requires_bin.as_deref().unwrap_or("")
        ));
    }

    let out = executor.execute(recipe, DEFAULT_RECIPE_TIMEOUT).await?;
    if out.exit_code != 0 {
        return Err(format!(
            "uninstall recipe '{}' for '{canon_bin}' failed (exit {}): {}",
            recipe.id,
            out.exit_code,
            redact_secrets(out.stderr.trim())
        ));
    }
    remove_receipt(secret_store.state_dir(), &spec.name, &canon_bin)?;
    let updated = evaluate_plugin_setup(spec, true, secret_store, probe);
    Ok(RecipeActionResult {
        plugin: spec.name.clone(),
        binary: canon_bin,
        action: "uninstall".into(),
        recipe: view,
        executed: true,
        exit_code: Some(out.exit_code),
        stdout: (!out.stdout.is_empty()).then_some(out.stdout),
        stderr: (!out.stderr.is_empty()).then_some(out.stderr),
        receipt: None,
        setup: Some(updated),
    })
}

/// Deterministic 1:1 `Inbox` node ID for a plugin's setup-readiness card.
pub fn setup_inbox_node_id(plugin: &str) -> String {
    format!("inbox-setup-{plugin}")
}

/// Canonical 1:1 dedupe key (`plugin:<id>:setup`) for a plugin's setup-readiness card.
pub fn setup_inbox_dedupe_key(plugin: &str) -> String {
    format!("plugin:{plugin}:setup")
}

/// Opens, updates in place (1:1 deduped), or atomically auto-resolves the plugin's
/// `INBOX_KIND_SETUP_REQUIRED` Store `Inbox` card based on `report`.
pub fn sync_plugin_setup_inbox(
    store: &dyn StoreBackend,
    report: &PluginSetupReport,
    caller: &Caller,
) -> Result<SetupInboxSyncOutcome, String> {
    let plugin = validate_plugin_name(&report.plugin)?;
    let card_id = setup_inbox_node_id(&plugin);
    let dedupe_key = setup_inbox_dedupe_key(&plugin);
    let plugin_tag = format!("{SETUP_INBOX_TAG_PREFIX}{plugin}");
    let needs_card = report.enabled && report.has_setup && !report.state.is_ready();

    for _ in 0..4 {
        let mut matches: BTreeMap<String, Node> = BTreeMap::new();
        if let Some(n) = store
            .node_get(&card_id)
            .map_err(|e| e.to_string())?
            .filter(|n| !n.deleted)
        {
            matches.insert(n.id.clone(), n);
        }
        let tagged = store
            .node_query(NodeQuery {
                tags: vec![
                    crate::inbox::INBOX_NODE_KIND.into(),
                    plugin_tag.clone(),
                ],
                ..NodeQuery::default()
            })
            .map_err(|e| e.to_string())?;
        for n in tagged {
            if !n.deleted
                && n.body.get("inbox_kind").and_then(Value::as_str)
                    == Some(INBOX_KIND_SETUP_REQUIRED)
            {
                matches.insert(n.id.clone(), n);
            }
        }

        if !needs_card {
            let pending: Vec<Node> = matches
                .into_values()
                .filter(|n| n.has_tag(InboxItemStatus::Pending.status_tag()))
                .collect();
            if pending.is_empty() {
                return Ok(SetupInboxSyncOutcome::Noop);
            }
            let now = epoch_now_ms();
            let reason = if !report.enabled { "plugin_disabled" } else { "ready" };
            let mut pre = Vec::with_capacity(pending.len());
            let mut ops = Vec::with_capacity(pending.len() + 1);
            let mut ids = Vec::with_capacity(pending.len());
            for node in pending {
                pre.push(Precondition::NodeVersion {
                    id: node.id.clone(),
                    expected: node.version,
                });
                let mut body = node.body.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("status".into(), json!(InboxItemStatus::Resolved.as_str()));
                    obj.insert("setup_state".into(), json!(report.state.as_str()));
                    obj.insert("resolution".into(), json!(reason));
                    obj.insert("resolved_at".into(), json!(now));
                }
                let tags = canonical_inbox_tags(
                    &node.tags,
                    InboxItemStatus::Resolved,
                    AttentionReason::Decision,
                )?;
                ids.push(node.id.clone());
                ops.push(CommitOp::PutNode {
                    id: Some(node.id),
                    tags,
                    owner: node.owner,
                    body,
                });
            }
            ops.push(CommitOp::EmitEvent {
                kind: SETUP_RESOLVED_EVENT.into(),
                actor: caller.principal.clone(),
                target: card_id.clone(),
                payload: json!({
                    "plugin": plugin,
                    "dedupe_key": dedupe_key,
                    "state": report.state.as_str(),
                    "reason": reason,
                    "inbox_ids": ids,
                }),
            });
            match store.commit_as(caller, &pre, &ops) {
                Ok(_) => return Ok(SetupInboxSyncOutcome::Resolved(ids)),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(e) => return Err(format!("resolve setup inbox card for '{plugin}': {e}")),
            }
        }

        let existing = store.node_get(&card_id).map_err(|e| e.to_string())?;
        let live_existing = existing.as_ref().filter(|n| !n.deleted);
        let now = epoch_now_ms();
        let title = format!("Setup required: {plugin} ({})", report.badge);
        let summary = redact_secrets(&report.summary);
        let next_action = report.next_action.as_deref().map(redact_secrets);

        if let Some(cur) = live_existing {
            let cur_pending = cur.has_tag(InboxItemStatus::Pending.status_tag());
            let cur_state = cur.body.get("setup_state").and_then(Value::as_str);
            let cur_prompt = cur.body.get("prompt").and_then(Value::as_str);
            if cur_pending
                && cur_state == Some(report.state.as_str())
                && cur_prompt == Some(summary.as_str())
            {
                return Ok(SetupInboxSyncOutcome::Unchanged(card_id));
            }
        }

        let mut inbox = InboxNode::pending(InboxItemKind::SetupRequired)
            .with_field("request_id", json!(card_id))
            .with_field("dedupe_key", json!(dedupe_key))
            .with_field("subject_kind", json!("plugin"))
            .with_field("plugin", json!(plugin))
            .with_field("setup_state", json!(report.state.as_str()))
            .with_field("badge", json!(report.badge))
            .with_field("title", json!(title))
            .with_field("prompt", json!(summary))
            .with_field("updated_at", json!(now));
        let created_at = live_existing
            .and_then(|n| n.body.get("created_at").and_then(Value::as_i64))
            .unwrap_or(now);
        inbox.payload.insert("created_at".into(), json!(created_at));
        if let Some(ref na) = next_action {
            inbox.payload.insert("next_action".into(), json!(na));
        }

        let raw_tags = vec![crate::inbox::INBOX_NODE_KIND.into(), plugin_tag.clone()];
        let tags =
            canonical_inbox_tags(&raw_tags, InboxItemStatus::Pending, AttentionReason::Decision)?;
        let body = serde_json::to_value(&inbox).map_err(|e| e.to_string())?;
        let expected_ver = existing.as_ref().map_or(0, |n| n.version);
        let was_pending =
            live_existing.is_some_and(|n| n.has_tag(InboxItemStatus::Pending.status_tag()));
        let pre = [Precondition::NodeVersion { id: card_id.clone(), expected: expected_ver }];
        let owner = existing
            .as_ref()
            .map_or_else(|| caller.principal.clone(), |n| n.owner.clone());
        let ops = [
            CommitOp::PutNode {
                id: Some(card_id.clone()),
                tags,
                owner,
                body,
            },
            CommitOp::EmitEvent {
                kind: SETUP_REQUIRED_EVENT.into(),
                actor: caller.principal.clone(),
                target: card_id.clone(),
                payload: json!({
                    "inbox_id": card_id,
                    "plugin": plugin,
                    "dedupe_key": dedupe_key,
                    "state": report.state.as_str(),
                }),
            },
        ];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => {
                return Ok(if was_pending {
                    SetupInboxSyncOutcome::Updated(card_id)
                } else {
                    SetupInboxSyncOutcome::Opened(card_id)
                });
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("upsert setup inbox card for '{plugin}': {e}")),
        }
    }
    Err(format!("CAS contention syncing setup inbox card for '{plugin}'"))
}

// ── Shared write-only HTTP / CLI API payloads & service handlers ────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SetupApiError {
    BadRequest(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    Unsupported { message: String, guidance: String },
    Internal(String),
}

impl SetupApiError {
    pub fn message(&self) -> &str {
        match self {
            Self::BadRequest(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Conflict(m)
            | Self::Unsupported { message: m, .. }
            | Self::Internal(m) => m,
        }
    }

    pub fn guidance(&self) -> Option<&str> {
        match self {
            Self::Unsupported { guidance, .. } => Some(guidance.as_str()),
            _ => None,
        }
    }

    fn classify(err: String) -> Self {
        let clean = redact_secrets(&err);
        if clean.starts_with("E_ONE_WAY_CONFIRMATION_REQUIRED:")
            || clean.starts_with("E_SECRET_SHARE_DENIED:")
            || clean.starts_with("E_NOT_INSTALLED_BY_IMP:")
        {
            Self::Forbidden(clean)
        } else {
            Self::BadRequest(clean)
        }
    }
}

/// Write-only `GET /api/plugins/setup` response payload (strictly plaintext-free).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PluginsSetupOverview {
    pub plugins: Vec<PluginSetupReport>,
    pub secret_store: SecretStoreHealth,
}

/// HTTP body for `POST /api/plugins/{id}/setup/install`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupInstallBody {
    pub binary: String,
    #[serde(default)]
    pub recipe_id: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub dry_run: bool,
}

/// HTTP body for `POST /api/plugins/{id}/setup/uninstall`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupUninstallBody {
    pub binary: String,
    #[serde(default)]
    pub recipe_id: Option<String>,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub dry_run: bool,
}

fn deserialize_opt_zeroizing<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<Zeroizing<String>>, D::Error> {
    let raw = Option::<String>::deserialize(de)?;
    Ok(raw.map(Zeroizing::new))
}

/// Write-only HTTP body for `PUT /api/plugins/{id}/secrets`.
/// Either stores/rotates `value` (when set) or records a `DoorClass::OneWay` cross-plugin grant
/// for an existing global secret (`grant_existing = true`, `confirmed = true`).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpPutSecretBody {
    pub key: String,
    #[serde(default, deserialize_with = "deserialize_opt_zeroizing")]
    pub value: Option<Zeroizing<String>>,
    #[serde(default)]
    pub global: bool,
    #[serde(default)]
    pub grant_existing: bool,
    #[serde(default)]
    pub confirmed: bool,
}

/// Query / body selector for `DELETE /api/plugins/{id}/secrets?key=<KEY>[&global=true]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpDeleteSecretQuery {
    pub key: String,
    #[serde(default)]
    pub global: bool,
}

/// Write-only response from `PUT` / `DELETE /api/plugins/{id}/secrets` (never echoes secret).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct SecretMutationResponse {
    pub ok: bool,
    pub plugin: String,
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<SecretMetadata>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub deleted: bool,
    /// Advisory, zero-echo format warning when a newly saved value does not match the manifest's
    /// `key_prefix` or contains whitespace (never echoes any byte or length of the secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_warning: Option<String>,
    pub setup: PluginSetupReport,
}

pub fn require_trusted_http(is_untrusted: bool, op: &str) -> Result<(), SetupApiError> {
    if is_untrusted {
        return Err(SetupApiError::Forbidden(format!(
            "plugin setup operation '{op}' is forbidden on untrusted HTTP sessions"
        )));
    }
    Ok(())
}

pub(super) fn find_plugin_entry<'a>(
    plugins: &'a [(PluginSpec, bool)],
    plugin_id: &str,
) -> Result<&'a (PluginSpec, bool), SetupApiError> {
    let id = validate_plugin_name(plugin_id).map_err(SetupApiError::BadRequest)?;
    plugins
        .iter()
        .find(|(s, _)| s.name == id)
        .ok_or_else(|| SetupApiError::NotFound(format!("plugin '{id}' not found")))
}

/// Auto-resolves any open `setup_required` Inbox card when `plugin` is disabled or removed.
pub fn resolve_plugin_setup_inbox(
    store: &dyn StoreBackend,
    plugin: &str,
    caller: &Caller,
) -> Result<SetupInboxSyncOutcome, String> {
    let report = ready_report(plugin, false, false, false, true, epoch_now_ms());
    sync_plugin_setup_inbox(store, &report, caller)
}

/// Execution context passed from thin HTTP/CLI adapters into the setup API handlers.
pub struct SetupApiEnv<'a> {
    pub is_untrusted: bool,
    pub plugins: &'a [(PluginSpec, bool)],
    pub secret_store: &'a SecretStore,
    pub probe: &'a dyn SetupProbe,
    pub executor: &'a dyn RecipeExecutor,
    pub store: Option<(&'a dyn StoreBackend, &'a Caller)>,
}

pub(crate) fn sync_plugin_setup_inbox_blocking(
    store: &dyn StoreBackend,
    report: &PluginSetupReport,
    caller: &Caller,
) {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(|| {
            let _ = sync_plugin_setup_inbox(store, report, caller);
        });
    } else {
        let _ = sync_plugin_setup_inbox(store, report, caller);
    }
}

/// Canonical Store tag applied to projected, plaintext-free [`PluginSetupReport`] nodes.
pub const PLUGIN_SETUP_NODE_TAG: &str = "plugin_setup";
const MAX_PLUGIN_SETUP_SYNC_RETRIES: usize = 4;

/// Canonical Store node ID (`plugin_setup:<plugin>`) for a projected [`PluginSetupReport`].
pub fn plugin_setup_node_id(plugin: &str) -> String {
    format!("{PLUGIN_SETUP_NODE_TAG}:{plugin}")
}

/// Scrubs secret literals and sensitive-key scalars from a serialized setup payload while
/// preserving declared secret-slot identifier metadata (`secret_key` env-var names and
/// `shareable_from` provider-name maps) needed by the declarative onboarding UI.
pub(crate) fn redact_setup_json(val: &Value) -> Value {
    match val {
        Value::String(s) => Value::String(redact_secrets(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_setup_json).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, v) in map {
                let rv = if k == "secret_key" {
                    match v {
                        Value::String(s) if validate_secret_key(s).is_ok() => {
                            Value::String(redact_secrets(s))
                        }
                        Value::String(s) if !s.trim().is_empty() => Value::String(REDACTED.into()),
                        _ => redact_setup_json(v),
                    }
                } else if k == "shareable_from" {
                    match v {
                        Value::Object(inner) => {
                            let mut sm = serde_json::Map::with_capacity(inner.len());
                            for (sk, sv) in inner {
                                let clean = match sv {
                                    Value::String(p) if validate_plugin_name(p).is_ok() => {
                                        Value::String(redact_secrets(p))
                                    }
                                    Value::String(p) if !p.trim().is_empty() => {
                                        Value::String(REDACTED.into())
                                    }
                                    _ => redact_setup_json(sv),
                                };
                                sm.insert(sk.clone(), clean);
                            }
                            Value::Object(sm)
                        }
                        _ => redact_setup_json(v),
                    }
                } else if is_sensitive_key_name(k) {
                    match v {
                        Value::String(s) if s.trim().is_empty() => v.clone(),
                        Value::String(_) => Value::String(REDACTED.into()),
                        Value::Object(_) | Value::Array(_) => redact_setup_json(v),
                        _ => v.clone(),
                    }
                } else {
                    redact_setup_json(v)
                };
                out.insert(k.clone(), rv);
            }
            Value::Object(out)
        }
        _ => val.clone(),
    }
}

fn setup_body_eq_ignoring_timestamp(a: &Value, b: &Value) -> bool {
    match (a.as_object(), b.as_object()) {
        (Some(am), Some(bm)) => {
            let mut keys_a = am.keys().filter(|k| k.as_str() != "checked_at_ms");
            let keys_b = bm.keys().filter(|k| k.as_str() != "checked_at_ms");
            keys_a.clone().count() == keys_b.count() && keys_a.all(|k| am.get(k) == bm.get(k))
        }
        _ => a == b,
    }
}

/// Idempotently projects a plaintext-free [`PluginSetupReport`] onto `plugin_setup:<plugin>`
/// (tagged `["plugin_setup", "system"]`) using `Precondition::NodeVersion` CAS.
///
/// Reports with `has_setup == false` are skipped (`Ok(false)`). Both enabled and disabled
/// opt-in packages are projected so Direct-Store UIs can discover and enable them on a fresh
/// install. Unchanged bodies (ignoring `checked_at_ms`) are skipped to avoid event churn.
pub fn sync_plugin_setup_node(
    store: &dyn StoreBackend,
    caller: &Caller,
    report: &PluginSetupReport,
) -> Result<bool, String> {
    if !report.has_setup {
        return Ok(false);
    }
    let plugin = validate_plugin_name(&report.plugin)?;
    let node_id = plugin_setup_node_id(&plugin);
    let raw = serde_json::to_value(report)
        .map_err(|e| format!("serialize PluginSetupReport for '{plugin}': {e}"))?;
    let body = redact_setup_json(&raw);
    let expected_tags = vec![PLUGIN_SETUP_NODE_TAG.to_string(), "system".to_string()];

    for _ in 0..MAX_PLUGIN_SETUP_SYNC_RETRIES {
        let existing = store
            .node_get(&node_id)
            .map_err(|e| format!("read {node_id}: {e}"))?;
        if let Some(ref node) = existing {
            if !node.deleted
                && node.tags == expected_tags
                && setup_body_eq_ignoring_timestamp(&node.body, &body)
            {
                return Ok(false);
            }
        }
        let expected = existing.as_ref().map_or(0, |n| n.version);
        let owner = existing
            .as_ref()
            .filter(|n| !n.deleted)
            .map_or_else(|| caller.principal.clone(), |n| n.owner.clone());
        let pre = [Precondition::NodeVersion { id: node_id.clone(), expected }];
        let ops = [CommitOp::PutNode {
            id: Some(node_id.clone()),
            tags: expected_tags.clone(),
            owner,
            body: body.clone(),
        }];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(format!("commit {node_id}: {e}")),
        }
    }
    Err(format!("concurrent conflict syncing {node_id}"))
}

pub(crate) fn sync_plugin_setup_node_blocking(
    store: &dyn StoreBackend,
    caller: &Caller,
    report: &PluginSetupReport,
) -> Result<bool, String> {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(|| sync_plugin_setup_node(store, caller, report))
    } else {
        sync_plugin_setup_node(store, caller, report)
    }
}

/// Evaluates `GET /api/plugins/setup` (blocked on untrusted HTTP; syncs Inbox cards when `store`
/// is supplied).
pub fn api_list_plugins_setup(env: &SetupApiEnv<'_>) -> Result<PluginsSetupOverview, SetupApiError> {
    require_trusted_http(env.is_untrusted, "GET /api/plugins/setup")?;
    let mut reports = Vec::with_capacity(env.plugins.len());
    for (spec, enabled) in env.plugins {
        let rep = evaluate_plugin_setup(spec, *enabled, env.secret_store, env.probe);
        if rep.has_setup {
            if let Some((st, caller)) = env.store {
                let _ = sync_plugin_setup_inbox(st, &rep, caller);
            }
        }
        reports.push(rep);
    }
    Ok(PluginsSetupOverview { plugins: reports, secret_store: env.secret_store.check_health() })
}

/// Handles `POST /api/plugins/{id}/setup/install` (untrusted-HTTP fail-closed + `DoorClass::OneWay`).
pub async fn api_install_plugin_binary(
    env: &SetupApiEnv<'_>,
    plugin_id: &str,
    body: HttpSetupInstallBody,
) -> Result<RecipeActionResult, SetupApiError> {
    require_trusted_http(env.is_untrusted, "POST /api/plugins/:id/setup/install")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let actor = env.store.map(|(_, c)| c.principal.clone());
    let gate = if body.confirmed { OneWayGate::confirmed(actor) } else { OneWayGate::unconfirmed() };
    let req = SetupInstallRequest {
        binary: body.binary,
        recipe_id: body.recipe_id,
        gate,
        dry_run: body.dry_run,
    };
    let mut res = execute_setup_install(spec, &req, env.secret_store, env.probe, env.executor)
        .await
        .map_err(SetupApiError::classify)?;
    if res.executed {
        let rep = evaluate_plugin_setup(spec, *enabled, env.secret_store, env.probe);
        if let Some((st, caller)) = env.store {
            let _ = sync_plugin_setup_inbox(st, &rep, caller);
        }
        res.setup = Some(rep);
    }
    Ok(res)
}

/// Handles `POST /api/plugins/{id}/setup/uninstall` (untrusted-HTTP fail-closed + `DoorClass::OneWay`).
pub async fn api_uninstall_plugin_binary(
    env: &SetupApiEnv<'_>,
    plugin_id: &str,
    body: HttpSetupUninstallBody,
) -> Result<RecipeActionResult, SetupApiError> {
    require_trusted_http(env.is_untrusted, "POST /api/plugins/:id/setup/uninstall")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let actor = env.store.map(|(_, c)| c.principal.clone());
    let gate = if body.confirmed { OneWayGate::confirmed(actor) } else { OneWayGate::unconfirmed() };
    let req = SetupUninstallRequest {
        binary: body.binary,
        recipe_id: body.recipe_id,
        gate,
        force: body.force,
        dry_run: body.dry_run,
    };
    let mut res = execute_setup_uninstall(spec, &req, env.secret_store, env.probe, env.executor)
        .await
        .map_err(SetupApiError::classify)?;
    if res.executed {
        let rep = evaluate_plugin_setup(spec, *enabled, env.secret_store, env.probe);
        if let Some((st, caller)) = env.store {
            let _ = sync_plugin_setup_inbox(st, &rep, caller);
        }
        res.setup = Some(rep);
    }
    Ok(res)
}

/// Handles write-only `PUT /api/plugins/{id}/secrets` (untrusted-HTTP fail-closed, never echoes value).
pub fn api_put_plugin_secret(
    env: &SetupApiEnv<'_>,
    plugin_id: &str,
    body: HttpPutSecretBody,
) -> Result<SecretMutationResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "PUT /api/plugins/:id/secrets")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let key = validate_secret_key(&body.key).map_err(SetupApiError::BadRequest)?;
    let decl = spec
        .setup
        .as_ref()
        .and_then(|s| s.secrets.iter().find(|d| d.key == key))
        .ok_or_else(|| {
            SetupApiError::BadRequest(format!(
                "plugin '{}' does not declare setup secret '{key}'",
                spec.name
            ))
        })?;

    let mut format_warning = None;
    let meta = if body.grant_existing {
        if body.value.is_some() {
            return Err(SetupApiError::BadRequest(
                "grant_existing=true cannot be combined with a new secret value".into(),
            ));
        }
        let actor = env.store.map(|(_, c)| c.principal.clone());
        let gate =
            if body.confirmed { OneWayGate::confirmed(actor) } else { OneWayGate::unconfirmed() };
        env.secret_store
            .grant_secret_to_plugin(&key, &spec.name, &gate)
            .map_err(SetupApiError::classify)?
    } else {
        let val = body.value.as_ref().ok_or_else(|| {
            SetupApiError::BadRequest("missing 'value' for secret write".into())
        })?;
        format_warning = check_secret_format_hint(decl, val.as_str());
        let opts = if body.global {
            let peers: BTreeSet<String> = decl.shared_with.iter().cloned().collect();
            SetSecretOptions::global(Some(spec.name.clone()), peers)
        } else {
            SetSecretOptions::for_plugin(spec.name.clone())
        };
        env.secret_store.set_secret(&key, val.as_str(), opts).map_err(SetupApiError::classify)?
    };

    let rep = evaluate_plugin_setup(spec, *enabled, env.secret_store, env.probe);
    if let Some((st, caller)) = env.store {
        let _ = sync_plugin_setup_inbox(st, &rep, caller);
    }
    Ok(SecretMutationResponse {
        ok: true,
        plugin: spec.name.clone(),
        key,
        metadata: Some(meta),
        deleted: false,
        format_warning,
        setup: rep,
    })
}

/// Handles `DELETE /api/plugins/{id}/secrets` (untrusted-HTTP fail-closed, 1-step delete/revoke).
pub fn api_delete_plugin_secret(
    env: &SetupApiEnv<'_>,
    plugin_id: &str,
    query: HttpDeleteSecretQuery,
) -> Result<SecretMutationResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "DELETE /api/plugins/:id/secrets")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let key = validate_secret_key(&query.key).map_err(SetupApiError::BadRequest)?;
    let deleted = if query.global {
        env.secret_store
            .delete_secret(&key, &SecretScope::Global)
            .map_err(SetupApiError::classify)?
    } else {
        let removed_local = env
            .secret_store
            .delete_secret(&key, &SecretScope::Plugin(spec.name.clone()))
            .map_err(SetupApiError::classify)?;
        let revoked_global = env
            .secret_store
            .revoke_plugin_grant(&key, &spec.name)
            .map_err(SetupApiError::classify)?;
        removed_local || revoked_global
    };
    let rep = evaluate_plugin_setup(spec, *enabled, env.secret_store, env.probe);
    if let Some((st, caller)) = env.store {
        let _ = sync_plugin_setup_inbox(st, &rep, caller);
    }
    Ok(SecretMutationResponse {
        ok: true,
        plugin: spec.name.clone(),
        key,
        metadata: None,
        deleted,
        format_warning: None,
        setup: rep,
    })
}

/// Summary of `imp doctor` plugin setup & secret-store health verification.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct DoctorSetupReport {
    pub ok: bool,
    pub secret_store: SecretStoreHealth,
    pub plugins: Vec<PluginSetupReport>,
    pub unready_enabled: Vec<String>,
    pub issues: Vec<String>,
}

/// Runs all plugin `[setup]` readiness checks and secret-store permission/decryption checks.
pub fn run_doctor_setup_checks(
    plugins: &[(PluginSpec, bool)],
    secret_store: &SecretStore,
    probe: &dyn SetupProbe,
) -> DoctorSetupReport {
    let health = secret_store.check_health();
    let mut issues = health.issues.clone();
    let mut reports = Vec::new();
    let mut unready = Vec::new();
    for (spec, enabled) in plugins {
        if spec.setup.as_ref().is_none_or(ManifestSetup::is_empty) {
            continue;
        }
        let rep = evaluate_plugin_setup(spec, *enabled, secret_store, probe);
        if *enabled && !rep.state.is_ready() {
            unready.push(spec.name.clone());
            issues.push(format!("{}: [{}] {}", spec.name, rep.state, rep.summary));
        }
        reports.push(rep);
    }
    let ok = health.vault_mode_ok && health.vault_decrypt_ok && issues.is_empty();
    DoctorSetupReport { ok, secret_store: health, plugins: reports, unready_enabled: unready, issues }
}

#[cfg(test)]
mod cancel_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tempfile::TempDir;

    #[cfg(unix)]
    fn write_exec(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, body.as_bytes()).unwrap();
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    #[cfg(unix)]
    fn pid_alive(pid: u32) -> bool {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn make_spec_with_probes(bin_override: &Path, auth_cmd: Option<&Path>) -> PluginSpec {
        let auth = auth_cmd.map(|p| SetupAuthDecl {
            label: Some("Test Auth".into()),
            probe_cmd: vec![p.display().to_string()],
            ..SetupAuthDecl::default()
        });
        PluginSpec {
            name: "cancel_probe_test".into(),
            config: json!({
                "binary_path": bin_override.display().to_string(),
            }),
            setup: Some(ManifestSetup {
                requires_binaries: vec![SetupBinaryDecl {
                    name: "slow-bin".into(),
                    binary: Some("slow-bin".into()),
                    config_key: Some("binary_path".into()),
                    version_args: vec!["--version".into()],
                    ..SetupBinaryDecl::default()
                }],
                auth,
                ..ManifestSetup::default()
            }),
            ..PluginSpec::default()
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_in_flight_probe_returns_spawn_blocking_join_handle_promptly_and_reaps() {
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("slow.pid");
        let auth_ran = dir.path().join("auth.ran");
        let slow_bin = dir.path().join("slow-bin");
        let auth_bin = dir.path().join("auth-bin");
        write_exec(
            &slow_bin,
            &format!("#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n", pid_file.display()),
        );
        write_exec(
            &auth_bin,
            &format!("#!/bin/sh\necho ran > \"{}\"\nexit 0\n", auth_ran.display()),
        );

        let spec = make_spec_with_probes(&slow_bin, Some(&auth_bin));
        let secrets = SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false);
        let cancel = CancellationToken::new();
        let cancel_bg = cancel.clone();

        let join_handle = tokio::task::spawn_blocking(move || {
            let probe = HostSetupProbe::default();
            evaluate_plugin_setup_with_cancel(&spec, true, &secrets, &probe, Some(&cancel_bg))
        });

        let wait_deadline = Instant::now() + Duration::from_secs(3);
        let pid = loop {
            if let Some(p) = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                break p;
            }
            assert!(Instant::now() < wait_deadline, "slow probe did not start");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(pid_alive(pid), "probe child {pid} should be alive before cancellation");

        let started = Instant::now();
        cancel.cancel();
        let report = tokio::time::timeout(Duration::from_millis(500), join_handle)
            .await
            .expect("spawn_blocking JoinHandle did not finish within 500ms after cancel")
            .expect("spawn_blocking task panicked");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(500),
            "spawn_blocking returned in {elapsed:?} (>= 500ms)"
        );
        assert_eq!(report.state, PluginSetupState::Error);
        assert!(report.summary.contains("cancelled"), "unexpected summary: {}", report.summary);
        assert!(!pid_alive(pid), "cancelled probe child {pid} was not reaped");
        assert!(!auth_ran.exists(), "auth probe must not run after binary probe cancellation");
    }

    #[cfg(unix)]
    #[test]
    fn precancelled_token_skips_spawning_and_restores_thread_local_after_panic() {
        let dir = TempDir::new().unwrap();
        let ran_marker = dir.path().join("should_not_run");
        let bin = dir.path().join("fast-bin");
        write_exec(
            &bin,
            &format!("#!/bin/sh\necho ran > \"{}\"\necho 1.2.3\n", ran_marker.display()),
        );

        let precancelled = CancellationToken::new();
        precancelled.cancel();
        let err = run_readonly_probe_with_cancel(
            &bin,
            &["--version"],
            Duration::from_secs(3),
            Some(&precancelled),
        )
        .expect_err("pre-cancelled probe must fail immediately");
        assert!(err.contains("cancelled"), "unexpected err: {err}");
        assert!(!ran_marker.exists(), "pre-cancelled probe must not spawn subprocess");

        struct PanickingProbe(AtomicUsize);
        impl SetupProbe for PanickingProbe {
            fn has_binary(&self, _binary: &str) -> bool {
                true
            }
            fn probe_binary(
                &self,
                _decl: &SetupBinaryDecl,
                _override_path: Option<&str>,
            ) -> BinaryProbeOutcome {
                self.0.fetch_add(1, Ordering::SeqCst);
                panic!("simulated probe panic");
            }
            fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
                AuthProbeOutcome::Unauthenticated { detail: None }
            }
        }

        let spec = make_spec_with_probes(&bin, None);
        let secrets = SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false);
        let live_tok = CancellationToken::new();
        let probe = PanickingProbe(AtomicUsize::new(0));
        let panic_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            evaluate_plugin_setup_with_cancel(&spec, true, &secrets, &probe, Some(&live_tok))
        }));
        assert!(panic_res.is_err(), "expected simulated probe panic");
        assert!(
            active_probe_cancel_token().is_none(),
            "ProbeCancelGuard::drop must restore thread-local token even on panic"
        );

        // Cancel the previously installed token and ensure an uncancelled probe on the same thread
        // still succeeds (zero leaked thread-local state).
        live_tok.cancel();
        let report = evaluate_plugin_setup(&spec, true, &secrets, &HostSetupProbe::default());
        assert_eq!(report.state, PluginSetupState::Ready);
        assert!(ran_marker.exists(), "uncancelled probe must still run normally");
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_during_multi_probe_skips_remaining_probes() {
        let dir = TempDir::new().unwrap();
        let auth_ran = dir.path().join("auth.ran");
        let auth_bin = dir.path().join("auth-bin");
        write_exec(
            &auth_bin,
            &format!("#!/bin/sh\necho ran > \"{}\"\nexit 0\n", auth_ran.display()),
        );

        struct CancellingProbe {
            cancel: CancellationToken,
            bin_calls: AtomicUsize,
            auth_calls: AtomicUsize,
        }
        impl SetupProbe for CancellingProbe {
            fn has_binary(&self, _binary: &str) -> bool {
                true
            }
            fn probe_binary(
                &self,
                _decl: &SetupBinaryDecl,
                _override_path: Option<&str>,
            ) -> BinaryProbeOutcome {
                self.bin_calls.fetch_add(1, Ordering::SeqCst);
                self.cancel.cancel();
                BinaryProbeOutcome::Found {
                    path: "/usr/bin/fake".into(),
                    version_output: "1.0.0".into(),
                }
            }
            fn probe_auth(&self, _plugin: &str, _decl: &SetupAuthDecl) -> AuthProbeOutcome {
                self.auth_calls.fetch_add(1, Ordering::SeqCst);
                AuthProbeOutcome::Authenticated { detail: None }
            }
        }

        let mut spec = make_spec_with_probes(&auth_bin, Some(&auth_bin));
        spec.setup.as_mut().unwrap().requires_binaries.push(SetupBinaryDecl {
            name: "second-bin".into(),
            binary: Some("second-bin".into()),
            ..SetupBinaryDecl::default()
        });
        let secrets = SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false);
        let cancel = CancellationToken::new();
        let probe = CancellingProbe {
            cancel: cancel.clone(),
            bin_calls: AtomicUsize::new(0),
            auth_calls: AtomicUsize::new(0),
        };
        let report =
            evaluate_plugin_setup_with_cancel(&spec, true, &secrets, &probe, Some(&cancel));
        assert_eq!(report.state, PluginSetupState::Error);
        assert_eq!(probe.bin_calls.load(Ordering::SeqCst), 1, "second binary probe must be skipped");
        assert_eq!(probe.auth_calls.load(Ordering::SeqCst), 0, "auth probe must be skipped");
        assert!(!auth_ran.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_after_child_exit_aborts_pipe_drain_promptly() {
        struct HolderCleanup {
            pid_file: PathBuf,
            cancel: CancellationToken,
        }
        impl Drop for HolderCleanup {
            fn drop(&mut self) {
                self.cancel.cancel();
                if let Some(pid) = fs::read_to_string(&self.pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&p| p > 1)
                {
                    let _ = Command::new("kill")
                        .args(["-9", &pid.to_string()])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
            }
        }

        let dir = TempDir::new().unwrap();
        let started_marker = dir.path().join("child_exited");
        let pipe_holder = dir.path().join("pipe-holder");
        let child_pid_file = dir.path().join("child.pid");
        let holder_pid_file = dir.path().join("holder.pid");
        let cancel = CancellationToken::new();
        // Declared after `dir` (drops before `TempDir` removes `holder.pid`) and before
        // `spawn_blocking` so any panic or timeout always kills the detached `sleep 30`.
        let _cleanup = HolderCleanup { pid_file: holder_pid_file.clone(), cancel: cancel.clone() };

        // Spawn a detached background grandchild that inherits stdout/stderr (blocking EOF on
        // the pipe drain even after the direct child exits). The grandchild publishes its PID
        // atomically *after* `setsid(2)` completes, and the outer script waits in a bounded
        // loop for that file before writing `started_marker` and exiting, eliminating the
        // `setsid(2)` vs `kill_group()` race.
        write_exec(
            &pipe_holder,
            "#!/bin/sh\n\
             set -eu\n\
             holder_pid=\"$1\"\n\
             child_pid=\"$2\"\n\
             marker=\"$3\"\n\
             echo \"$$\" > \"$child_pid.tmp\" && mv \"$child_pid.tmp\" \"$child_pid\"\n\
             setsid /bin/sh -c 'echo \"$$\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\" && exec sleep 30' _ \"$holder_pid\" &\n\
             i=0\n\
             while [ ! -s \"$holder_pid\" ]; do\n\
               i=$((i + 1))\n\
               if [ \"$i\" -ge 300 ]; then\n\
                 exit 1\n\
               fi\n\
               sleep 0.01\n\
             done\n\
             echo exited > \"$marker.tmp\" && mv \"$marker.tmp\" \"$marker\"\n\
             exit 0\n",
        );

        let cancel_bg = cancel.clone();
        let bin_bg = pipe_holder.clone();
        let holder_arg = holder_pid_file.to_string_lossy().into_owned();
        let child_arg = child_pid_file.to_string_lossy().into_owned();
        let marker_arg = started_marker.to_string_lossy().into_owned();
        let jh = tokio::task::spawn_blocking(move || {
            let args = [holder_arg.as_str(), child_arg.as_str(), marker_arg.as_str()];
            run_readonly_probe_with_cancel(&bin_bg, &args, Duration::from_secs(10), Some(&cancel_bg))
        });

        let wait_deadline = Instant::now() + Duration::from_secs(5);
        let (child_pid, holder_pid) = loop {
            if started_marker.exists() {
                let child = fs::read_to_string(&child_pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&p| p > 1);
                let holder = fs::read_to_string(&holder_pid_file)
                    .ok()
                    .and_then(|s| s.trim().parse::<u32>().ok())
                    .filter(|&p| p > 1);
                if let (Some(c), Some(h)) = (child, holder) {
                    break (c, h);
                }
            }
            assert!(!jh.is_finished(), "pipe holder probe finished before publishing detached PID");
            assert!(Instant::now() < wait_deadline, "pipe holder script did not publish holder.pid");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };

        // Wait until the direct child has exited and been reaped by `try_wait` so the probe is
        // blocked in `finish(...)` pipe drain before cancellation.
        while pid_alive(child_pid) {
            assert!(Instant::now() < wait_deadline, "direct pipe holder child {child_pid} did not exit");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(pid_alive(holder_pid), "detached holder {holder_pid} should still hold pipes open");
        assert!(!jh.is_finished(), "probe should still be draining pipes before cancel");

        let t0 = Instant::now();
        cancel.cancel();
        let res = tokio::time::timeout(Duration::from_millis(500), jh)
            .await
            .expect("pipe drain did not abort within 500ms on cancel")
            .expect("spawn_blocking task panicked");
        assert!(t0.elapsed() < Duration::from_millis(500));
        let err = res.expect_err("expected cancelled error during pipe drain");
        assert!(err.contains("cancelled"), "unexpected err: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_during_auth_probe_kills_child_promptly() {
        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("auth_slow.pid");
        let fast_bin = dir.path().join("fast-bin");
        let slow_auth = dir.path().join("slow-auth");
        write_exec(&fast_bin, "#!/bin/sh\necho 1.2.3\n");
        write_exec(
            &slow_auth,
            &format!("#!/bin/sh\necho $$ > \"{}\"\nexec sleep 30\n", pid_file.display()),
        );

        let spec = make_spec_with_probes(&fast_bin, Some(&slow_auth));
        let secrets = SecretStore::vault_only(dir.path().join("secrets")).with_env_fallback(false);
        let cancel = CancellationToken::new();
        let cancel_bg = cancel.clone();

        let thread = std::thread::spawn(move || {
            let probe = HostSetupProbe::default();
            evaluate_plugin_setup_with_cancel(&spec, true, &secrets, &probe, Some(&cancel_bg))
        });

        let wait_deadline = Instant::now() + Duration::from_secs(3);
        let pid = loop {
            if let Some(p) = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                break p;
            }
            assert!(Instant::now() < wait_deadline, "slow auth probe did not start");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(pid_alive(pid));

        let t0 = Instant::now();
        cancel.cancel();
        let report = thread.join().expect("auth probe thread panicked");
        assert!(t0.elapsed() < Duration::from_millis(500));
        assert_eq!(report.state, PluginSetupState::Error);
        assert!(report.summary.contains("cancelled"), "unexpected summary: {}", report.summary);
        assert!(!pid_alive(pid), "cancelled auth probe child {pid} was not reaped");
    }

    #[test]
    fn json_auth_probe_treats_nonzero_plaintext_logout_as_unauthenticated() {
        assert!(matches!(
            evaluate_json_auth_probe(1, "Not logged in\n", "", Some("loggedIn")),
            AuthProbeOutcome::Unauthenticated { .. }
        ));
        assert!(matches!(
            evaluate_json_auth_probe(0, "Not logged in\n", "", Some("loggedIn")),
            AuthProbeOutcome::Error(_)
        ));
        assert!(matches!(
            evaluate_json_auth_probe(1, "corrupt output", "", Some("loggedIn")),
            AuthProbeOutcome::Error(_)
        ));
    }
}

//! Safe, manifest-declared CLI authentication session executor (`login_cmd`, `device_login_cmd`,
//! `logout_cmd`) running in a scrubbed `ChildProcessGroup` PGID with zero API-key leakage,
//! sanitized `https://` challenge URL + one-time user-code extraction, per-plugin concurrency
//! fencing, bounded session TTL, and clean cancel/shutdown PGID reaping.

use super::loopback::{
    extract_loopback_candidate, replay_loopback_callback, validate_callback_url, validate_oob_code,
    verify_bound_listener_owner, wait_for_loopback_listener_owner, LoopbackCallbackBinding,
    LoopbackCandidate, ReplayTarget, SetupAuthCallbackError, ValidatedCallback,
    CALLBACK_BIND_RETRY_MAX, CALLBACK_EXCHANGE_WAIT, E_CALLBACK_EXPIRED, E_CALLBACK_FORBIDDEN,
    E_CALLBACK_INVALID_STATE, E_CALLBACK_MALFORMED, E_CALLBACK_NOT_FOUND, E_CALLBACK_OAUTH_ERROR,
    E_CALLBACK_STATE_MISMATCH, MAX_CALLBACK_ATTEMPTS,
};
use super::onboarding::{is_headless_host_env, verify_auth_binary_identity};
use super::verify::{
    execute_setup_verify, SetupVerifyOptions, SetupVerifyRequest, SetupVerifyResponse,
    SetupVerifyTarget,
};
use super::{
    deserialize_opt_zeroizing, evaluate_plugin_setup, find_plugin_entry, require_trusted_http,
    resolve_auth_decl, validate_setup_onboarding, PluginSetupReport,
    SetupApiEnv, SetupApiError, SetupProbe,
};
use crate::secrets::{
    ensure_provider_home_dir, find_on_path, is_executable_file, normalize_provider_home_modes,
    HostSealKeyring, SecretInput, SecretStore,
};
use crate::local_io::child::{scrub_std_child_env, ChildProcessGroup};
use impromptu_core::tool::ChildStdio;
use impromptu_core::plugin::validate::is_shell_wrapper_cmd;
use impromptu_core::plugin::{
    is_strict_https_url, validate_manifest_setup, validate_plugin_name, ManifestSetup, PluginSpec,
    SetupAuthDecl,
};
use impromptu_core::redact::{redact_secrets, REDACTED};
use impromptu_core::BoxFut;
use impromptu_core::state::epoch_now_ms;
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use subtle::ConstantTimeEq as _;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Default bounded TTL for an interactive or device-code CLI login session (`5 min`).
pub const DEFAULT_AUTH_SESSION_TTL: Duration = Duration::from_secs(300);
const MIN_AUTH_SESSION_TTL: Duration = Duration::from_millis(100);
const MAX_AUTH_SESSION_TTL: Duration = Duration::from_secs(900);
const MAX_CONCURRENT_AUTH_SESSIONS: usize = 8;
const MAX_AUTH_STREAM_BYTES: usize = 64 * 1024;
const MAX_AUTH_RAW_LINE_BYTES: usize = 4 * 1024;
const MAX_AUTH_OUTPUT_LINES: usize = 32;
const MAX_AUTH_LINE_CHARS: usize = 240;
const INITIAL_SETTLE_WAIT: Duration = Duration::from_millis(450);
const CHALLENGE_COALESCE_WAIT: Duration = Duration::from_millis(100);
const PARTIAL_LINE_FLUSH_WAIT: Duration = Duration::from_millis(150);
const MAX_HOSTED_CALLBACK_URL_BYTES: usize = 4096;
const TERM_GRACE_WAIT: Duration = Duration::from_millis(80);
const CANCEL_REAP_WAIT: Duration = Duration::from_secs(2);

/// Belt-and-suspenders provider API-key environment variables always removed from CLI auth
/// subprocesses in addition to `scrub_std_child_env` and declared `[[setup.secrets]]` env vars.
const EXPLICIT_SCRUB_API_KEY_ENVS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "META_API_KEY",
    "GITHUB_TOKEN",
    "GH_TOKEN",
    "OPENROUTER_API_KEY",
    "CLAUDE_API_KEY",
    "CODEX_API_KEY",
    "XAI_API_KEY",
    "DEEPSEEK_API_KEY",
    "MISTRAL_API_KEY",
    "GROQ_API_KEY",
    "TOGETHER_API_KEY",
    "COHERE_API_KEY",
];

const SENSITIVE_LINE_MARKERS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token=",
    "id_token:",
    "\"id_token\"",
    "oauth_token",
    "session_token",
    "client_secret",
    "api_key=",
    "api_key:",
    "\"api_key\"",
    "apikey=",
    "apikey:",
    "\"apikey\"",
    "authorization:",
    "bearer ",
    "set-cookie:",
    "cookie:",
    "private_key",
    "-----begin ",
    "password=",
    "password:",
    "secret=",
    "secret:",
    "token=",
    "token:",
];

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "access_token",
    "refresh_token",
    "id_token",
    "token",
    "api_key",
    "apikey",
    "client_secret",
    "secret",
    "password",
    "bearer",
];

/// Closed action set for `POST /api/plugins/{name}/setup/auth`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupAuthAction {
    Login,
    DeviceLogin,
    Logout,
    Cancel,
}

impl SetupAuthAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::DeviceLogin => "device_login",
            Self::Logout => "logout",
            Self::Cancel => "cancel",
        }
    }
}

/// Lifecycle state of a managed CLI authentication subprocess session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupAuthSessionState {
    Running,
    AwaitingUser,
    AwaitingCallback,
    AwaitingCode,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl SetupAuthSessionState {
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Running | Self::AwaitingUser | Self::AwaitingCallback | Self::AwaitingCode
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::AwaitingUser => "awaiting_user",
            Self::AwaitingCallback => "awaiting_callback",
            Self::AwaitingCode => "awaiting_code",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Browser-facing completion mode for a CLI authentication challenge (`specs/cloud.md` §4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SetupAuthCallbackMode {
    DeviceCode,
    LoopbackUrl,
    OobCode,
}

/// Sanitized device-code / OAuth browser challenge surfaced from CLI login output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupAuthChallenge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_mode: Option<SetupAuthCallbackMode>,
    /// Display-only origin hint, e.g. `"http://localhost:54545"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_callback_origin: Option<String>,
    /// Exact bound callback path, e.g. `"/callback"` or `"/oauth2callback"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_callback_path: Option<String>,
    /// Remaining callback/OOB paste attempts before session burn (starts at `3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_attempts: Option<u8>,
}

/// Plaintext-free status snapshot of a CLI login/device-login/logout session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupAuthSessionView {
    pub session_id: String,
    pub plugin: String,
    pub action: SetupAuthAction,
    pub effective_action: SetupAuthAction,
    pub state: SetupAuthSessionState,
    pub command: String,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub expires_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<SetupAuthChallenge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// Request body for `POST /api/plugins/{name}/setup/auth` (strictly `deny_unknown_fields` so
/// arbitrary caller commands can never be supplied).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupAuthBody {
    pub action: SetupAuthAction,
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headless: Option<bool>,
    /// Optional `[setup.auth.presets.<id>]` selector for multi-preset runtimes (e.g. `acp`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
}

/// Write-only request body for `POST /api/plugins/{name}/setup/auth/callback` (`<= 8 KiB`).
/// Never echoes `callback_url` or `authorization_code` in `Debug`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupAuthCallbackBody {
    pub session_id: String,
    #[serde(default, deserialize_with = "deserialize_opt_zeroizing")]
    pub callback_url: Option<SecretInput>,
    #[serde(default, deserialize_with = "deserialize_opt_zeroizing")]
    pub authorization_code: Option<SecretInput>,
    #[serde(default)]
    pub confirmed: bool,
}

impl std::fmt::Debug for HttpSetupAuthCallbackBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpSetupAuthCallbackBody")
            .field("session_id", &self.session_id)
            .field("has_callback_url", &self.callback_url.is_some())
            .field("has_authorization_code", &self.authorization_code.is_some())
            .field("confirmed", &self.confirmed)
            .finish()
    }
}

/// Options for [`SetupAuthManager::submit_callback`] and [`api_setup_auth_callback`].
#[derive(Debug, Clone, Default)]
pub struct SetupAuthCallbackOptions {
    /// Optional shorter synchronous wait before returning `202 Accepted` (`pending: true`) while
    /// the CLI finishes token exchange (still bounded by the manager's `exchange_wait` watchdog).
    pub wait_timeout: Option<Duration>,
}

/// Plaintext-free response payload for `POST /api/plugins/{name}/setup/auth/callback` and
/// `setup.auth_callback_sealed`. Never echoes `callback_url`, `code`, `state`, or listener output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupAuthCallbackResponse {
    pub ok: bool,
    /// `true` when the callback was accepted and the CLI is still exchanging tokens (`202`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SetupAuthSessionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<SetupVerifyResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<PluginSetupReport>,
}

/// Request body for `POST /api/plugins/{name}/setup/auth/cancel`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupAuthCancelBody {
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Query selector for `DELETE /api/plugins/{name}/setup/auth`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpSetupAuthCancelQuery {
    #[serde(default)]
    pub confirmed: bool,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Response payload for `POST|GET|DELETE /api/plugins/{name}/setup/auth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupAuthResponse {
    pub ok: bool,
    pub plugin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SetupAuthSessionView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<PluginSetupReport>,
}

/// Optional async hook invoked once a background CLI auth session finishes (for cache
/// invalidation, `INBOX_KIND_SETUP_REQUIRED` sync, Store event emission, and `PluginHost`
/// reconciliation).
pub type AuthCompleteHook = Arc<
    dyn Fn(String, SetupAuthAction, SetupAuthSessionState) -> BoxFut<()> + Send + Sync,
>;

/// Bundled inputs for [`SetupAuthManager::execute_action`] (`DoorClass::TwoWay`).
pub struct SetupAuthExecRequest<'a> {
    pub spec: &'a PluginSpec,
    pub enabled: bool,
    pub body: &'a HttpSetupAuthBody,
    pub secret_store: &'a SecretStore,
    pub probe: Arc<dyn SetupProbe>,
}

/// Execution options for [`SetupAuthManager::execute_action`].
#[derive(Clone, Default)]
pub struct SetupAuthExecOptions {
    pub headless_or_remote: bool,
    pub on_complete: Option<AuthCompleteHook>,
}

#[derive(Default)]
struct SessionBridgeState {
    child_pgid: Option<u32>,
    loopback_enabled: bool,
    loopback_bridge_supported: bool,
    headless: bool,
    oob_code_stdin: bool,
    awaiting_user_code_line: bool,
    child_stdin: Option<tokio::process::ChildStdin>,
    loopback_binding: Option<LoopbackCallbackBinding>,
    loopback_bind_started: bool,
    loopback_bind_pending: bool,
    callback_in_flight: bool,
    oob_redeemed: bool,
    oob_failed_attempts: u8,
    terminal_override: Option<(SetupAuthSessionState, String)>,
    terminal_guidance: Option<String>,
    reserved_ports: BTreeSet<u16>,
    scrubbed_secrets: Vec<SecretInput>,
}

impl SessionBridgeState {
    fn add_scrub_secret(&mut self, secret: &str) {
        if !secret.is_empty() && !self.scrubbed_secrets.iter().any(|s| s.as_str() == secret) {
            self.scrubbed_secrets.push(Zeroizing::new(secret.to_string()));
        }
    }

    fn scrub_line(&self, line: &str) -> String {
        let mut out = line.to_string();
        for s in &self.scrubbed_secrets {
            if !s.is_empty() && out.contains(s.as_str()) {
                out = out.replace(s.as_str(), REDACTED);
            }
        }
        out
    }
}

struct ManagedAuthSession {
    view: SetupAuthSessionView,
    cancel: CancellationToken,
    progress: Arc<Notify>,
    reaped: CancellationToken,
    done: CancellationToken,
    bridge: SessionBridgeState,
}

/// Process-group-supervised manager for manifest-declared CLI login/device-login/logout sessions.
pub struct SetupAuthManager {
    shutdown: CancellationToken,
    session_ttl: Duration,
    exchange_wait: Duration,
    provider_homes_dir: Option<PathBuf>,
    reserved_ports: BTreeSet<u16>,
    seal_keyring: Arc<HostSealKeyring>,
    sessions: Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    next_seq: AtomicU64,
}

impl Default for SetupAuthManager {
    fn default() -> Self {
        Self::new(CancellationToken::new())
    }
}

impl SetupAuthManager {
    pub fn new(shutdown: CancellationToken) -> Self {
        Self {
            shutdown,
            session_ttl: DEFAULT_AUTH_SESSION_TTL,
            exchange_wait: CALLBACK_EXCHANGE_WAIT,
            provider_homes_dir: None,
            reserved_ports: BTreeSet::new(),
            seal_keyring: Arc::new(HostSealKeyring::new()),
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            next_seq: AtomicU64::new(1),
        }
    }

    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.session_ttl = ttl.clamp(MIN_AUTH_SESSION_TTL, MAX_AUTH_SESSION_TTL);
        self
    }

    /// Overrides the post-callback token-exchange deadline (capped at [`CALLBACK_EXCHANGE_WAIT`]).
    pub fn with_exchange_wait(mut self, wait: Duration) -> Self {
        self.exchange_wait = wait.clamp(Duration::from_millis(50), CALLBACK_EXCHANGE_WAIT);
        self
    }

    /// Configures the persistent `0700` `provider-homes/` root for scoped CLI OAuth state.
    pub fn with_provider_homes_dir(mut self, dir: PathBuf) -> Self {
        self.provider_homes_dir = Some(dir);
        self
    }

    /// Adds live `imp` triad ports to the loopback OAuth callback reserved-port denylist.
    pub fn with_reserved_ports(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
        self.reserved_ports.extend(ports);
        self
    }

    /// Shares an explicit volatile [`HostSealKeyring`] with this auth manager.
    pub fn with_seal_keyring(mut self, keyring: Arc<HostSealKeyring>) -> Self {
        self.seal_keyring = keyring;
        self
    }

    /// Returns the volatile boot-scoped [`HostSealKeyring`] used by sealed Direct-Store commands.
    pub fn seal_keyring(&self) -> &Arc<HostSealKeyring> {
        &self.seal_keyring
    }

    pub fn session_ttl(&self) -> Duration {
        self.session_ttl
    }

    /// Returns the latest known auth session snapshot for `plugin`, if any.
    pub fn get_session(&self, plugin: &str) -> Option<SetupAuthSessionView> {
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin)
            .map(|s| s.view.clone())
    }

    /// Cancels all active auth sessions and waits (bounded) for every PGID to be reaped.
    pub async fn shutdown(&self) {
        self.shutdown.cancel();
        let waiters: Vec<CancellationToken> = {
            let g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            g.values()
                .filter(|s| !s.reaped.is_cancelled())
                .map(|s| s.reaped.clone())
                .collect()
        };
        if waiters.is_empty() {
            return;
        }
        let deadline = tokio::time::Instant::now() + CANCEL_REAP_WAIT;
        for reaped in waiters {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            let _ = tokio::time::timeout(rem, reaped.cancelled()).await;
        }
    }

    /// Cancels an active auth session for `plugin` (`DoorClass::TwoWay`) and waits until its PGID
    /// is terminated and reaped.
    pub async fn cancel_session(
        &self,
        plugin_id: &str,
        session_id: Option<&str>,
    ) -> Result<SetupAuthResponse, SetupApiError> {
        let plugin = validate_plugin_name(plugin_id).map_err(SetupApiError::BadRequest)?;
        let (cancel_tok, done_tok, already_done) = {
            let g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = g.get(&plugin) else {
                return Err(SetupApiError::NotFound(format!(
                    "no CLI auth session exists for plugin '{plugin}'"
                )));
            };
            if let Some(req_id) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
                if sess.view.session_id != req_id {
                    return Err(SetupApiError::NotFound(format!(
                        "CLI auth session '{req_id}' not found for plugin '{plugin}'"
                    )));
                }
            }
            (
                sess.cancel.clone(),
                sess.done.clone(),
                !sess.view.state.is_active(),
            )
        };
        if !already_done {
            cancel_tok.cancel();
            let _ = tokio::time::timeout(CANCEL_REAP_WAIT, done_tok.cancelled()).await;
        }
        let view = self.get_session(&plugin);
        Ok(SetupAuthResponse {
            ok: true,
            plugin,
            message: Some(if already_done {
                "CLI auth session was already inactive.".into()
            } else {
                "CLI auth session cancelled and process group terminated.".into()
            }),
            guidance: None,
            session: view,
            setup: None,
        })
    }

    /// Executes a manifest-declared `login`, `device_login`, `logout`, or `cancel` action
    /// (`DoorClass::TwoWay`; callers enforce trusted-HTTP and active human Owner provenance).
    pub async fn execute_action(
        &self,
        req: SetupAuthExecRequest<'_>,
        opts: &SetupAuthExecOptions,
    ) -> Result<SetupAuthResponse, SetupApiError> {
        let SetupAuthExecRequest {
            spec,
            enabled,
            body,
            secret_store,
            probe,
        } = req;
        let plugin = validate_plugin_name(&spec.name).map_err(SetupApiError::BadRequest)?;
        if body.action == SetupAuthAction::Cancel {
            let mut res = self
                .cancel_session(&plugin, body.session_id.as_deref())
                .await?;
            res.setup =
                evaluate_setup_blocking(spec.clone(), enabled, secret_store.clone(), probe).await;
            return Ok(res);
        }

        let setup = spec
            .setup
            .as_ref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SetupApiError::Unsupported {
                message: format!("plugin '{plugin}' does not declare [setup]"),
                guidance: "This plugin does not declare CLI authentication steps.".into(),
            })?;
        validate_manifest_setup(&plugin, setup, &spec.cmd, &spec.env)
            .map_err(|e| SetupApiError::BadRequest(redact_secrets(&e)))?;
        validate_setup_onboarding(&plugin, setup)
            .map_err(|e| SetupApiError::BadRequest(redact_secrets(&e)))?;

        let Some(ref auth_decl) = setup.auth else {
            return Err(unsupported_no_auth_err(&plugin, setup));
        };
        let resolved_auth = resolve_auth_decl(auth_decl, spec, &setup.requires_binaries);
        let headless =
            opts.headless_or_remote || body.headless.unwrap_or_else(is_headless_host_env);

        let selected = select_manifest_auth_command(
            &plugin,
            setup,
            &resolved_auth,
            body.action,
            body.preset.as_deref(),
            headless,
        )?;
        let effective_action = selected.effective_action;
        let argv = selected.argv;
        let (exe, args) = resolve_executable_argv(&plugin, &argv)?;
        let raw_prog = match (body.preset.as_deref(), effective_action) {
            (Some(pid), SetupAuthAction::Login) => {
                auth_decl.presets.get(pid).and_then(|p| p.login_cmd.first())
            }
            (Some(pid), SetupAuthAction::DeviceLogin) => {
                auth_decl.presets.get(pid).and_then(|p| p.device_login_cmd.first())
            }
            (None, SetupAuthAction::Login) => auth_decl.login_cmd.first(),
            (None, SetupAuthAction::DeviceLogin) => auth_decl.device_login_cmd.first(),
            (_, SetupAuthAction::Logout) => auth_decl.logout_cmd.first(),
            (_, SetupAuthAction::Cancel) => None,
        }
        .cloned();
        if raw_prog.is_some() {
            let id_spec = spec.clone();
            let id_bins = setup.requires_binaries.clone();
            let id_probe = Arc::clone(&probe);
            tokio::task::spawn_blocking(move || {
                verify_auth_binary_identity(
                    raw_prog.as_deref(),
                    &id_spec,
                    &id_bins,
                    id_probe.as_ref(),
                )
            })
            .await
            .map_err(|_| SetupApiError::Internal("binary identity probe worker failed".into()))?
            .map_err(|e| SetupApiError::BadRequest(redact_secrets(&e.into_action_error())))?;
        }

        // Warm exact-literal redaction registry off the async executor so keychain I/O never stalls
        // Tokio worker threads.
        let warm_store = secret_store.clone();
        let _ = tokio::task::spawn_blocking(move || warm_store.warm_redaction_registry()).await;

        let now = epoch_now_ms();
        let seq = self.next_seq.fetch_add(1, Ordering::SeqCst);
        let session_id = format!("auth-{plugin}-{now}-{seq}");
        let expires_at_ms = now.saturating_add(
            i64::try_from(self.session_ttl.as_millis()).unwrap_or(i64::MAX),
        );
        let cmd_display = redact_secrets(&argv.join(" "));
        let session_cancel = self.shutdown.child_token();
        let progress = Arc::new(Notify::new());
        let reaped = CancellationToken::new();
        let done = CancellationToken::new();

        let initial_view = SetupAuthSessionView {
            session_id: session_id.clone(),
            plugin: plugin.clone(),
            action: body.action,
            effective_action,
            state: SetupAuthSessionState::Running,
            command: cmd_display.clone(),
            started_at_ms: now,
            updated_at_ms: now,
            finished_at_ms: None,
            expires_at_ms,
            exit_code: None,
            challenge: None,
            output_lines: Vec::new(),
            message: Some(format!("Running `{cmd_display}`...")),
            guidance: (effective_action == SetupAuthAction::DeviceLogin).then(|| {
                if selected.oob_code_stdin {
                    "Open the https:// sign-in URL and paste the authorization code (or enter the one-time code) to finish sign-in."
                        .to_string()
                } else {
                    "Open the https:// verification URL and enter the one-time code to finish sign-in."
                        .to_string()
                }
            }),
        };

        // Atomically check shutdown + reserve the per-plugin slot to prevent concurrent duplicates.
        {
            let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if self.shutdown.is_cancelled() {
                return Err(SetupApiError::Conflict(
                    "server is shutting down; cannot start a new CLI auth session".into(),
                ));
            }
            if let Some(existing) = g.get(&plugin) {
                if existing.view.state.is_active() {
                    return Err(SetupApiError::Conflict(format!(
                        "a CLI auth session is already active for plugin '{plugin}' (session_id={})",
                        existing.view.session_id
                    )));
                }
            }
            let active_total = g.values().filter(|s| s.view.state.is_active()).count();
            if active_total >= MAX_CONCURRENT_AUTH_SESSIONS {
                return Err(SetupApiError::Conflict(format!(
                    "maximum concurrent CLI auth sessions ({MAX_CONCURRENT_AUTH_SESSIONS}) reached; cancel or wait for an existing session"
                )));
            }
            g.insert(
                plugin.clone(),
                ManagedAuthSession {
                    view: initial_view,
                    cancel: session_cancel.clone(),
                    progress: Arc::clone(&progress),
                    reaped: reaped.clone(),
                    done: done.clone(),
                    bridge: SessionBridgeState {
                        loopback_enabled: effective_action != SetupAuthAction::Logout
                            && selected.loopback_callback,
                        loopback_bridge_supported: cfg!(target_os = "linux"),
                        headless,
                        oob_code_stdin: effective_action != SetupAuthAction::Logout
                            && selected.oob_code_stdin,
                        reserved_ports: self.reserved_ports.clone(),
                        ..SessionBridgeState::default()
                    },
                },
            );
        }

        // Scope persistent `0700` `provider-homes/<provider>` directory when configured.
        let scoped_provider_home = match (
            self.provider_homes_dir.as_deref(),
            selected.provider_home.as_deref(),
        ) {
            (Some(root), Some(home_name)) => match ensure_provider_home_dir(root, home_name) {
                Ok(dir) => Some((
                    dir,
                    selected
                        .provider_home_env
                        .clone()
                        .unwrap_or_else(|| "XDG_CONFIG_HOME".to_string()),
                )),
                Err(e) => {
                    let err_msg = redact_secrets(&e);
                    self.mark_spawn_failed(&plugin, &session_id, &err_msg);
                    return Err(SetupApiError::BadRequest(err_msg));
                }
            },
            _ => None,
        };

        // Build scrubbed child command (zero ambient or stored API-key env leakage).
        let mut cmd = build_scrubbed_auth_command(&exe, &args, setup);
        if headless || effective_action == SetupAuthAction::DeviceLogin {
            cmd.env("BROWSER", "/bin/false");
            cmd.env("NO_BROWSER", "true");
        }
        if let Some((ref home_dir, ref home_env)) = scoped_provider_home {
            cmd.env(home_env, home_dir);
        }
        // Pipe child stdin if and only if `[setup.auth]` declares `oob_code_stdin = true`
        // (`specs/cloud.md`, INV-CLOUD-07); all other sessions spawn with `ChildStdio::Null`.
        let stdin_mode = if effective_action != SetupAuthAction::Logout && selected.oob_code_stdin {
            ChildStdio::Piped
        } else {
            ChildStdio::Null
        };
        let mut group = match ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(stdin_mode),
            Some(ChildStdio::Piped),
            Some(ChildStdio::Piped),
        ) {
            Ok(g) => g,
            Err(e) => {
                let err_msg = redact_secrets(&format!("failed to spawn '{}': {e}", exe.display()));
                self.mark_spawn_failed(&plugin, &session_id, &err_msg);
                return Err(SetupApiError::BadRequest(err_msg));
            }
        };
        let child_pgid = group.id();
        let (stdin, stdout, stderr) = match group.take_tokio_pipes() {
            Ok(pipes) => pipes,
            Err(e) => {
                group.kill_group();
                let _ = group.wait();
                let err_msg = redact_secrets(&format!("failed to attach stdio pipes: {e}"));
                self.mark_spawn_failed(&plugin, &session_id, &err_msg);
                return Err(SetupApiError::Internal(err_msg));
            }
        };
        {
            let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = g.get_mut(&plugin) {
                if sess.view.session_id == session_id {
                    sess.bridge.child_pgid = Some(child_pgid);
                    sess.bridge.child_stdin = stdin;
                }
            }
        }

        let sup = SuperviseArgs {
            sessions: Arc::clone(&self.sessions),
            plugin: plugin.clone(),
            session_id: session_id.clone(),
            effective_action,
            group,
            stdout,
            stderr,
            cancel: session_cancel,
            shutdown: self.shutdown.clone(),
            ttl: self.session_ttl,
            progress: Arc::clone(&progress),
            reaped,
            done: done.clone(),
            on_complete: opts.on_complete.clone(),
            provider_home: scoped_provider_home.map(|(dir, _)| dir),
        };
        tokio::spawn(async move {
            supervise_auth_session(sup).await;
        });

        // Wait briefly so fast commands (`logout`, quick fake-CLI `login`) settle synchronously and
        // device-code / loopback flows capture their initial challenge before returning.
        let base_deadline = tokio::time::Instant::now() + INITIAL_SETTLE_WAIT;
        let bind_deadline = base_deadline + CALLBACK_BIND_RETRY_MAX;
        loop {
            let notified = progress.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let (cur, bind_pending) = {
                let g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                match g.get(&plugin) {
                    Some(s) => (Some(s.view.clone()), s.bridge.loopback_bind_pending),
                    None => (None, false),
                }
            };
            let is_done = done.is_cancelled() || cur.as_ref().is_some_and(|v| !v.state.is_active());
            let has_full_challenge = cur.as_ref().is_some_and(|v| {
                v.state == SetupAuthSessionState::AwaitingCallback
                    || (v.state == SetupAuthSessionState::AwaitingCode
                        && v.effective_action != SetupAuthAction::DeviceLogin)
                    || v.challenge
                        .as_ref()
                        .is_some_and(|c| c.verification_url.is_some() && c.user_code.is_some())
            });
            let has_partial_challenge =
                !bind_pending && cur.as_ref().and_then(|v| v.challenge.as_ref()).is_some();
            if is_done || has_full_challenge {
                break;
            }
            let active_deadline = if bind_pending { bind_deadline } else { base_deadline };
            let rem = active_deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break;
            }
            let wait_for = if has_partial_challenge {
                rem.min(CHALLENGE_COALESCE_WAIT)
            } else {
                rem
            };
            let timed_out = tokio::select! {
                _ = done.cancelled() => false,
                res = tokio::time::timeout(wait_for, notified) => res.is_err(),
            };
            if timed_out && has_partial_challenge {
                break;
            }
        }

        let view = self.get_session(&plugin);
        let is_done = view.as_ref().is_some_and(|v| !v.state.is_active());
        let ok = view.as_ref().is_some_and(|v| {
            matches!(
                v.state,
                SetupAuthSessionState::Running
                    | SetupAuthSessionState::AwaitingUser
                    | SetupAuthSessionState::AwaitingCallback
                    | SetupAuthSessionState::AwaitingCode
                    | SetupAuthSessionState::Completed
            )
        });
        let setup_report = if is_done {
            evaluate_setup_blocking(spec.clone(), enabled, secret_store.clone(), probe).await
        } else {
            None
        };
        Ok(SetupAuthResponse {
            ok,
            plugin,
            message: view.as_ref().and_then(|v| v.message.clone()),
            guidance: view.as_ref().and_then(|v| v.guidance.clone()),
            session: view,
            setup: setup_report,
        })
    }

    /// Submits a pasted loopback OAuth `callback_url` or single-line OOB `authorization_code` to an
    /// active session under the 10-point zero-SSRF, zero-log guard (`specs/cloud.md` §4.3).
    pub async fn submit_callback(
        &self,
        plugin_id: &str,
        body: HttpSetupAuthCallbackBody,
        opts: &SetupAuthCallbackOptions,
    ) -> Result<SetupAuthCallbackResponse, SetupAuthCallbackError> {
        let plugin = validate_plugin_name(plugin_id)
            .map_err(|e| SetupAuthCallbackError::new(400, E_CALLBACK_MALFORMED, e))?;
        if !body.confirmed {
            return Err(SetupAuthCallbackError::new(
                403,
                E_CALLBACK_FORBIDDEN,
                format!(
                    "explicit confirmation is required to submit OAuth callback for plugin '{plugin}'"
                ),
            ));
        }
        let req_session_id = body.session_id.trim();
        if req_session_id.is_empty() || req_session_id != body.session_id {
            return Err(SetupAuthCallbackError::new(
                400,
                E_CALLBACK_MALFORMED,
                "session_id must be a non-empty trimmed identifier",
            ));
        }

        enum Prepared {
            Reject {
                err: SetupAuthCallbackError,
                reap: Option<(CancellationToken, CancellationToken)>,
            },
            Loopback {
                target: ReplayTarget,
                child_pgid: u32,
                canonical_query: Zeroizing<String>,
                code: SecretInput,
                cancel: CancellationToken,
                done: CancellationToken,
                expires_at_ms: i64,
            },
            Oob {
                stdin: tokio::process::ChildStdin,
                code: SecretInput,
                cancel: CancellationToken,
                done: CancellationToken,
                expires_at_ms: i64,
            },
        }

        let now_ms = epoch_now_ms();
        let prepared = {
            let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            let Some(sess) = g.get_mut(&plugin) else {
                return Err(SetupAuthCallbackError::new(
                    404,
                    E_CALLBACK_NOT_FOUND,
                    format!("no CLI auth session exists for plugin '{plugin}'"),
                ));
            };
            if sess.view.session_id != req_session_id {
                return Err(SetupAuthCallbackError::new(
                    404,
                    E_CALLBACK_NOT_FOUND,
                    "CLI auth session_id does not match the active session",
                ));
            }
            if sess.bridge.callback_in_flight || sess.bridge.oob_redeemed {
                return Err(SetupAuthCallbackError::already_redeemed());
            }
            if let Some(ref b) = sess.bridge.loopback_binding {
                if b.redeemed {
                    return Err(SetupAuthCallbackError::already_redeemed());
                }
                if b.failed_attempts >= b.max_attempts {
                    return Err(SetupAuthCallbackError::locked());
                }
            }
            if sess.bridge.oob_failed_attempts >= MAX_CALLBACK_ATTEMPTS {
                return Err(SetupAuthCallbackError::locked());
            }
            if now_ms >= sess.view.expires_at_ms {
                return Err(SetupAuthCallbackError::new(
                    410,
                    E_CALLBACK_EXPIRED,
                    "CLI auth session has expired",
                ));
            }

            match sess.view.state {
                SetupAuthSessionState::AwaitingCallback => {
                    let validation = match (&body.callback_url, &body.authorization_code) {
                        (Some(raw_url), None) => match sess.bridge.loopback_binding.as_ref() {
                            Some(binding) => validate_callback_url(
                                raw_url.as_str(),
                                binding,
                                &sess.bridge.reserved_ports,
                            ),
                            None => Err(SetupAuthCallbackError::listener_gone()),
                        },
                        _ => Err(SetupAuthCallbackError::new(
                            400,
                            E_CALLBACK_MALFORMED,
                            "loopback callback requires callback_url and forbids authorization_code",
                        )),
                    };
                    match validation {
                        Err(err) => {
                            let (out_err, reap) = record_loopback_failure(sess, err);
                            Prepared::Reject { err: out_err, reap }
                        }
                        Ok(ValidatedCallback::OAuthError(err_code)) => {
                            if let Some(ref mut b) = sess.bridge.loopback_binding {
                                b.redeemed = true;
                                b.clear_state();
                            }
                            sess.view.challenge = None;
                            sess.bridge.terminal_override = Some((
                                SetupAuthSessionState::Failed,
                                format!("OAuth provider returned error: {err_code}."),
                            ));
                            Prepared::Reject {
                                err: SetupAuthCallbackError::new(
                                    400,
                                    E_CALLBACK_OAUTH_ERROR,
                                    format!("OAuth provider returned error: {err_code}"),
                                ),
                                reap: Some((sess.cancel.clone(), sess.done.clone())),
                            }
                        }
                        Ok(ValidatedCallback::Replay { canonical_query, code }) => {
                            let Some(binding) = sess.bridge.loopback_binding.as_ref() else {
                                return Err(SetupAuthCallbackError::listener_gone());
                            };
                            let target = ReplayTarget {
                                expected_host: binding.expected_host.clone(),
                                bound_loopback_ip: binding.bound_loopback_ip,
                                expected_port: binding.expected_port,
                                expected_path: binding.expected_path.clone(),
                            };
                            let child_pgid = binding.child_pgid;
                            sess.bridge.callback_in_flight = true;
                            Prepared::Loopback {
                                target,
                                child_pgid,
                                canonical_query,
                                code,
                                cancel: sess.cancel.clone(),
                                done: sess.done.clone(),
                                expires_at_ms: sess.view.expires_at_ms,
                            }
                        }
                    }
                }
                SetupAuthSessionState::AwaitingCode => {
                    let expected_url = sess
                        .view
                        .challenge
                        .as_ref()
                        .and_then(|c| c.verification_url.as_deref());
                    let validation = match (&body.callback_url, &body.authorization_code) {
                        (None, Some(code)) => {
                            resolve_oob_authorization_code(code.as_str(), expected_url)
                        }
                        _ => Err(SetupAuthCallbackError::new(
                            400,
                            E_CALLBACK_MALFORMED,
                            "oob_code session requires authorization_code and forbids callback_url",
                        )),
                    };
                    match validation {
                        Err(err) => {
                            sess.bridge.oob_failed_attempts =
                                sess.bridge.oob_failed_attempts.saturating_add(1);
                            let rem = MAX_CALLBACK_ATTEMPTS
                                .saturating_sub(sess.bridge.oob_failed_attempts);
                            if let Some(ref mut ch) = sess.view.challenge {
                                ch.remaining_attempts = Some(rem);
                            }
                            if rem == 0 {
                                sess.bridge.child_stdin.take();
                                sess.view.challenge = None;
                                sess.bridge.terminal_override = Some((
                                    SetupAuthSessionState::Failed,
                                    "Auth session locked after 3 invalid code attempts.".into(),
                                ));
                                Prepared::Reject {
                                    err: SetupAuthCallbackError::locked(),
                                    reap: Some((sess.cancel.clone(), sess.done.clone())),
                                }
                            } else {
                                Prepared::Reject {
                                    err: err.with_remaining_attempts(rem),
                                    reap: None,
                                }
                            }
                        }
                        Ok(code) => match sess.bridge.child_stdin.take() {
                            Some(stdin) => {
                                sess.bridge.oob_redeemed = true;
                                sess.bridge.add_scrub_secret(code.as_str());
                                scrub_session_output_lines(sess);
                                sess.view.challenge = None;
                                sess.view.state = SetupAuthSessionState::Running;
                                sess.view.message =
                                    Some("Exchanging authorization code with CLI...".into());
                                sess.view.updated_at_ms = now_ms;
                                Prepared::Oob {
                                    stdin,
                                    code,
                                    cancel: sess.cancel.clone(),
                                    done: sess.done.clone(),
                                    expires_at_ms: sess.view.expires_at_ms,
                                }
                            }
                            None => Prepared::Reject {
                                err: SetupAuthCallbackError::new(
                                    409,
                                    E_CALLBACK_INVALID_STATE,
                                    "OOB stdin pipe is no longer open for this session",
                                ),
                                reap: None,
                            },
                        },
                    }
                }
                _ if sess.bridge.loopback_binding.is_some() && !sess.view.state.is_active() => {
                    Prepared::Reject {
                        err: SetupAuthCallbackError::listener_gone(),
                        reap: None,
                    }
                }
                _ => Prepared::Reject {
                    err: SetupAuthCallbackError::new(
                        409,
                        E_CALLBACK_INVALID_STATE,
                        "CLI auth session is not awaiting a callback or authorization code",
                    ),
                    reap: None,
                },
            }
        };

        let (cancel, done, expires_at_ms) = match prepared {
            Prepared::Reject { err, reap } => {
                if let Some((cancel_tok, done_tok)) = reap {
                    cancel_tok.cancel();
                    let _ = tokio::time::timeout(CANCEL_REAP_WAIT, done_tok.cancelled()).await;
                }
                return Err(err);
            }
            Prepared::Loopback {
                target,
                child_pgid,
                canonical_query,
                code,
                cancel,
                done,
                expires_at_ms,
            } => {
                // Check 8: pre-connect PGID socket-owner re-check (anti-TOCTOU).
                let bound_ip = target.bound_loopback_ip;
                let port = target.expected_port;
                let still_owned = tokio::task::spawn_blocking(move || {
                    verify_bound_listener_owner(bound_ip, port, child_pgid)
                })
                .await
                .unwrap_or(false);

                let post_check = {
                    let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
                    let Some(sess) = g.get_mut(&plugin) else {
                        return Err(SetupAuthCallbackError::listener_gone());
                    };
                    if sess.view.session_id != req_session_id {
                        return Err(SetupAuthCallbackError::listener_gone());
                    }
                    sess.bridge.callback_in_flight = false;
                    if !still_owned || !sess.view.state.is_active() {
                        Err(record_loopback_failure(
                            sess,
                            SetupAuthCallbackError::listener_gone(),
                        ))
                    } else {
                        // Check 10: atomically flip `redeemed = true` strictly before connect.
                        if let Some(ref mut b) = sess.bridge.loopback_binding {
                            b.redeemed = true;
                            b.clear_state();
                        }
                        sess.bridge.add_scrub_secret(code.as_str());
                        scrub_session_output_lines(sess);
                        sess.view.challenge = None;
                        sess.view.state = SetupAuthSessionState::Running;
                        sess.view.message =
                            Some("Exchanging OAuth callback with CLI...".into());
                        sess.view.updated_at_ms = epoch_now_ms();
                        Ok(())
                    }
                };
                if let Err((err, reap)) = post_check {
                    if let Some((cancel_tok, done_tok)) = reap {
                        cancel_tok.cancel();
                        let _ = tokio::time::timeout(CANCEL_REAP_WAIT, done_tok.cancelled()).await;
                    }
                    return Err(err);
                }

                // Check 9: zero-DNS, zero-redirect, zero-proxy loopback GET replay.
                let replay_res = replay_loopback_callback(&target, &canonical_query).await;
                drop(canonical_query);
                drop(code);
                if let Err(err) = replay_res {
                    self.fail_and_reap(
                        &plugin,
                        req_session_id,
                        "Loopback OAuth callback replay failed.",
                        &cancel,
                        &done,
                    )
                    .await;
                    return Err(err);
                }
                (cancel, done, expires_at_ms)
            }
            Prepared::Oob { mut stdin, code, cancel, done, expires_at_ms } => {
                let mut line = Zeroizing::new(Vec::with_capacity(code.len() + 1));
                line.extend_from_slice(code.as_bytes());
                line.push(b'\n');
                drop(code);
                let write_ok = stdin.write_all(line.as_slice()).await.is_ok()
                    && stdin.flush().await.is_ok();
                let _ = stdin.shutdown().await;
                drop(stdin);
                drop(line);
                if !write_ok {
                    self.fail_and_reap(
                        &plugin,
                        req_session_id,
                        "Failed to deliver authorization code to CLI stdin.",
                        &cancel,
                        &done,
                    )
                    .await;
                    return Err(SetupAuthCallbackError::listener_gone());
                }
                (cancel, done, expires_at_ms)
            }
        };

        // Bound post-callback token exchange to `exchange_wait` (<= 30 s) capped by `expires_at_ms`.
        let rem_ms = expires_at_ms.saturating_sub(epoch_now_ms()).max(0);
        let ttl_cap = Duration::from_millis(u64::try_from(rem_ms).unwrap_or(0));
        let exchange_budget = self.exchange_wait.min(ttl_cap);
        let wd_sessions = Arc::clone(&self.sessions);
        let wd_plugin = plugin.clone();
        let wd_session_id = req_session_id.to_string();
        let wd_cancel = cancel.clone();
        let wd_done = done.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = wd_done.cancelled() => {}
                _ = tokio::time::sleep(exchange_budget) => {
                    set_terminal_override(
                        &wd_sessions,
                        &wd_plugin,
                        &wd_session_id,
                        SetupAuthSessionState::Failed,
                        "CLI token exchange timed out after callback delivery.",
                    );
                    wd_cancel.cancel();
                }
            }
        });

        let wait_for = opts.wait_timeout.map_or(exchange_budget, |w| w.min(exchange_budget));
        let finished = tokio::time::timeout(wait_for, done.cancelled()).await.is_ok();
        if !finished && opts.wait_timeout.is_none() {
            // Full exchange budget elapsed: wait briefly for the watchdog's PGID reap.
            set_terminal_override(
                &self.sessions,
                &plugin,
                req_session_id,
                SetupAuthSessionState::Failed,
                "CLI token exchange timed out after callback delivery.",
            );
            cancel.cancel();
            let _ = tokio::time::timeout(CANCEL_REAP_WAIT, done.cancelled()).await;
        }

        let mut view = self.get_session(&plugin);
        if let Some(ref mut v) = view {
            // Never return `challenge.verification_url` (which carries `state`) in a callback reply.
            v.challenge = None;
        }
        let pending = view.as_ref().is_some_and(|v| v.state.is_active());
        let ok = pending
            || view
                .as_ref()
                .is_some_and(|v| v.state == SetupAuthSessionState::Completed);
        Ok(SetupAuthCallbackResponse {
            ok,
            pending,
            plugin,
            message: view.as_ref().and_then(|v| v.message.clone()),
            session: view,
            verify: None,
            setup: None,
        })
    }

    async fn fail_and_reap(
        &self,
        plugin: &str,
        session_id: &str,
        msg: &str,
        cancel: &CancellationToken,
        done: &CancellationToken,
    ) {
        set_terminal_override(
            &self.sessions,
            plugin,
            session_id,
            SetupAuthSessionState::Failed,
            msg,
        );
        cancel.cancel();
        let _ = tokio::time::timeout(CANCEL_REAP_WAIT, done.cancelled()).await;
    }

    fn mark_spawn_failed(&self, plugin: &str, session_id: &str, err_msg: &str) {
        let mut g = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sess) = g.get_mut(plugin) {
            if sess.view.session_id == session_id {
                let now = epoch_now_ms();
                sess.view.state = SetupAuthSessionState::Failed;
                sess.view.updated_at_ms = now;
                sess.view.finished_at_ms = Some(now);
                sess.view.challenge = None;
                sess.view.message = Some(err_msg.to_string());
                sess.reaped.cancel();
                sess.done.cancel();
                sess.progress.notify_waiters();
            }
        }
    }
}

pub(crate) fn build_scrubbed_auth_command(
    exe: &Path,
    args: &[String],
    setup: &ManifestSetup,
) -> Command {
    let mut cmd = Command::new(exe);
    cmd.args(args);
    scrub_std_child_env(&mut cmd, &[]);
    for key in EXPLICIT_SCRUB_API_KEY_ENVS {
        cmd.env_remove(key);
    }
    for sec in &setup.secrets {
        cmd.env_remove(&sec.key);
        let ev = sec.effective_env_var();
        if !ev.is_empty() {
            cmd.env_remove(ev);
        }
    }
    cmd
}

fn unsupported_no_auth_err(plugin: &str, setup: &ManifestSetup) -> SetupApiError {
    let guidance = if let Some(first) = setup.secrets.first() {
        format!(
            "Configure {} via PUT /api/plugins/{plugin}/secrets or `imp secret set {} --pkg {plugin}`.",
            first.key, first.key
        )
    } else {
        format!("Plugin '{plugin}' does not declare CLI authentication commands.")
    };
    SetupApiError::Unsupported {
        message: format!(
            "plugin '{plugin}' is API-key only and does not declare CLI [setup.auth]"
        ),
        guidance,
    }
}

fn set_terminal_override(
    sessions: &Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    plugin: &str,
    session_id: &str,
    state: SetupAuthSessionState,
    msg: &str,
) {
    let mut g = sessions.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sess) = g.get_mut(plugin) {
        if sess.view.session_id == session_id && sess.bridge.terminal_override.is_none() {
            sess.bridge.terminal_override = Some((state, msg.to_string()));
        }
    }
}

fn scrub_session_output_lines(sess: &mut ManagedAuthSession) {
    if sess.bridge.scrubbed_secrets.is_empty() {
        return;
    }
    for line in &mut sess.view.output_lines {
        *line = sess.bridge.scrub_line(line);
    }
}

fn record_loopback_failure(
    sess: &mut ManagedAuthSession,
    err: SetupAuthCallbackError,
) -> (SetupAuthCallbackError, Option<(CancellationToken, CancellationToken)>) {
    let Some(ref mut binding) = sess.bridge.loopback_binding else {
        return (err, None);
    };
    binding.failed_attempts = binding.failed_attempts.saturating_add(1);
    let rem = binding.remaining_attempts();
    if let Some(ref mut ch) = sess.view.challenge {
        ch.remaining_attempts = Some(rem);
    }
    if rem == 0 {
        binding.clear_state();
        sess.bridge.child_stdin.take();
        sess.view.challenge = None;
        sess.bridge.terminal_override = Some((
            SetupAuthSessionState::Failed,
            "Callback session locked after 3 invalid attempts.".into(),
        ));
        (
            SetupAuthCallbackError::locked(),
            Some((sess.cancel.clone(), sess.done.clone())),
        )
    } else {
        (err.with_remaining_attempts(rem), None)
    }
}

struct SelectedAuthCommand {
    effective_action: SetupAuthAction,
    argv: Vec<String>,
    loopback_callback: bool,
    oob_code_stdin: bool,
    provider_home: Option<String>,
    provider_home_env: Option<String>,
}

fn select_manifest_auth_command(
    plugin: &str,
    setup: &ManifestSetup,
    auth: &SetupAuthDecl,
    action: SetupAuthAction,
    preset: Option<&str>,
    headless: bool,
) -> Result<SelectedAuthCommand, SetupApiError> {
    let (login_cmd, device_login_cmd, loopback_callback, oob_code_stdin, provider_home, provider_home_env) =
        if let Some(preset_id) = preset {
            let p = auth.presets.get(preset_id).ok_or_else(|| {
                SetupApiError::BadRequest(format!(
                    "plugin '{plugin}' does not declare [setup.auth.presets.{preset_id}]"
                ))
            })?;
            (
                &p.login_cmd,
                &p.device_login_cmd,
                p.loopback_callback,
                p.oob_code_stdin,
                p.provider_home.clone(),
                p.provider_home_env.clone(),
            )
        } else {
            (
                &auth.login_cmd,
                &auth.device_login_cmd,
                auth.loopback_callback,
                auth.oob_code_stdin,
                auth.provider_home.clone(),
                auth.provider_home_env.clone(),
            )
        };
    let make = |effective_action: SetupAuthAction, argv: Vec<String>| SelectedAuthCommand {
        effective_action,
        argv,
        loopback_callback,
        oob_code_stdin,
        provider_home: provider_home.clone(),
        provider_home_env: provider_home_env.clone(),
    };
    let api_fallback_hint = || -> String {
        if let Some(first) = setup.secrets.first() {
            format!(
                " Or configure an API key ({}) via PUT /api/plugins/{plugin}/secrets.",
                first.key
            )
        } else {
            String::new()
        }
    };
    match action {
        SetupAuthAction::Login => {
            if headless {
                if !device_login_cmd.is_empty() {
                    return Ok(make(SetupAuthAction::DeviceLogin, device_login_cmd.clone()));
                }
                if !login_cmd.is_empty() && (loopback_callback || oob_code_stdin) {
                    return Ok(make(SetupAuthAction::Login, login_cmd.clone()));
                }
                if !login_cmd.is_empty() {
                    return Err(SetupApiError::Unsupported {
                        message: format!(
                            "plugin '{plugin}' only declares an interactive local-browser login_cmd and cannot complete browser OAuth on a headless/remote session"
                        ),
                        guidance: format!(
                            "Run `{}` directly in a local terminal with browser access.{}",
                            login_cmd.join(" "),
                            api_fallback_hint()
                        ),
                    });
                }
            }
            if !login_cmd.is_empty() {
                return Ok(make(SetupAuthAction::Login, login_cmd.clone()));
            }
            if !device_login_cmd.is_empty() {
                return Ok(make(SetupAuthAction::DeviceLogin, device_login_cmd.clone()));
            }
            let help = auth.help.clone().unwrap_or_else(|| {
                format!(
                    "Sign in using the plugin's CLI directly.{}",
                    api_fallback_hint()
                )
            });
            Err(SetupApiError::Unsupported {
                message: format!(
                    "plugin '{plugin}' does not declare a manifest login_cmd or device_login_cmd"
                ),
                guidance: help,
            })
        }
        SetupAuthAction::DeviceLogin => {
            if !device_login_cmd.is_empty() {
                return Ok(make(SetupAuthAction::DeviceLogin, device_login_cmd.clone()));
            }
            let guidance = if !login_cmd.is_empty() {
                format!(
                    "Run `{}` in a local terminal with browser access.{}",
                    login_cmd.join(" "),
                    api_fallback_hint()
                )
            } else {
                auth.help.clone().unwrap_or_else(|| {
                    format!(
                        "Sign in using the plugin's CLI directly.{}",
                        api_fallback_hint()
                    )
                })
            };
            Err(SetupApiError::Unsupported {
                message: format!("plugin '{plugin}' does not declare device_login_cmd"),
                guidance,
            })
        }
        SetupAuthAction::Logout => {
            if !auth.logout_cmd.is_empty() {
                return Ok(make(SetupAuthAction::Logout, auth.logout_cmd.clone()));
            }
            Err(SetupApiError::Unsupported {
                message: format!("plugin '{plugin}' does not declare logout_cmd"),
                guidance: auth.help.clone().unwrap_or_else(|| {
                    format!(
                        "Sign out directly via the '{plugin}' CLI or remove its stored credentials."
                    )
                }),
            })
        }
        SetupAuthAction::Cancel => Err(SetupApiError::BadRequest(
            "cancel action does not spawn a subprocess".into(),
        )),
    }
}

fn resolve_executable_argv(
    plugin: &str,
    argv: &[String],
) -> Result<(PathBuf, Vec<String>), SetupApiError> {
    let Some((prog, rest)) = argv.split_first() else {
        return Err(SetupApiError::BadRequest(format!(
            "plugin '{plugin}' auth command is empty"
        )));
    };
    if argv
        .iter()
        .any(|a| a.is_empty() || a.bytes().any(|b| b < 0x20 || b == 0x7f))
    {
        return Err(SetupApiError::BadRequest(format!(
            "plugin '{plugin}' auth command contains invalid control characters"
        )));
    }
    if is_shell_wrapper_cmd(argv) {
        return Err(SetupApiError::BadRequest(format!(
            "plugin '{plugin}' auth command must not invoke a shell wrapper"
        )));
    }
    let prog_path = Path::new(prog);
    let exe = if prog_path.components().count() > 1 {
        if !is_executable_file(prog_path) {
            return Err(SetupApiError::BadRequest(format!(
                "configured auth binary '{}' is not an executable file",
                redact_secrets(prog)
            )));
        }
        prog_path.to_path_buf()
    } else {
        find_on_path(prog).ok_or_else(|| {
            SetupApiError::BadRequest(format!(
                "auth CLI binary '{}' not found on PATH; install the CLI first",
                redact_secrets(prog)
            ))
        })?
    };
    Ok((exe, rest.to_vec()))
}

enum WaitOutcome {
    Exited(i32),
    Cancelled,
    TimedOut,
}

struct SuperviseArgs {
    sessions: Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    plugin: String,
    session_id: String,
    effective_action: SetupAuthAction,
    group: ChildProcessGroup,
    stdout: Option<tokio::process::ChildStdout>,
    stderr: Option<tokio::process::ChildStderr>,
    cancel: CancellationToken,
    shutdown: CancellationToken,
    ttl: Duration,
    progress: Arc<Notify>,
    reaped: CancellationToken,
    done: CancellationToken,
    on_complete: Option<AuthCompleteHook>,
    provider_home: Option<PathBuf>,
}

async fn supervise_auth_session(args: SuperviseArgs) {
    let SuperviseArgs {
        sessions,
        plugin,
        session_id,
        effective_action,
        mut group,
        stdout,
        stderr,
        cancel,
        shutdown,
        ttl,
        progress,
        reaped,
        done,
        on_complete,
        provider_home,
    } = args;

    let out_task = stdout.map(|s| {
        let sessions = Arc::clone(&sessions);
        let plugin = plugin.clone();
        let session_id = session_id.clone();
        tokio::spawn(async move {
            drain_auth_stream(s, sessions, plugin, session_id).await;
        })
    });
    let err_task = stderr.map(|s| {
        let sessions = Arc::clone(&sessions);
        let plugin = plugin.clone();
        let session_id = session_id.clone();
        tokio::spawn(async move {
            drain_auth_stream(s, sessions, plugin, session_id).await;
        })
    });

    let deadline = tokio::time::Instant::now() + ttl;
    let outcome = loop {
        match group.try_wait() {
            Ok(Some(status)) => {
                group.disarm();
                break WaitOutcome::Exited(status.code().unwrap_or(1));
            }
            Ok(None) => {}
            Err(_) => {
                reap_group_async(group).await;
                break WaitOutcome::Exited(1);
            }
        }
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                reap_group_async(group).await;
                break WaitOutcome::Cancelled;
            }
            _ = tokio::time::sleep_until(deadline) => {
                reap_group_async(group).await;
                break WaitOutcome::TimedOut;
            }
            _ = tokio::time::sleep(Duration::from_millis(15)) => {}
        }
    };

    let flush_wait = Duration::from_millis(250);
    if let Some(mut t) = out_task {
        tokio::select! {
            _ = &mut t => {}
            _ = tokio::time::sleep(flush_wait) => {
                t.abort();
            }
        }
    }
    if let Some(mut t) = err_task {
        tokio::select! {
            _ = &mut t => {}
            _ = tokio::time::sleep(flush_wait) => {
                t.abort();
            }
        }
    }

    // Signal PGID reap completion immediately so server shutdown() never blocks on on_complete.
    reaped.cancel();

    let (mut final_state, exit_code, mut msg) = match outcome {
        WaitOutcome::Exited(0) => (
            SetupAuthSessionState::Completed,
            Some(0),
            match effective_action {
                SetupAuthAction::Logout => "Signed out of CLI account.".to_string(),
                _ => "CLI sign-in completed.".to_string(),
            },
        ),
        WaitOutcome::Exited(code) => (
            SetupAuthSessionState::Failed,
            Some(code),
            format!(
                "CLI {} exited with status {code}.",
                effective_action.as_str()
            ),
        ),
        WaitOutcome::Cancelled => (
            SetupAuthSessionState::Cancelled,
            None,
            "CLI auth session cancelled.".to_string(),
        ),
        WaitOutcome::TimedOut => (
            SetupAuthSessionState::TimedOut,
            None,
            format!(
                "CLI {} timed out after {}s.",
                effective_action.as_str(),
                ttl.as_secs().max(1)
            ),
        ),
    };

    let mut had_terminal_override = false;
    if let Some((ov_state, ov_msg)) = {
        let g = sessions.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&plugin)
            .filter(|s| s.view.session_id == session_id)
            .and_then(|s| s.bridge.terminal_override.clone())
    } {
        final_state = ov_state;
        msg = ov_msg;
        had_terminal_override = true;
    }

    if final_state == SetupAuthSessionState::Completed {
        if let Some(home_dir) = provider_home {
            let norm = tokio::task::spawn_blocking(move || normalize_provider_home_modes(&home_dir))
                .await
                .unwrap_or_else(|_| Err("provider-home normalization worker failed".into()));
            if let Err(err) = norm {
                final_state = SetupAuthSessionState::Failed;
                msg = format!("CLI credential directory check failed: {}", redact_secrets(&err));
            }
        }
    }

    // Run cache invalidation, Inbox sync, and PluginHost reconcile BEFORE publishing the terminal
    // state so any caller observing `Completed`/`Cancelled`/etc. sees fresh non-stale setup state.
    // Skip entirely during server shutdown so shutdown never spawns fresh setup probes.
    if !shutdown.is_cancelled() {
        if let Some(hook) = on_complete {
            hook(plugin.clone(), effective_action, final_state).await;
        }
    }

    {
        let mut g = sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sess) = g.get_mut(&plugin) {
            if sess.view.session_id == session_id {
                let now = epoch_now_ms();
                scrub_session_output_lines(sess);
                let ov_guidance = sess.bridge.terminal_guidance.take();
                if had_terminal_override {
                    if let Some(g_text) = ov_guidance {
                        sess.view.guidance =
                            Some(redact_secrets(&sess.bridge.scrub_line(&g_text)));
                    }
                } else if final_state == SetupAuthSessionState::Failed {
                    if let Some(code) = exit_code.filter(|c| *c != 0) {
                        let (diag_msg, diag_guidance) = format_auth_failure_diagnostic(
                            effective_action,
                            code,
                            &sess.view.command,
                            &sess.view.output_lines,
                        );
                        msg = diag_msg;
                        sess.view.guidance =
                            Some(redact_secrets(&sess.bridge.scrub_line(&diag_guidance)));
                    }
                } else if final_state == SetupAuthSessionState::TimedOut {
                    sess.view.guidance = Some(format!(
                        "Run `{}` in a terminal to complete sign-in, then click Verify CLI.",
                        sess.view.command
                    ));
                }
                sess.view.state = final_state;
                sess.view.updated_at_ms = now;
                sess.view.finished_at_ms = Some(now);
                sess.view.exit_code = exit_code;
                sess.view.challenge = None;
                sess.view.message = Some(redact_secrets(&sess.bridge.scrub_line(&msg)));
                sess.bridge.child_stdin.take();
                sess.bridge.loopback_bind_pending = false;
                if let Some(ref mut b) = sess.bridge.loopback_binding {
                    b.clear_state();
                }
                sess.bridge.scrubbed_secrets.clear();
            }
        }
    }

    done.cancel();
    progress.notify_waiters();
}

async fn reap_group_async(mut group: ChildProcessGroup) {
    group.signal_term();
    let grace = tokio::time::Instant::now() + TERM_GRACE_WAIT;
    while tokio::time::Instant::now() < grace {
        if !group.is_group_alive() {
            group.disarm();
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    group.kill_group();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = group.wait();
    })
    .await;
}

async fn drain_auth_stream<R: AsyncRead + Unpin>(
    reader: R,
    sessions: Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    plugin: String,
    session_id: String,
) {
    let mut limited = reader.take(MAX_AUTH_STREAM_BYTES as u64);
    let mut chunk = [0u8; 4096];
    let mut line_buf: Vec<u8> = Vec::new();
    let mut dropping_overflow_line = false;

    loop {
        let read_res = if line_buf.is_empty() {
            limited.read(&mut chunk).await
        } else {
            match tokio::time::timeout(PARTIAL_LINE_FLUSH_WAIT, limited.read(&mut chunk)).await {
                Ok(res) => res,
                Err(_) => {
                    // Flush trailing-newline-less interactive prompts (e.g. `Paste code: `)
                    // while the child blocks on stdin instead of waiting until EOF.
                    let line = String::from_utf8_lossy(&line_buf);
                    if let Some(pending) =
                        record_auth_output_line(&sessions, &plugin, &session_id, &line)
                    {
                        spawn_loopback_bind(
                            Arc::clone(&sessions),
                            plugin.clone(),
                            session_id.clone(),
                            pending,
                        );
                    }
                    line_buf.clear();
                    continue;
                }
            }
        };
        let n = match read_res {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &chunk[..n] {
            if b == b'\n' || b == b'\r' {
                if !line_buf.is_empty() {
                    let raw = String::from_utf8_lossy(&line_buf);
                    if let Some(pending) =
                        record_auth_output_line(&sessions, &plugin, &session_id, &raw)
                    {
                        spawn_loopback_bind(
                            Arc::clone(&sessions),
                            plugin.clone(),
                            session_id.clone(),
                            pending,
                        );
                    }
                    line_buf.clear();
                }
                dropping_overflow_line = false;
            } else if !dropping_overflow_line {
                if line_buf.len() < MAX_AUTH_RAW_LINE_BYTES {
                    line_buf.push(b);
                } else {
                    dropping_overflow_line = true;
                }
            }
        }
    }
    if !line_buf.is_empty() {
        let raw = String::from_utf8_lossy(&line_buf);
        if let Some(pending) = record_auth_output_line(&sessions, &plugin, &session_id, &raw) {
            spawn_loopback_bind(
                Arc::clone(&sessions),
                plugin.clone(),
                session_id.clone(),
                pending,
            );
        }
    }

    // Drain any remaining bytes past `MAX_AUTH_STREAM_BYTES` to sink so chatty CLIs never hit
    // `SIGPIPE`/`EPIPE` on a closed pipe.
    let mut rest = limited.into_inner();
    let _ = tokio::io::copy(&mut rest, &mut tokio::io::sink()).await;
}

struct PendingLoopbackBind {
    candidate: LoopbackCandidate,
    child_pgid: u32,
}

fn spawn_loopback_bind(
    sessions: Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    plugin: String,
    session_id: String,
    pending: PendingLoopbackBind,
) {
    tokio::spawn(async move {
        let port = pending.candidate.expected_port;
        let child_pgid = pending.child_pgid;
        let bound =
            wait_for_loopback_listener_owner(port, child_pgid, CALLBACK_BIND_RETRY_MAX).await;
        let mut notify: Option<Arc<Notify>> = None;
        let mut cancel_to_reap: Option<CancellationToken> = None;
        {
            let mut g = sessions.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sess) = g.get_mut(&plugin) {
                if sess.view.session_id == session_id && sess.view.state.is_active() {
                    sess.bridge.loopback_bind_pending = false;
                    match bound {
                        Some(bound_loopback_ip) => {
                            let origin = format!(
                                "http://{}:{}",
                                pending.candidate.expected_host, pending.candidate.expected_port
                            );
                            let path = pending.candidate.expected_path.clone();
                            sess.bridge.loopback_binding = Some(LoopbackCallbackBinding {
                                expected_host: pending.candidate.expected_host,
                                bound_loopback_ip,
                                expected_port: pending.candidate.expected_port,
                                expected_path: pending.candidate.expected_path,
                                expected_state: pending.candidate.expected_state,
                                child_pgid,
                                redeemed: false,
                                failed_attempts: 0,
                                max_attempts: MAX_CALLBACK_ATTEMPTS,
                            });
                            let ch = sess
                                .view
                                .challenge
                                .get_or_insert_with(SetupAuthChallenge::default);
                            ch.callback_mode = Some(SetupAuthCallbackMode::LoopbackUrl);
                            ch.expected_callback_origin = Some(origin);
                            ch.expected_callback_path = Some(path);
                            ch.remaining_attempts = Some(MAX_CALLBACK_ATTEMPTS);
                            sess.view.state = SetupAuthSessionState::AwaitingCallback;
                            sess.view.message = Some(
                                "Open the sign-in link, then paste the redirected localhost callback URL."
                                    .into(),
                            );
                            sess.view.updated_at_ms = epoch_now_ms();
                            notify = Some(Arc::clone(&sess.progress));
                        }
                        None => {
                            sess.view.challenge = None;
                            sess.bridge.terminal_override = Some((
                                SetupAuthSessionState::Failed,
                                "Loopback OAuth listener could not be verified as owned by the CLI process group."
                                    .into(),
                            ));
                            cancel_to_reap = Some(sess.cancel.clone());
                            notify = Some(Arc::clone(&sess.progress));
                        }
                    }
                }
            }
        }
        if let Some(c) = cancel_to_reap {
            c.cancel();
        }
        if let Some(n) = notify {
            n.notify_waiters();
        }
    });
}

fn record_auth_output_line(
    sessions: &Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    plugin: &str,
    session_id: &str,
    raw_line: &str,
) -> Option<PendingLoopbackBind> {
    let full_clean = sanitize_auth_line_uncapped(raw_line)?;
    let url = extract_https_verification_url(&full_clean);
    let mut notify: Option<Arc<Notify>> = None;
    let mut pending_bind: Option<PendingLoopbackBind> = None;
    let mut cancel_to_reap: Option<CancellationToken> = None;
    {
        let mut g = sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sess) = g.get_mut(plugin) {
            if sess.view.session_id == session_id && sess.view.state.is_active() {
                let after_code_label = std::mem::take(&mut sess.bridge.awaiting_user_code_line);
                let code = extract_user_code_with_context(&full_clean, after_code_label);
                if code.is_none() && line_has_user_code_label(&full_clean) {
                    sess.bridge.awaiting_user_code_line = true;
                }
                let mut display_src = full_clean.clone();
                let mut new_loopback: Option<LoopbackCandidate> = None;
                if sess.view.effective_action != SetupAuthAction::Logout
                    && sess.bridge.loopback_enabled
                {
                    if let Some(ref u) = url {
                        if let Some(cand) =
                            extract_loopback_candidate(u, &sess.bridge.reserved_ports)
                        {
                            // Keep OAuth `state` strictly out of `output_lines`; it may appear
                            // solely in the initial Owner-only `challenge.verification_url`.
                            sess.bridge.add_scrub_secret(cand.expected_state.as_str());
                            display_src = display_src.replace(u.as_str(), "[oauth consent url]");
                            scrub_session_output_lines(sess);
                            new_loopback = Some(cand);
                        }
                    }
                }
                let scrubbed = sess.bridge.scrub_line(&display_src);
                let display: String = scrubbed.chars().take(MAX_AUTH_LINE_CHARS).collect();
                if sess.view.output_lines.len() >= MAX_AUTH_OUTPUT_LINES {
                    sess.view.output_lines.remove(0);
                }
                sess.view.output_lines.push(display);

                let already_redeemed = sess.bridge.oob_redeemed
                    || sess.bridge.callback_in_flight
                    || sess
                        .bridge
                        .loopback_binding
                        .as_ref()
                        .is_some_and(|b| b.redeemed);
                let mut challenge_changed = false;
                if sess.view.effective_action != SetupAuthAction::Logout
                    && !already_redeemed
                    && (url.is_some() || code.is_some())
                {
                    let ch = sess.view.challenge.get_or_insert_with(SetupAuthChallenge::default);
                    if ch.verification_url.is_none() {
                        if let Some(u) = url {
                            ch.verification_url = Some(u);
                            challenge_changed = true;
                        }
                    }
                    if ch.user_code.is_none() && new_loopback.is_none() {
                        if let Some(c) = code {
                            ch.user_code = Some(c);
                            challenge_changed = true;
                        }
                    }
                    if let (Some(candidate), Some(child_pgid)) =
                        (new_loopback, sess.bridge.child_pgid)
                    {
                        if !sess.bridge.loopback_bind_started {
                            // Close unused piped stdin once a loopback redirect_uri is captured.
                            sess.bridge.child_stdin.take();
                            sess.bridge.loopback_bind_started = true;
                            if sess.bridge.loopback_bridge_supported {
                                sess.bridge.loopback_bind_pending = true;
                                pending_bind = Some(PendingLoopbackBind { candidate, child_pgid });
                            } else if !sess.bridge.headless {
                                // Local desktop without `/proc` (e.g. macOS/Windows): the user's
                                // browser reaches the CLI's loopback listener directly, so keep
                                // the session alive without offering unverified callback replay.
                                ch.callback_mode = None;
                                ch.remaining_attempts = None;
                                sess.view.state = SetupAuthSessionState::AwaitingUser;
                                sess.view.message = Some(
                                    "Complete sign-in in your browser using the link below; sign-in finishes automatically."
                                        .into(),
                                );
                                sess.view.guidance = Some(
                                    "If your browser did not open automatically, click the sign-in link above."
                                        .into(),
                                );
                            } else {
                                // Remote/headless host without `/proc`: keep callback replay
                                // fail-closed with an actionable diagnostic instead of a
                                // misleading listener-ownership timeout.
                                sess.view.challenge = None;
                                sess.bridge.terminal_override = Some((
                                    SetupAuthSessionState::Failed,
                                    "Remote loopback OAuth callback replay is not supported on this OS because listener ownership cannot be verified."
                                        .into(),
                                ));
                                sess.bridge.terminal_guidance = Some(format!(
                                    "Run `{}` in a local terminal with browser access, use a headless/no-browser sign-in command, or save an API key instead.",
                                    sess.view.command
                                ));
                                cancel_to_reap = Some(sess.cancel.clone());
                            }
                            challenge_changed = true;
                        }
                    } else if !sess.bridge.loopback_bind_started
                        && ch.verification_url.is_some()
                        && ch.user_code.is_none()
                        && sess.bridge.oob_code_stdin
                        && sess.bridge.child_stdin.is_some()
                    {
                        ch.callback_mode = Some(SetupAuthCallbackMode::OobCode);
                        ch.remaining_attempts = Some(
                            MAX_CALLBACK_ATTEMPTS.saturating_sub(sess.bridge.oob_failed_attempts),
                        );
                        sess.view.state = SetupAuthSessionState::AwaitingCode;
                        sess.view.message = Some(
                            "Open the sign-in link, then paste the one-time authorization code."
                                .into(),
                        );
                        challenge_changed = true;
                    } else if !sess.bridge.loopback_bind_started {
                        if ch.user_code.is_some()
                            || sess.view.effective_action == SetupAuthAction::DeviceLogin
                        {
                            ch.callback_mode = Some(SetupAuthCallbackMode::DeviceCode);
                            ch.remaining_attempts = None;
                        }
                        sess.view.state = SetupAuthSessionState::AwaitingUser;
                        sess.view.message =
                            Some("Complete sign-in using the verification link/code.".into());
                    }
                }
                sess.view.updated_at_ms = epoch_now_ms();
                if challenge_changed {
                    notify = Some(Arc::clone(&sess.progress));
                }
            }
        }
    }
    if let Some(c) = cancel_to_reap {
        c.cancel();
    }
    if let Some(n) = notify {
        n.notify_waiters();
    }
    pending_bind
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out
}

fn looks_like_jwt(s: &str) -> bool {
    s.split_whitespace().any(|tok| {
        let trimmed = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-' && c != '_');
        let mut parts = trimmed.split('.');
        let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        a.starts_with("eyJ") && a.len() >= 10 && b.len() >= 10 && c.len() >= 10
    })
}

fn sanitize_auth_line_uncapped(raw: &str) -> Option<String> {
    let no_ansi = strip_ansi(raw);
    let trimmed = no_ansi.trim();
    if trimmed.is_empty() {
        return None;
    }
    let redacted = redact_secrets(trimmed);
    if redacted.contains(REDACTED) {
        return None;
    }
    let low = redacted.to_ascii_lowercase();
    if SENSITIVE_LINE_MARKERS.iter().any(|m| low.contains(m)) || looks_like_jwt(&redacted) {
        return None;
    }
    Some(redacted)
}

/// Scrubs ANSI escapes, control bytes, registered exact-literal secrets, and token/secret lines,
/// capping display text to `MAX_AUTH_LINE_CHARS`.
#[cfg(test)]
pub(crate) fn sanitize_auth_line(raw: &str) -> Option<String> {
    sanitize_auth_line_uncapped(raw).map(|s| s.chars().take(MAX_AUTH_LINE_CHARS).collect())
}

/// Extracts and validates the first strict `https://` verification URL from a sanitized output
/// line, rejecting `javascript:`, `http:`, `file:`, embedded credentials, and sensitive query keys.
pub(crate) fn extract_https_verification_url(line: &str) -> Option<String> {
    let mut offset = 0usize;
    while let Some(rel) = line[offset..].find("https://") {
        let idx = offset + rel;
        let tail = &line[idx..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`'))
            .unwrap_or(tail.len());
        let at_token_start = idx == 0
            || line[..idx].chars().next_back().is_some_and(|prev| {
                prev.is_whitespace() || matches!(prev, '(' | '[' | '{' | '<' | '"' | '\'' | '`')
            });
        if at_token_start {
            let raw_cand = tail[..end].trim_end_matches(|c: char| {
                matches!(c, '.' | ',' | ';' | ':' | ')' | ']' | '}' | '!' | '?')
            });
            if is_strict_https_url(raw_cand) && !raw_cand.contains(REDACTED) {
                if let Ok(url) = Url::parse(raw_cand) {
                    let query_has_secret = url.query_pairs().any(|(k, _)| {
                        let kl = k.to_ascii_lowercase();
                        SENSITIVE_QUERY_KEYS
                            .iter()
                            .any(|s| kl == *s || kl.ends_with("_token") || kl.ends_with("_secret"))
                    });
                    if url.scheme() == "https"
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.host_str().is_some()
                        && !query_has_secret
                    {
                        return Some(url.as_str().to_string());
                    }
                }
            }
        }
        offset = idx + end.max(1);
    }
    None
}

fn is_url_like_token(tok: &str) -> bool {
    let tl = tok.to_ascii_lowercase();
    tl.contains("://")
        || tl.starts_with("javascript:")
        || tl.starts_with("file:")
        || tl.starts_with("data:")
}

fn is_valid_user_code_token(tok: &str) -> bool {
    let len = tok.len();
    if !(4..=24).contains(&len) || tok.contains(REDACTED) {
        return false;
    }
    if tok.starts_with('-') || tok.ends_with('-') || tok.contains("--") {
        return false;
    }
    let has_upper_or_digit = tok.bytes().any(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    has_upper_or_digit
        && tok
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
}

const USER_CODE_LABELS: &[&str] = &[
    "one-time code",
    "verification code",
    "device code",
    "user code",
    "enter code",
    "code:",
    "code is",
];

fn line_has_user_code_label(line: &str) -> bool {
    let low = line.to_ascii_lowercase();
    USER_CODE_LABELS.iter().any(|label| low.contains(label))
}

/// Extracts a short one-time device-auth user code (e.g. `ABCD-1234`) from a sanitized output line,
/// skipping URL tokens so same-line `Visit https://... and enter code: ABCD-1234` works while
/// URL path/query segments are never misclassified as user codes.
#[cfg(test)]
pub(crate) fn extract_user_code(line: &str) -> Option<String> {
    extract_user_code_with_context(line, false)
}

fn extract_user_code_with_context(line: &str, after_code_label: bool) -> Option<String> {
    let stripped: String = line
        .split_whitespace()
        .filter(|tok| !is_url_like_token(tok))
        .collect::<Vec<_>>()
        .join(" ");
    if stripped.is_empty() {
        return None;
    }
    let low = stripped.to_ascii_lowercase();
    for label in USER_CODE_LABELS {
        if let Some(pos) = low.find(label) {
            let after = &stripped[pos + label.len()..];
            for raw_tok in after.split_whitespace().take(4) {
                let tok = raw_tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
                if is_valid_user_code_token(tok) {
                    return Some(tok.to_string());
                }
            }
        }
    }
    // Fallback: standalone hyphenated RFC 8628 style code token (e.g. `ABCD-1234`, `WXYZ-9876`,
    // or all-letter `ABCD-EFGHJ` on the line directly after a `one-time code` prompt).
    let single_token = !stripped.contains(char::is_whitespace);
    for raw_tok in stripped.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        if tok.contains('-') && (7..=19).contains(&tok.len()) && is_valid_user_code_token(tok) {
            let segs: Vec<&str> = tok.split('-').collect();
            if (2..=3).contains(&segs.len())
                && segs.iter().all(|s| (3..=6).contains(&s.len()))
                && (tok.bytes().any(|b| b.is_ascii_digit()) || (after_code_label && single_token))
            {
                return Some(tok.to_string());
            }
        }
    }
    None
}

/// Validates an OOB `authorization_code`, or extracts and validates `code` (checking `state` in
/// constant time against `expected_verification_url` when present) when a user pastes a full
/// hosted `https://` OAuth callback URL (e.g. `agy login --no-browser`).
fn resolve_oob_authorization_code(
    raw: &str,
    expected_verification_url: Option<&str>,
) -> Result<Zeroizing<String>, SetupAuthCallbackError> {
    if !raw.starts_with("https://") {
        validate_oob_code(raw)?;
        return Ok(Zeroizing::new(raw.to_string()));
    }
    if raw.len() > MAX_HOSTED_CALLBACK_URL_BYTES
        || raw
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "authorization callback URL is malformed",
        ));
    }
    let parsed = Url::parse(raw).map_err(|_| {
        SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "authorization callback URL is malformed",
        )
    })?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "authorization callback URL must be a plain https:// URL without credentials or fragment",
        ));
    }
    let mut code: Option<Zeroizing<String>> = None;
    let mut state: Option<String> = None;
    let mut has_error = false;
    for (k, v) in parsed.query_pairs() {
        match k.as_ref() {
            "error" => has_error = true,
            "code" => {
                if code.is_some() {
                    return Err(SetupAuthCallbackError::new(
                        400,
                        E_CALLBACK_MALFORMED,
                        "authorization callback URL contains duplicate code parameter",
                    ));
                }
                code = Some(Zeroizing::new(v.into_owned()));
            }
            "state" => {
                if state.is_some() {
                    return Err(SetupAuthCallbackError::new(
                        400,
                        E_CALLBACK_MALFORMED,
                        "authorization callback URL contains duplicate state parameter",
                    ));
                }
                state = Some(v.into_owned());
            }
            _ => {}
        }
    }
    if let Some(expected_state) = expected_verification_url
        .and_then(|u| Url::parse(u).ok())
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "state")
                .map(|(_, v)| v.into_owned())
        })
        .filter(|s| !s.is_empty())
    {
        let matches = state
            .as_deref()
            .is_some_and(|got| bool::from(got.as_bytes().ct_eq(expected_state.as_bytes())));
        if !matches {
            return Err(SetupAuthCallbackError::new(
                400,
                E_CALLBACK_STATE_MISMATCH,
                "authorization callback URL state does not match the active sign-in session",
            ));
        }
    }
    if has_error {
        return Err(SetupAuthCallbackError::new(
            400,
            E_CALLBACK_OAUTH_ERROR,
            "OAuth provider returned an error in the callback URL",
        ));
    }
    let code = code.ok_or_else(|| {
        SetupAuthCallbackError::new(
            400,
            E_CALLBACK_MALFORMED,
            "authorization callback URL is missing a code parameter",
        )
    })?;
    validate_oob_code(code.as_str())?;
    Ok(code)
}

/// Builds a redacted, human-readable failure summary and next-step guidance from the already
/// scrubbed `output_lines` of a CLI auth session that exited non-zero.
fn format_auth_failure_diagnostic(
    action: SetupAuthAction,
    code: i32,
    command: &str,
    output_lines: &[String],
) -> (String, String) {
    const ERROR_MARKERS: &[&str] = &[
        "error",
        "failed",
        "cancelled",
        "canceled",
        "denied",
        "unknown",
        "unrecognized",
        "invalid",
        "not found",
        "interactive terminal",
        "not a tty",
        "raw mode",
        "couldn't",
        "cannot",
        "refused",
        "no such",
        "expired",
        "revoked",
        "no authorization code",
        "no input was entered",
        "flag provided but not defined",
    ];
    let usable: Vec<&str> = output_lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| {
            !l.is_empty()
                && *l != "[oauth consent url]"
                && !l.starts_with("https://")
                && !l.starts_with("http://")
                && !l.contains(REDACTED)
        })
        .collect();
    let detail = usable
        .iter()
        .rev()
        .copied()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            ERROR_MARKERS.iter().any(|m| lower.contains(m))
        })
        .or_else(|| usable.last().copied());
    let message = match detail {
        Some(line) => format!("CLI {} exited with status {code}: {line}", action.as_str()),
        None => format!(
            "CLI {} exited with status {code} (no diagnostic output).",
            action.as_str()
        ),
    };
    let any_has = |needles: &[&str]| {
        usable.iter().any(|line| {
            let lower = line.to_ascii_lowercase();
            needles.iter().any(|n| lower.contains(n))
        })
    };
    let guidance = if any_has(&[
        "interactive terminal",
        "not a tty",
        "raw mode",
        "select a plan",
        "enter plan number",
        "no input was entered",
        "select provider",
    ]) {
        format!(
            "This step needs an interactive terminal. Run `{command}` in your terminal, then click Verify CLI (or save an API key instead)."
        )
    } else if any_has(&[
        "unknown flag",
        "unknown command",
        "unknown subcommand",
        "unrecognized",
        "unexpected argument",
        "no such command",
        "no such option",
        "flag provided but not defined",
    ]) {
        format!(
            "The installed CLI did not recognize `{command}`. Update the CLI to the latest version and retry, or save an API key instead."
        )
    } else if any_has(&["no authorization code", "cancelled", "canceled", "denied"]) {
        format!(
            "Retry sign-in and finish approving in your browser, or run `{command}` directly in a terminal."
        )
    } else if any_has(&["not found", "no such file"]) {
        format!(
            "Verify the CLI is installed on PATH (or set `binary_path`), then retry `{command}`."
        )
    } else {
        format!(
            "Run `{command}` directly in a terminal to complete or inspect sign-in, then click Verify CLI."
        )
    };
    (message, guidance)
}

async fn evaluate_setup_blocking(
    spec: PluginSpec,
    enabled: bool,
    secret_store: SecretStore,
    probe: Arc<dyn SetupProbe>,
) -> Option<PluginSetupReport> {
    tokio::task::spawn_blocking(move || {
        evaluate_plugin_setup(&spec, enabled, &secret_store, probe.as_ref())
    })
    .await
    .ok()
}

/// Shared service handler for `POST /api/plugins/{name}/setup/auth` (`DoorClass::TwoWay`).
pub async fn api_setup_auth_action(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    manager: &SetupAuthManager,
    plugin_id: &str,
    body: HttpSetupAuthBody,
    opts: &SetupAuthExecOptions,
) -> Result<SetupAuthResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "POST /api/plugins/:id/setup/auth")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let res = manager
        .execute_action(
            SetupAuthExecRequest {
                spec,
                enabled: *enabled,
                body: &body,
                secret_store: env.secret_store,
                probe,
            },
            opts,
        )
        .await?;
    if let (Some((st, caller)), Some(ref report)) = (env.store, &res.setup) {
        crate::plugin_setup::sync_plugin_setup_inbox_blocking(st, report, caller);
    }
    Ok(res)
}

/// Shared service handler for `GET /api/plugins/{name}/setup/auth`.
///
/// Re-evaluates `PluginSetupReport` only when no session is currently active (terminal/absent) or
/// when `force_refresh` (`?refresh=1`) is requested, avoiding redundant CLI probes on active polls.
pub fn api_get_setup_auth_status(
    env: &SetupApiEnv<'_>,
    manager: &SetupAuthManager,
    plugin_id: &str,
    force_refresh: bool,
) -> Result<SetupAuthResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "GET /api/plugins/:id/setup/auth")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let session = manager.get_session(&spec.name);
    let session_active = session.as_ref().is_some_and(|s| s.state.is_active());
    let setup = if force_refresh || !session_active {
        Some(evaluate_plugin_setup(
            spec,
            *enabled,
            env.secret_store,
            env.probe,
        ))
    } else {
        None
    };
    let message = session.as_ref().and_then(|s| s.message.clone());
    let guidance = session.as_ref().and_then(|s| s.guidance.clone());
    Ok(SetupAuthResponse {
        ok: true,
        plugin: spec.name.clone(),
        session,
        message,
        guidance,
        setup,
    })
}

/// Shared service handler for `DELETE /api/plugins/{name}/setup/auth` and
/// `POST /api/plugins/{name}/setup/auth/cancel` (`DoorClass::TwoWay`).
pub async fn api_cancel_setup_auth(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    manager: &SetupAuthManager,
    plugin_id: &str,
    session_id: Option<&str>,
) -> Result<SetupAuthResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "DELETE /api/plugins/:id/setup/auth")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let mut res = manager.cancel_session(&spec.name, session_id).await?;
    let rep = evaluate_setup_blocking(spec.clone(), *enabled, env.secret_store.clone(), probe).await;
    if let (Some((st, caller)), Some(ref report)) = (env.store, &rep) {
        crate::plugin_setup::sync_plugin_setup_inbox_blocking(st, report, caller);
    }
    res.setup = rep;
    Ok(res)
}

/// Shared service handler for `POST /api/plugins/{name}/setup/auth/callback` and
/// `setup.auth_callback_sealed`. Runs `setup.verify(target: "auth")` and refreshes the setup
/// report once the CLI exits `0`.
pub async fn api_setup_auth_callback(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    manager: &SetupAuthManager,
    plugin_id: &str,
    body: HttpSetupAuthCallbackBody,
    opts: &SetupAuthCallbackOptions,
) -> Result<SetupAuthCallbackResponse, SetupAuthCallbackError> {
    require_trusted_http(env.is_untrusted, "POST /api/plugins/:id/setup/auth/callback")
        .map_err(|e| SetupAuthCallbackError::new(403, E_CALLBACK_FORBIDDEN, e.message()))?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id).map_err(|e| match e {
        SetupApiError::NotFound(m) => SetupAuthCallbackError::new(404, E_CALLBACK_NOT_FOUND, m),
        other => SetupAuthCallbackError::new(400, E_CALLBACK_MALFORMED, other.message()),
    })?;
    let mut res = manager.submit_callback(&spec.name, body, opts).await?;
    if !res.pending {
        let completed = res
            .session
            .as_ref()
            .is_some_and(|s| s.state == SetupAuthSessionState::Completed);
        if completed {
            let mut verify_opts = SetupVerifyOptions::default();
            verify_opts.target = Some(SetupVerifyTarget::Auth);
            match execute_setup_verify(
                SetupVerifyRequest {
                    spec,
                    enabled: *enabled,
                    secret_key: None,
                    secret_store: env.secret_store,
                    probe: Arc::clone(&probe),
                },
                &verify_opts,
            )
            .await
            {
                Ok(v) => {
                    res.ok = v.ok;
                    res.setup = v.setup.clone();
                    res.verify = Some(v);
                }
                Err(e) => {
                    res.ok = false;
                    res.message = Some(redact_secrets(e.message()));
                }
            }
        }
        if res.setup.is_none() {
            res.setup = evaluate_setup_blocking(
                spec.clone(),
                *enabled,
                env.secret_store.clone(),
                probe,
            )
            .await;
        }
        if let (Some((st, caller)), Some(ref report)) = (env.store, &res.setup) {
            crate::plugin_setup::sync_plugin_setup_inbox_blocking(st, report, caller);
        }
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::plugin::SetupSecretDecl;

    #[test]
    fn sanitize_and_challenge_extraction_reject_unsafe_urls_and_tokens() {
        assert_eq!(
            extract_https_verification_url("Open https://auth.example.com/device?flow=1."),
            Some("https://auth.example.com/device?flow=1".into())
        );
        // Embedded `https://` without a token-start boundary is rejected.
        assert_eq!(
            extract_https_verification_url("prefixhttps://auth.example.com/device"),
            None
        );
        assert_eq!(extract_https_verification_url("Open http://auth.example.com/device"), None);
        assert_eq!(extract_https_verification_url("Open javascript:alert(1)"), None);
        assert_eq!(extract_https_verification_url("Open file:///etc/passwd"), None);
        assert_eq!(
            extract_https_verification_url("Open https://user:pass@auth.example.com/device"),
            None
        );
        assert_eq!(
            extract_https_verification_url(
                "Open https://auth.example.com/device?access_token=secret123"
            ),
            None
        );

        // Long (> 240-char) OAuth verification URL is extracted intact before display capping.
        let long_state = "s".repeat(280);
        let long_url = format!(
            "https://auth.example.com/oauth/authorize?client_id=imp&scope=openid&state={long_state}"
        );
        assert!(long_url.len() > MAX_AUTH_LINE_CHARS);
        let raw_long = format!("Visit {long_url} and enter code: ABCD-1234");
        let uncapped = sanitize_auth_line_uncapped(&raw_long).expect("valid long OAuth line");
        assert_eq!(
            extract_https_verification_url(&uncapped).as_deref(),
            Some(long_url.as_str())
        );
        // Single-line URL + user code extracts the code without misclassifying URL segments.
        assert_eq!(extract_user_code(&uncapped), Some("ABCD-1234".into()));
        assert_eq!(
            extract_user_code("Visit https://auth.example.com/device and enter code: QWER-5678"),
            Some("QWER-5678".into())
        );
        assert_eq!(extract_user_code("Enter one-time code: ABCD-1234"), Some("ABCD-1234".into()));
        assert_eq!(extract_user_code("WXYZ-9876"), Some("WXYZ-9876".into()));
        assert_eq!(extract_user_code("https://auth.example.com/ABCD-1234"), None);

        // OAuth scope strings mentioning `id_token` or `api_key` without assignment/secret values
        // are not falsely dropped, while actual token/secret assignments are scrubbed.
        assert!(sanitize_auth_line("Open https://auth.example.com/device?scope=openid").is_some());
        assert!(sanitize_auth_line("access_token=tok_secret_value_12345").is_none());
        assert!(sanitize_auth_line("api_key=sk-test-123456").is_none());
        assert!(sanitize_auth_line("id_token: eyJsecret").is_none());
        assert!(sanitize_auth_line("Authorization: Bearer supersecret").is_none());
        assert!(sanitize_auth_line(
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        )
        .is_none());
        assert_eq!(
            sanitize_auth_line("\x1b[32mVisit https://auth.example.com/device\x1b[0m"),
            Some("Visit https://auth.example.com/device".into())
        );
    }

    #[test]
    fn build_scrubbed_auth_command_explicitly_removes_ambient_and_declared_api_keys() {
        let mut setup = ManifestSetup::default();
        setup.secrets.push(SetupSecretDecl {
            key: "CUSTOM_PROVIDER_SECRET".into(),
            env_var: Some("CUSTOM_PROVIDER_ENV_KEY".into()),
            ..SetupSecretDecl::default()
        });
        let cmd = build_scrubbed_auth_command(
            Path::new("/usr/bin/env"),
            &["login".into()],
            &setup,
        );
        let removed: BTreeMap<String, Option<String>> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|val| val.to_string_lossy().into_owned()),
                )
            })
            .collect();
        for key in EXPLICIT_SCRUB_API_KEY_ENVS {
            assert_eq!(
                removed.get(*key),
                Some(&None),
                "expected {key} to be explicitly env_remove'd"
            );
        }
        assert_eq!(removed.get("CUSTOM_PROVIDER_SECRET"), Some(&None));
        assert_eq!(removed.get("CUSTOM_PROVIDER_ENV_KEY"), Some(&None));
    }

    #[tokio::test]
    async fn drain_auth_stream_caps_long_newline_less_and_oversized_streams_without_epipe() {
        use tokio::io::AsyncWriteExt;

        let sessions: Arc<Mutex<BTreeMap<String, ManagedAuthSession>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let now = epoch_now_ms();
        let long_state = "x".repeat(290);
        let long_url = format!("https://auth.example.com/device?state={long_state}");
        sessions.lock().unwrap().insert(
            "demo".into(),
            ManagedAuthSession {
                view: SetupAuthSessionView {
                    session_id: "s1".into(),
                    plugin: "demo".into(),
                    action: SetupAuthAction::DeviceLogin,
                    effective_action: SetupAuthAction::DeviceLogin,
                    state: SetupAuthSessionState::Running,
                    command: "demo login --device-auth".into(),
                    started_at_ms: now,
                    updated_at_ms: now,
                    finished_at_ms: None,
                    expires_at_ms: now + 60_000,
                    exit_code: None,
                    challenge: None,
                    output_lines: Vec::new(),
                    message: None,
                    guidance: None,
                },
                cancel: CancellationToken::new(),
                progress: Arc::new(Notify::new()),
                reaped: CancellationToken::new(),
                done: CancellationToken::new(),
                bridge: SessionBridgeState::default(),
            },
        );

        let (mut writer, reader) = tokio::io::duplex(4096);
        let s_clone = Arc::clone(&sessions);
        let drain = tokio::spawn(async move {
            drain_auth_stream(reader, s_clone, "demo".into(), "s1".into()).await;
        });

        // 1. Single line with > 240-char URL + user code.
        let line1 = format!("Visit {long_url} and enter code: KLMN-2468\n");
        writer.write_all(line1.as_bytes()).await.unwrap();
        // 2. Oversized newline-less blob (> MAX_AUTH_STREAM_BYTES + 32 KiB) must not EPIPE.
        let blob = vec![b'A'; MAX_AUTH_STREAM_BYTES + 32 * 1024];
        writer.write_all(&blob).await.expect("writer must not hit BrokenPipe");
        writer.shutdown().await.unwrap();
        drain.await.unwrap();

        let g = sessions.lock().unwrap();
        let view = &g["demo"].view;
        assert_eq!(view.state, SetupAuthSessionState::AwaitingUser);
        let ch = view.challenge.as_ref().expect("challenge");
        assert_eq!(ch.verification_url.as_deref(), Some(long_url.as_str()));
        assert_eq!(ch.user_code.as_deref(), Some("KLMN-2468"));
        assert!(view.output_lines.iter().all(|l| l.chars().count() <= MAX_AUTH_LINE_CHARS));
    }

    #[test]
    fn logout_output_with_url_never_transitions_to_awaiting_user() {
        let sessions: Arc<Mutex<BTreeMap<String, ManagedAuthSession>>> =
            Arc::new(Mutex::new(BTreeMap::new()));
        let now = epoch_now_ms();
        sessions.lock().unwrap().insert(
            "demo".into(),
            ManagedAuthSession {
                view: SetupAuthSessionView {
                    session_id: "s-logout".into(),
                    plugin: "demo".into(),
                    action: SetupAuthAction::Logout,
                    effective_action: SetupAuthAction::Logout,
                    state: SetupAuthSessionState::Running,
                    command: "demo logout".into(),
                    started_at_ms: now,
                    updated_at_ms: now,
                    finished_at_ms: None,
                    expires_at_ms: now + 60_000,
                    exit_code: None,
                    challenge: None,
                    output_lines: Vec::new(),
                    message: None,
                    guidance: None,
                },
                cancel: CancellationToken::new(),
                progress: Arc::new(Notify::new()),
                reaped: CancellationToken::new(),
                done: CancellationToken::new(),
                bridge: SessionBridgeState::default(),
            },
        );
        record_auth_output_line(
            &sessions,
            "demo",
            "s-logout",
            "Signed out. Manage sessions at https://auth.example.com/sessions",
        );
        let g = sessions.lock().unwrap();
        assert_eq!(g["demo"].view.state, SetupAuthSessionState::Running);
        assert!(g["demo"].view.challenge.is_none());
    }

    fn insert_test_session(
        action: SetupAuthAction,
        command: &str,
        bridge: SessionBridgeState,
    ) -> (Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>, CancellationToken) {
        let sessions = Arc::new(Mutex::new(BTreeMap::new()));
        let cancel = CancellationToken::new();
        let now = epoch_now_ms();
        sessions.lock().unwrap().insert(
            "demo".into(),
            ManagedAuthSession {
                view: SetupAuthSessionView {
                    session_id: "s1".into(),
                    plugin: "demo".into(),
                    action,
                    effective_action: action,
                    state: SetupAuthSessionState::Running,
                    command: command.into(),
                    started_at_ms: now,
                    updated_at_ms: now,
                    finished_at_ms: None,
                    expires_at_ms: now + 60_000,
                    exit_code: None,
                    challenge: None,
                    output_lines: Vec::new(),
                    message: None,
                    guidance: None,
                },
                cancel: cancel.clone(),
                progress: Arc::new(Notify::new()),
                reaped: CancellationToken::new(),
                done: CancellationToken::new(),
                bridge,
            },
        );
        (sessions, cancel)
    }

    #[test]
    fn non_linux_local_loopback_stays_awaiting_user_without_killing_cli() {
        let (sessions, cancel) = insert_test_session(
            SetupAuthAction::Login,
            "agy login",
            SessionBridgeState {
                child_pgid: Some(4242),
                loopback_enabled: true,
                loopback_bridge_supported: false,
                headless: false,
                oob_code_stdin: true,
                ..SessionBridgeState::default()
            },
        );
        let url = "https://auth.example.com/o/oauth2/v2/auth?client_id=c&response_type=code&redirect_uri=http%3A%2F%2F127.0.0.1%3A45678%2Foauth2callback&code_challenge=PKCE_TEST_12345&code_challenge_method=S256&state=STATE_LOCAL_0123456789";
        let pending = record_auth_output_line(&sessions, "demo", "s1", &format!("Open: {url}"));
        assert!(pending.is_none(), "must not spawn /proc loopback bind on non-Linux");
        assert!(!cancel.is_cancelled(), "must not kill local desktop CLI on non-Linux");
        let g = sessions.lock().unwrap();
        let sess = &g["demo"];
        assert_eq!(sess.view.state, SetupAuthSessionState::AwaitingUser);
        assert!(sess.bridge.terminal_override.is_none());
        let ch = sess.view.challenge.as_ref().expect("challenge");
        assert_eq!(ch.verification_url.as_deref(), Some(url));
        assert_eq!(ch.callback_mode, None, "must not offer unverified callback replay");
        assert!(sess.view.output_lines.iter().all(|l| !l.contains("STATE_LOCAL_0123456789")));
    }

    #[test]
    fn non_linux_headless_loopback_fails_closed_with_actionable_guidance() {
        let (sessions, cancel) = insert_test_session(
            SetupAuthAction::Login,
            "claude auth login",
            SessionBridgeState {
                child_pgid: Some(4242),
                loopback_enabled: true,
                loopback_bridge_supported: false,
                headless: true,
                ..SessionBridgeState::default()
            },
        );
        let url = "https://auth.example.com/oauth/authorize?client_id=c&response_type=code&redirect_uri=http%3A%2F%2Flocalhost%3A54545%2Fcallback&code_challenge=PKCE_TEST_12345&code_challenge_method=S256&state=STATE_REMOTE_0123456789";
        let pending = record_auth_output_line(&sessions, "demo", "s1", url);
        assert!(pending.is_none());
        assert!(cancel.is_cancelled(), "headless non-Linux loopback must fail closed");
        let g = sessions.lock().unwrap();
        let sess = &g["demo"];
        assert!(sess.view.challenge.is_none());
        let (st, msg) = sess.bridge.terminal_override.as_ref().expect("override");
        assert_eq!(*st, SetupAuthSessionState::Failed);
        assert!(msg.contains("not supported on this OS"), "{msg}");
        assert!(
            sess.bridge
                .terminal_guidance
                .as_deref()
                .is_some_and(|t| t.contains("claude auth login"))
        );
    }

    #[test]
    fn multiline_all_letter_user_code_captured_only_after_label() {
        let (sessions, _) = insert_test_session(
            SetupAuthAction::DeviceLogin,
            "codex login --device-auth",
            SessionBridgeState::default(),
        );
        record_auth_output_line(&sessions, "demo", "s1", "   ABCD-EFGHJ   ");
        assert!(sessions.lock().unwrap()["demo"].view.challenge.is_none());

        record_auth_output_line(&sessions, "demo", "s1", "1. Open https://auth.openai.com/codex/device");
        record_auth_output_line(
            &sessions,
            "demo",
            "s1",
            "2. Enter this one-time code (expires in 15 minutes)",
        );
        record_auth_output_line(&sessions, "demo", "s1", "   ABCD-EFGHJ");
        let g = sessions.lock().unwrap();
        let ch = g["demo"].view.challenge.as_ref().expect("challenge");
        assert_eq!(ch.user_code.as_deref(), Some("ABCD-EFGHJ"));
        assert_eq!(ch.callback_mode, Some(SetupAuthCallbackMode::DeviceCode));
    }

    #[test]
    fn resolve_oob_authorization_code_extracts_hosted_https_url_and_checks_state() {
        let auth_url = "https://auth.example.com/o/oauth2/v2/auth?state=EXPECTED_STATE_123";
        assert_eq!(
            resolve_oob_authorization_code("4/0AbCdEfGhIjKlMnOp", Some(auth_url))
                .unwrap()
                .as_str(),
            "4/0AbCdEfGhIjKlMnOp"
        );
        assert_eq!(
            resolve_oob_authorization_code(
                "https://auth.example.com/callback?code=4%2F0AbCdEfGhIjKlMnOp&state=EXPECTED_STATE_123",
                Some(auth_url),
            )
            .unwrap()
            .as_str(),
            "4/0AbCdEfGhIjKlMnOp"
        );
        assert_eq!(
            resolve_oob_authorization_code(
                "https://auth.example.com/callback?code=4%2F0AbCdEfGhIjKlMnOp&state=WRONG_STATE",
                Some(auth_url),
            )
            .unwrap_err()
            .code,
            E_CALLBACK_STATE_MISMATCH
        );
        assert_eq!(
            resolve_oob_authorization_code(
                "https://auth.example.com/callback?code=4%2F0AbCdEfGhIjKlMnOp",
                Some(auth_url),
            )
            .unwrap_err()
            .code,
            E_CALLBACK_STATE_MISMATCH
        );
        assert_eq!(
            resolve_oob_authorization_code(
                "https://auth.example.com/callback?error=access_denied&state=EXPECTED_STATE_123",
                Some(auth_url),
            )
            .unwrap_err()
            .code,
            E_CALLBACK_OAUTH_ERROR
        );
        for bad in [
            "http://auth.example.com/callback?code=ABCDEFGH1234&state=EXPECTED_STATE_123",
            "https://user:pass@auth.example.com/callback?code=ABCDEFGH1234&state=EXPECTED_STATE_123",
            "https://auth.example.com/callback?code=ABCDEFGH1234&state=EXPECTED_STATE_123#frag",
            "https://auth.example.com/callback?code=ABCDEFGH1234&code=ZZZZZZZZ9999&state=EXPECTED_STATE_123",
            "https://auth.example.com/callback?state=EXPECTED_STATE_123",
            "https://auth.example.com/callback?code=short&state=EXPECTED_STATE_123",
        ] {
            assert_eq!(
                resolve_oob_authorization_code(bad, Some(auth_url))
                    .unwrap_err()
                    .code,
                E_CALLBACK_MALFORMED,
                "expected malformed for {bad}"
            );
        }
    }

    #[tokio::test]
    async fn drain_auth_stream_flushes_partial_prompt_without_newline() {
        use tokio::io::AsyncWriteExt;
        let (sessions, _) = insert_test_session(
            SetupAuthAction::DeviceLogin,
            "agy login --no-browser",
            SessionBridgeState::default(),
        );
        let (mut writer, reader) = tokio::io::duplex(1024);
        let s_clone = Arc::clone(&sessions);
        let drain = tokio::spawn(async move {
            drain_auth_stream(reader, s_clone, "demo".into(), "s1".into()).await;
        });
        writer.write_all(b"Paste authorization code: ").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if sessions.lock().unwrap()["demo"]
                .view
                .output_lines
                .iter()
                .any(|l| l.contains("Paste authorization code:"))
            {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "partial prompt was not flushed before EOF");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        writer.shutdown().await.unwrap();
        drain.await.unwrap();
    }

    #[test]
    fn format_auth_failure_diagnostic_surfaces_error_and_actionable_guidance() {
        let (msg, g) = format_auth_failure_diagnostic(
            SetupAuthAction::Login,
            1,
            "opencode auth login",
            &[
                "Starting login".into(),
                "Error: requires an interactive terminal (not a TTY)".into(),
                format!("api_key={REDACTED}"),
            ],
        );
        assert_eq!(
            msg,
            "CLI login exited with status 1: Error: requires an interactive terminal (not a TTY)"
        );
        assert!(g.contains("interactive terminal") && g.contains("opencode auth login"), "{g}");

        let (msg, g) = format_auth_failure_diagnostic(
            SetupAuthAction::DeviceLogin,
            2,
            "codex login --device-auth",
            &["error: unexpected argument '--device-auth' found".into()],
        );
        assert!(msg.contains("unexpected argument '--device-auth' found"), "{msg}");
        assert!(g.contains("Update the CLI"), "{g}");

        let (msg, g) = format_auth_failure_diagnostic(
            SetupAuthAction::Login,
            1,
            "agy login",
            &["[oauth consent url]".into(), format!("token={REDACTED}")],
        );
        assert_eq!(msg, "CLI login exited with status 1 (no diagnostic output).");
        assert!(g.contains("agy login"), "{g}");
    }
}


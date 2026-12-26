//! Safe, manifest-declared CLI authentication session executor (`login_cmd`, `device_login_cmd`,
//! `logout_cmd`) running in a scrubbed `ChildProcessGroup` PGID with zero API-key leakage,
//! sanitized `https://` challenge URL + one-time user-code extraction, per-plugin concurrency
//! fencing, bounded session TTL, and clean cancel/shutdown PGID reaping.

use super::onboarding::{is_headless_host_env, verify_auth_binary_identity};
use super::{
    evaluate_plugin_setup, find_plugin_entry, require_trusted_http, resolve_auth_decl,
    sync_plugin_setup_inbox, validate_setup_onboarding, PluginSetupReport, SetupApiEnv,
    SetupApiError, SetupProbe,
};
use crate::secrets::{find_on_path, is_executable_file, OneWayGate, SecretStore};
use impromptu_core::child::{scrub_std_child_env, ChildProcessGroup, ChildStdio};
use impromptu_core::plugin::validate::is_shell_wrapper_cmd;
use impromptu_core::plugin::{
    is_strict_https_url, validate_manifest_setup, validate_plugin_name, ManifestSetup, PluginSpec,
    SetupAuthDecl,
};
use impromptu_core::redact::{redact_secrets, REDACTED};
use impromptu_core::BoxFut;
use impromptu_store::epoch_now_ms;
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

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
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl SetupAuthSessionState {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::AwaitingUser)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::AwaitingUser => "awaiting_user",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
        }
    }
}

/// Sanitized device-code / OAuth browser challenge surfaced from CLI login output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SetupAuthChallenge {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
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

/// Bundled inputs for [`SetupAuthManager::execute_action`].
pub struct SetupAuthExecRequest<'a> {
    pub spec: &'a PluginSpec,
    pub enabled: bool,
    pub body: &'a HttpSetupAuthBody,
    pub gate: &'a OneWayGate,
    pub secret_store: &'a SecretStore,
    pub probe: Arc<dyn SetupProbe>,
}

/// Execution options for [`SetupAuthManager::execute_action`].
#[derive(Clone, Default)]
pub struct SetupAuthExecOptions {
    pub headless_or_remote: bool,
    pub on_complete: Option<AuthCompleteHook>,
}

struct ManagedAuthSession {
    view: SetupAuthSessionView,
    cancel: CancellationToken,
    progress: Arc<Notify>,
    reaped: CancellationToken,
    done: CancellationToken,
}

/// Process-group-supervised manager for manifest-declared CLI login/device-login/logout sessions.
pub struct SetupAuthManager {
    shutdown: CancellationToken,
    session_ttl: Duration,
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
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            next_seq: AtomicU64::new(1),
        }
    }

    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.session_ttl = ttl.clamp(MIN_AUTH_SESSION_TTL, MAX_AUTH_SESSION_TTL);
        self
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

    /// Cancels an active auth session for `plugin` (requires `DoorClass::OneWay` confirmation) and
    /// waits until its PGID is terminated and reaped.
    pub async fn cancel_session(
        &self,
        plugin_id: &str,
        session_id: Option<&str>,
        gate: &OneWayGate,
    ) -> Result<SetupAuthResponse, SetupApiError> {
        let plugin = validate_plugin_name(plugin_id).map_err(SetupApiError::BadRequest)?;
        gate.require(&format!("cancel CLI auth session for plugin '{plugin}'"))
            .map_err(SetupApiError::classify)?;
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

    /// Executes a manifest-declared `login`, `device_login`, `logout`, or `cancel` action under
    /// `DoorClass::OneWay` confirmation.
    pub async fn execute_action(
        &self,
        req: SetupAuthExecRequest<'_>,
        opts: &SetupAuthExecOptions,
    ) -> Result<SetupAuthResponse, SetupApiError> {
        let SetupAuthExecRequest {
            spec,
            enabled,
            body,
            gate,
            secret_store,
            probe,
        } = req;
        let plugin = validate_plugin_name(&spec.name).map_err(SetupApiError::BadRequest)?;
        if body.action == SetupAuthAction::Cancel {
            let mut res = self
                .cancel_session(&plugin, body.session_id.as_deref(), gate)
                .await?;
            res.setup =
                evaluate_setup_blocking(spec.clone(), enabled, secret_store.clone(), probe).await;
            return Ok(res);
        }

        gate.require(&format!(
            "run CLI {} for plugin '{plugin}'",
            body.action.as_str()
        ))
        .map_err(SetupApiError::classify)?;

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

        let (effective_action, argv) =
            select_manifest_auth_command(&plugin, setup, &resolved_auth, body.action, headless)?;
        let (exe, args) = resolve_executable_argv(&plugin, &argv)?;
        let raw_prog = match effective_action {
            SetupAuthAction::Login => auth_decl.login_cmd.first(),
            SetupAuthAction::DeviceLogin => auth_decl.device_login_cmd.first(),
            SetupAuthAction::Logout => auth_decl.logout_cmd.first(),
            SetupAuthAction::Cancel => None,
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
                "Open the https:// verification URL and enter the one-time code to finish sign-in."
                    .to_string()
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
                },
            );
        }

        // Build scrubbed child command (zero ambient or stored API-key env leakage).
        let cmd = build_scrubbed_auth_command(&exe, &args, setup);
        let mut group = match ChildProcessGroup::spawn_with_stdio(
            cmd,
            true,
            Some(ChildStdio::Null),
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
        let (_, stdout, stderr) = match group.take_tokio_pipes() {
            Ok(pipes) => pipes,
            Err(e) => {
                group.kill_group();
                let _ = group.wait();
                let err_msg = redact_secrets(&format!("failed to attach stdio pipes: {e}"));
                self.mark_spawn_failed(&plugin, &session_id, &err_msg);
                return Err(SetupApiError::Internal(err_msg));
            }
        };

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
        };
        tokio::spawn(async move {
            supervise_auth_session(sup).await;
        });

        // Wait briefly so fast commands (`logout`, quick fake-CLI `login`) settle synchronously and
        // device-code flows capture their initial `https://` URL + one-time code before returning.
        let settle_deadline = tokio::time::Instant::now() + INITIAL_SETTLE_WAIT;
        loop {
            let notified = progress.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let cur = self.get_session(&plugin);
            let is_done = done.is_cancelled() || cur.as_ref().is_some_and(|v| !v.state.is_active());
            let has_full_challenge = cur.as_ref().and_then(|v| v.challenge.as_ref()).is_some_and(
                |c| c.verification_url.is_some() && c.user_code.is_some(),
            );
            let has_partial_challenge = cur.as_ref().and_then(|v| v.challenge.as_ref()).is_some();
            if is_done || has_full_challenge {
                break;
            }
            let rem = settle_deadline.saturating_duration_since(tokio::time::Instant::now());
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
            "Configure {} via PUT /api/plugins/{plugin}/secrets or `imp secret set {} --plugin {plugin}`.",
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

fn select_manifest_auth_command(
    plugin: &str,
    setup: &ManifestSetup,
    auth: &SetupAuthDecl,
    action: SetupAuthAction,
    headless: bool,
) -> Result<(SetupAuthAction, Vec<String>), SetupApiError> {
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
                if !auth.device_login_cmd.is_empty() {
                    return Ok((SetupAuthAction::DeviceLogin, auth.device_login_cmd.clone()));
                }
                if !auth.login_cmd.is_empty() {
                    return Err(SetupApiError::Unsupported {
                        message: format!(
                            "plugin '{plugin}' only declares an interactive local-browser login_cmd and cannot complete browser OAuth on a headless/remote session"
                        ),
                        guidance: format!(
                            "Run `{}` directly in a local terminal with browser access.{}",
                            auth.login_cmd.join(" "),
                            api_fallback_hint()
                        ),
                    });
                }
            }
            if !auth.login_cmd.is_empty() {
                return Ok((SetupAuthAction::Login, auth.login_cmd.clone()));
            }
            if !auth.device_login_cmd.is_empty() {
                return Ok((SetupAuthAction::DeviceLogin, auth.device_login_cmd.clone()));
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
            if !auth.device_login_cmd.is_empty() {
                return Ok((SetupAuthAction::DeviceLogin, auth.device_login_cmd.clone()));
            }
            let guidance = if !auth.login_cmd.is_empty() {
                format!(
                    "Run `{}` in a local terminal with browser access.{}",
                    auth.login_cmd.join(" "),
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
                return Ok((SetupAuthAction::Logout, auth.logout_cmd.clone()));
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

    let (final_state, exit_code, msg) = match outcome {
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
                sess.view.state = final_state;
                sess.view.updated_at_ms = now;
                sess.view.finished_at_ms = Some(now);
                sess.view.exit_code = exit_code;
                sess.view.challenge = None;
                sess.view.message = Some(redact_secrets(&msg));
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
        let n = match limited.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        for &b in &chunk[..n] {
            if b == b'\n' || b == b'\r' {
                if !line_buf.is_empty() {
                    let raw = String::from_utf8_lossy(&line_buf);
                    record_auth_output_line(&sessions, &plugin, &session_id, &raw);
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
        record_auth_output_line(&sessions, &plugin, &session_id, &raw);
    }

    // Drain any remaining bytes past `MAX_AUTH_STREAM_BYTES` to sink so chatty CLIs never hit
    // `SIGPIPE`/`EPIPE` on a closed pipe.
    let mut rest = limited.into_inner();
    let _ = tokio::io::copy(&mut rest, &mut tokio::io::sink()).await;
}

fn record_auth_output_line(
    sessions: &Arc<Mutex<BTreeMap<String, ManagedAuthSession>>>,
    plugin: &str,
    session_id: &str,
    raw_line: &str,
) {
    let Some(full_clean) = sanitize_auth_line_uncapped(raw_line) else {
        return;
    };
    let url = extract_https_verification_url(&full_clean);
    let code = extract_user_code(&full_clean);
    let display: String = full_clean.chars().take(MAX_AUTH_LINE_CHARS).collect();
    let mut notify: Option<Arc<Notify>> = None;
    {
        let mut g = sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sess) = g.get_mut(plugin) {
            if sess.view.session_id == session_id && sess.view.state.is_active() {
                if sess.view.output_lines.len() >= MAX_AUTH_OUTPUT_LINES {
                    sess.view.output_lines.remove(0);
                }
                sess.view.output_lines.push(display);
                let mut challenge_changed = false;
                if sess.view.effective_action != SetupAuthAction::Logout
                    && (url.is_some() || code.is_some())
                {
                    let ch = sess.view.challenge.get_or_insert_with(SetupAuthChallenge::default);
                    if ch.verification_url.is_none() {
                        if let Some(u) = url {
                            ch.verification_url = Some(u);
                            challenge_changed = true;
                        }
                    }
                    if ch.user_code.is_none() {
                        if let Some(c) = code {
                            ch.user_code = Some(c);
                            challenge_changed = true;
                        }
                    }
                    sess.view.state = SetupAuthSessionState::AwaitingUser;
                    sess.view.message =
                        Some("Complete sign-in using the verification link/code.".into());
                }
                sess.view.updated_at_ms = epoch_now_ms();
                if challenge_changed {
                    notify = Some(Arc::clone(&sess.progress));
                }
            }
        }
    }
    if let Some(n) = notify {
        n.notify_waiters();
    }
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

/// Extracts a short one-time device-auth user code (e.g. `ABCD-1234`) from a sanitized output line,
/// skipping URL tokens so same-line `Visit https://... and enter code: ABCD-1234` works while
/// URL path/query segments are never misclassified as user codes.
pub(crate) fn extract_user_code(line: &str) -> Option<String> {
    let stripped: String = line
        .split_whitespace()
        .filter(|tok| !is_url_like_token(tok))
        .collect::<Vec<_>>()
        .join(" ");
    if stripped.is_empty() {
        return None;
    }
    let low = stripped.to_ascii_lowercase();
    for label in [
        "one-time code",
        "verification code",
        "device code",
        "user code",
        "enter code",
        "code:",
        "code is",
    ] {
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
    // Fallback: standalone hyphenated RFC 8628 style code token (e.g. `ABCD-1234`, `WXYZ-9876`).
    for raw_tok in stripped.split_whitespace() {
        let tok = raw_tok.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        if tok.contains('-') && (7..=19).contains(&tok.len()) && is_valid_user_code_token(tok) {
            let segs: Vec<&str> = tok.split('-').collect();
            if (2..=3).contains(&segs.len())
                && segs.iter().all(|s| (3..=6).contains(&s.len()))
                && tok.bytes().any(|b| b.is_ascii_digit())
            {
                return Some(tok.to_string());
            }
        }
    }
    None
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

/// Shared service handler for `POST /api/plugins/{name}/setup/auth`.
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
    let actor = env.store.map(|(_, c)| c.principal.clone());
    let gate = if body.confirmed {
        OneWayGate::confirmed(actor)
    } else {
        OneWayGate::unconfirmed()
    };
    let res = manager
        .execute_action(
            SetupAuthExecRequest {
                spec,
                enabled: *enabled,
                body: &body,
                gate: &gate,
                secret_store: env.secret_store,
                probe,
            },
            opts,
        )
        .await?;
    if let (Some((st, caller)), Some(ref report)) = (env.store, &res.setup) {
        let st = st.clone();
        let caller = caller.clone();
        let report = report.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = sync_plugin_setup_inbox(&st, &report, &caller);
        })
        .await;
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
/// `POST /api/plugins/{name}/setup/auth/cancel`.
pub async fn api_cancel_setup_auth(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    manager: &SetupAuthManager,
    plugin_id: &str,
    session_id: Option<&str>,
    confirmed: bool,
) -> Result<SetupAuthResponse, SetupApiError> {
    require_trusted_http(env.is_untrusted, "DELETE /api/plugins/:id/setup/auth")?;
    let (spec, enabled) = find_plugin_entry(env.plugins, plugin_id)?;
    let actor = env.store.map(|(_, c)| c.principal.clone());
    let gate = if confirmed {
        OneWayGate::confirmed(actor)
    } else {
        OneWayGate::unconfirmed()
    };
    let mut res = manager.cancel_session(&spec.name, session_id, &gate).await?;
    let rep = evaluate_setup_blocking(spec.clone(), *enabled, env.secret_store.clone(), probe).await;
    if let (Some((st, caller)), Some(ref report)) = (env.store, &rep) {
        let st = st.clone();
        let caller = caller.clone();
        let report = report.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = sync_plugin_setup_inbox(&st, &report, &caller);
        })
        .await;
    }
    res.setup = rep;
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
}


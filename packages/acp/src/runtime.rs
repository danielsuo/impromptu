//! [`AcpRuntime`]: `[contracts] agent_runtime = 1` implementation driving any Agent Client Protocol
//! (ACP v1, JSON-RPC 2.0 over stdio) server (`agy`, `gemini`, `opencode`, `muse`, and custom
//! `[plugins.acp.profiles.<name>]` entries).

use crate::auth::{
    best_api_key_source, default_auth_mode_none, probe_all_builtin_cli_auth, probe_preset_cli_auth,
    resolve_active_mode, AcpPresetAuthStatus,
};
use crate::bridge::{
    default_key_fp8_host_salt, resolve_loopback_mcp_bearer_mount, usage_event_from_report,
    AgentEventSink, ApiKeySource, ReportContext, SecretSlotGuard,
};
use crate::config::{
    default_runtime_config_value, runtime_config_schema_from_manifest, AcpCredentialMode,
    AcpRuntimeConfig, ResolvedAcpLaunch, DEFAULT_PRESET,
};
use crate::presets::BuiltinPreset;
use crate::protocol::{
    classify_acp_error, elicitation_decision_to_response, elicitation_request_to_interaction,
    mcp_mounts_to_acp_with_bearer, permission_decision_to_response,
    permission_request_to_interaction,
    turn_input_to_acp_prompt, validate_negotiated_version, AcpAgentCapabilities,
    AcpClientCapabilities, AcpContentBlock, AcpImplementation, AcpRpcError, AcpStopReason,
    AcpSystemPrompt, CloseSessionRequest, ForkSessionRequest, InitializeRequest,
    InitializeResponse, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
    NewSessionResponse, PromptRequest, PromptResponse, RequestPermissionOutcome,
    RequestPermissionRequest, RequestPermissionResponse, SessionNotification, SessionUsageCursor,
    SetSessionConfigOptionRequest, SetSessionModeRequest, SingleGateMcpDecision,
    SingleGateMcpPolicy, TurnAccumulator, UsageReportInput,
    ACP_ERR_AUTH_REQUIRED, ACP_ERR_INVALID_PARAMS, ACP_ERR_METHOD_NOT_FOUND,
    ACP_METHOD_AUTHENTICATE, ACP_METHOD_CANCEL_REQUEST, ACP_METHOD_ELICITATION_CREATE,
    ACP_METHOD_INITIALIZE, ACP_METHOD_QUOTA_STATUS, ACP_METHOD_QUOTA_STATUS_UPDATE,
    ACP_METHOD_REQUEST_PERMISSION, ACP_METHOD_SESSION_CLOSE, ACP_METHOD_SESSION_FORK,
    ACP_METHOD_SESSION_LOAD, ACP_METHOD_SESSION_NEW, ACP_METHOD_SESSION_PROMPT,
    ACP_METHOD_SESSION_RESUME, ACP_METHOD_SESSION_SET_CONFIG_OPTION, ACP_METHOD_SESSION_SET_MODE,
    ACP_METHOD_SESSION_UPDATE, ACP_PROTOCOL_VERSION,
};
use crate::transport::{AcpChildSecretPolicy, AcpChildTransport, AcpControlHandle, CallFailure};
use crate::{ACP_PLUGIN_TOML, PLUGIN_NAME, PLUGIN_VERSION};
use impromptu_core::agent::wire::{
    AgentCapabilities, AgentEvent, AgentRuntimeDescriptor, AgentSessionSpec, AgentUsageReport,
    CancelReason, CredentialBinding, DefaultAgentPreset, InteractionDecision, InteractionRequest,
    RuntimeSessionHandle, RuntimeUsageSnapshot, SessionCheckpoint, SessionOpenMode, SteerInput,
    TurnCompletionStatus, TurnFailure, TurnFailureCode, TurnInput,
};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::{is_sensitive_env_var, redact_secrets, ScopedSecretEnv};
use impromptu_core::rpc::RpcId;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_PROVIDER_FAMILY: &str = "google";
const DEFAULT_HOST_LABEL: &str = "local";
const CLOSE_RPC_MAX_TIMEOUT: Duration = Duration::from_millis(750);
const INTERACTION_WAIT_QUANTUM: Duration = Duration::from_millis(20);

type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type PendingInteractionMap = BTreeMap<String, mpsc::SyncSender<InteractionDecision>>;

/// Builds the canonical [`AgentRuntimeDescriptor`] for `packages/acp` using `plugin.toml`
/// `[groups.config_schema]` as the single source of truth.
pub fn acp_runtime_descriptor() -> Result<AgentRuntimeDescriptor, String> {
    let config_schema = runtime_config_schema_from_manifest(ACP_PLUGIN_TOML)?;
    let default_config = default_runtime_config_value();
    let mut preset = DefaultAgentPreset::new(PLUGIN_NAME);
    preset.display_name = Some(format!("ACP ({DEFAULT_PRESET})"));
    Ok(AgentRuntimeDescriptor {
        runtime_id: PLUGIN_NAME.into(),
        display_name: "Agent Client Protocol (ACP v1)".into(),
        provider_family: DEFAULT_PROVIDER_FAMILY.into(),
        runtime_version: Some(PLUGIN_VERSION.into()),
        capabilities: AgentCapabilities {
            resume: true,
            fork: true,
            revert: false,
            steer: false,
            cancel: true,
            mcp_attach: true,
            hooks: false,
            interactive_permissions: true,
            interactive_questions: false,
            interactive_elicitation: true,
            subagents: true,
            live_usage: true,
            live_quota: true,
        },
        config_schema,
        default_config,
        default_preset: preset,
    })
}

fn epoch_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn default_env_lookup() -> EnvLookup {
    Arc::new(|key: &str| std::env::var(key).ok())
}

/// Strips an internal `#<seq>` handle collision suffix (added only when two concurrent ACP server
/// subprocesses return the same native `sessionId`) to recover the exact wire `sessionId`.
fn strip_handle_suffix(handle: &str) -> &str {
    match handle.rsplit_once('#') {
        Some((base, suffix))
            if !base.is_empty()
                && !suffix.is_empty()
                && suffix.bytes().all(|b| b.is_ascii_digit()) =>
        {
            base
        }
        _ => handle,
    }
}

struct SessionEntry {
    impromptu_session_id: String,
    agent_id: String,
    task_id: Option<String>,
    acp_session_id: String,
    launch: ResolvedAcpLaunch,
    agent_capabilities: AcpAgentCapabilities,
    /// Present when idle; temporarily moved into the turn worker while a turn is active.
    transport: Option<AcpChildTransport>,
    control: AcpControlHandle,
    events: AgentEventSink,
    active_turn_id: Option<String>,
    turn_idle: Arc<tokio::sync::Notify>,
    turn_seq: u64,
    pending_system_prompt: Option<String>,
    pending_interactions: Arc<Mutex<PendingInteractionMap>>,
    interaction_seq: Arc<AtomicU64>,
    usage_cursor: SessionUsageCursor,
    usage_snapshot: RuntimeUsageSnapshot,
    mcp_bearer: Option<Arc<SecretSlotGuard>>,
    single_gate_mcp: Arc<SingleGateMcpPolicy>,
    closed: bool,
}

/// Universal ACP v1 runtime driver implementing `[contracts] agent_runtime = 1`.
pub struct AcpRuntime {
    descriptor: AgentRuntimeDescriptor,
    config: Mutex<AcpRuntimeConfig>,
    host_salt: Vec<u8>,
    host_label: String,
    env_lookup: EnvLookup,
    secret_policy: AcpChildSecretPolicy,
    next_seq: AtomicU64,
    sessions: Arc<Mutex<BTreeMap<String, SessionEntry>>>,
    shutdown_gate: Mutex<()>,
}

impl AcpRuntime {
    pub fn new() -> Result<Self, String> {
        Self::with_options(default_key_fp8_host_salt(), default_env_lookup())
    }

    pub fn with_host_salt(host_salt: Vec<u8>) -> Result<Self, String> {
        Self::with_options(host_salt, default_env_lookup())
    }

    pub fn with_options(host_salt: Vec<u8>, env_lookup: EnvLookup) -> Result<Self, String> {
        if host_salt.is_empty() {
            return Err("host_salt must not be empty".into());
        }
        let descriptor = acp_runtime_descriptor()?;
        let host_label = std::env::var("HOSTNAME")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| DEFAULT_HOST_LABEL.into());
        Ok(Self {
            descriptor,
            config: Mutex::new(AcpRuntimeConfig::default()),
            host_salt,
            host_label,
            env_lookup,
            secret_policy: AcpChildSecretPolicy::AmbientPassthrough,
            next_seq: AtomicU64::new(1),
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            shutdown_gate: Mutex::new(()),
        })
    }

    /// Attaches authoritative `SecretStore` [`ScopedSecretEnv`] bindings (filtered to `acp`'s
    /// `plugin.toml` `[setup.secrets]`), matching post-scrub OOP behavior: declared secrets come
    /// exclusively from `scoped_secrets` (never unscrubbed host `std::env`), non-secret keys like
    /// `PATH` continue using `env_lookup`, and each child receives only keys in its preset's
    /// `env_passthrough`.
    pub fn with_scoped_secrets(
        mut self,
        scoped_secrets: Vec<ScopedSecretEnv>,
    ) -> Result<Self, String> {
        let setup = crate::config::manifest_setup_from_toml(ACP_PLUGIN_TOML)?;
        let declared: Vec<String> = setup
            .declared_env_vars()
            .into_iter()
            .map(str::to_string)
            .collect();
        let filtered: Vec<ScopedSecretEnv> = scoped_secrets
            .into_iter()
            .filter(|s| declared.iter().any(|d| d == s.env_var()))
            .collect();
        let scoped: Arc<[ScopedSecretEnv]> = Arc::from(filtered);
        let fallback = Arc::clone(&self.env_lookup);
        let overlay = Arc::clone(&scoped);
        self.env_lookup = Arc::new(move |key: &str| {
            if let Some(entry) = overlay.iter().rev().find(|s| s.env_var() == key) {
                let trimmed = entry.expose_secret().trim();
                return (!trimmed.is_empty()).then(|| trimmed.to_string());
            }
            if declared.iter().any(|d| d == key) || is_sensitive_env_var(key) {
                return None;
            }
            fallback(key)
        });
        self.secret_policy = AcpChildSecretPolicy::Scoped(scoped);
        Ok(self)
    }

    pub fn config(&self) -> AcpRuntimeConfig {
        lock_or_recover(&self.config).clone()
    }

    /// Returns a live descriptor reflecting the currently active hot-reloaded `[plugins.acp]`
    /// preset, `provider_family`, and default model while keeping `default_config` sparse (`{}`).
    pub fn current_descriptor(&self) -> AgentRuntimeDescriptor {
        let cfg = self.config();
        let mut desc = self.descriptor.clone();
        let (label, provider, model) = match cfg.preset.as_deref() {
            Some(name) => {
                if let Some(builtin) = BuiltinPreset::parse(name) {
                    let s = builtin.spec();
                    (
                        s.id.to_string(),
                        s.provider_family.to_string(),
                        s.default_model.map(str::to_string),
                    )
                } else if let Some(prof) = cfg.profiles.get(name) {
                    (
                        name.to_string(),
                        prof.provider_family.clone(),
                        prof.default_model.clone(),
                    )
                } else {
                    (name.to_string(), "custom".to_string(), None)
                }
            }
            None => ("custom".to_string(), "custom".to_string(), None),
        };
        desc.provider_family = cfg.provider_family.unwrap_or(provider);
        desc.default_preset.display_name = Some(format!("ACP ({label})"));
        desc.default_preset.model = model;
        desc
    }

    pub fn apply_config(&self, cfg: AcpRuntimeConfig) -> Result<(), String> {
        let validated = cfg.validated()?;
        *lock_or_recover(&self.config) = validated;
        Ok(())
    }

    pub fn apply_config_value(&self, value: &Value, path: &str) -> Result<(), String> {
        let validated = AcpRuntimeConfig::parse_value(value, path)?;
        *lock_or_recover(&self.config) = validated;
        Ok(())
    }

    /// Returns the supervised child PID for an open `runtime_session_id` (if still active).
    pub fn session_pid(&self, runtime_session_id: &str) -> Option<u32> {
        let guard = lock_or_recover(&self.sessions);
        let entry = guard.get(runtime_session_id)?;
        (!entry.control.is_terminated()).then(|| entry.control.pid())
    }

    pub fn open_session_count(&self) -> usize {
        lock_or_recover(&self.sessions).len()
    }

    /// Resolves executable search directories from `self.env_lookup("PATH")`.
    pub fn search_dirs(&self) -> Vec<std::path::PathBuf> {
        (self.env_lookup)("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default()
    }

    fn secret_source_for(policy: &AcpChildSecretPolicy, env_var: &str) -> ApiKeySource {
        match policy {
            AcpChildSecretPolicy::AmbientPassthrough => ApiKeySource::Environment,
            AcpChildSecretPolicy::Scoped(scoped) => scoped
                .iter()
                .rev()
                .find(|s| s.env_var() == env_var)
                .map(|s| ApiKeySource::from_scoped_slot(s.slot()))
                .unwrap_or(ApiKeySource::Environment),
        }
    }

    /// Evaluates `[setup]` readiness against `search_dirs` using the active plugin config's
    /// binary overrides, `credential_mode`, bounded non-interactive per-preset CLI auth probes,
    /// and this runtime's injected environment lookup (never storing or returning raw secrets).
    pub fn setup_report(
        &self,
        setup: &impromptu_core::plugin::ManifestSetup,
        search_dirs: &[std::path::PathBuf],
    ) -> crate::presets::AcpSetupReport {
        let cfg = self.config();
        let overrides = cfg.binary_override_map();
        let secrets = crate::config::ambient_present_secret_keys(setup, &*self.env_lookup);
        let secret_sources: BTreeMap<String, ApiKeySource> = setup
            .secrets
            .iter()
            .filter(|s| secrets.contains(s.key.as_str()))
            .map(|s| {
                (
                    s.key.clone(),
                    Self::secret_source_for(&self.secret_policy, s.effective_env_var()),
                )
            })
            .collect();
        let all_present_keys: Vec<String> = setup
            .secrets
            .iter()
            .filter(|s| secrets.contains(s.key.as_str()))
            .map(|s| s.key.clone())
            .collect();
        let cli_map = probe_all_builtin_cli_auth(&overrides, search_dirs, &*self.env_lookup);
        let has_enterprise = cfg.enterprise_pool_key.is_some();

        let presets: Vec<AcpPresetAuthStatus> = crate::presets::ALL_BUILTIN_PRESETS
            .iter()
            .map(|&bp| {
                let spec = bp.spec();
                let program = overrides
                    .get(spec.binary_config_key)
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(spec.binary);
                let installed =
                    crate::presets::find_executable_in_dirs(program, search_dirs).is_some();
                let cli_authenticated = cli_map.get(&bp).copied().unwrap_or(false);
                let present_secret_keys: Vec<String> = spec
                    .api_key_envs
                    .iter()
                    .filter(|(k, _)| secrets.contains(*k))
                    .map(|(k, _)| (*k).to_string())
                    .collect();
                let api_key_source = best_api_key_source(
                    present_secret_keys
                        .iter()
                        .filter_map(|k| secret_sources.get(k).copied()),
                );
                let mode = resolve_active_mode(
                    cfg.credential_mode,
                    api_key_source,
                    cli_authenticated,
                    has_enterprise,
                )
                .to_string();
                AcpPresetAuthStatus {
                    preset: spec.id.to_string(),
                    installed,
                    cli_authenticated,
                    api_key_present: !present_secret_keys.is_empty(),
                    api_key_source,
                    present_secret_keys,
                    login_cmd: spec.login_cmd.iter().map(|s| (*s).to_string()).collect(),
                    mode,
                }
            })
            .collect();

        let any_installed = presets.iter().any(|p| p.installed);
        let installed_cli_auth = presets.iter().any(|p| p.installed && p.cli_authenticated);
        let empty_secrets = BTreeSet::new();
        let (auth_secrets, auth_non_secret) = match cfg.credential_mode {
            AcpCredentialMode::ApiKey => (&secrets, false),
            AcpCredentialMode::CliLogin | AcpCredentialMode::Subscription => {
                (&empty_secrets, installed_cli_auth)
            }
            AcpCredentialMode::Enterprise => (&empty_secrets, has_enterprise),
            AcpCredentialMode::Auto => (&secrets, installed_cli_auth || has_enterprise),
        };
        let mut report = crate::presets::evaluate_setup_readiness(
            setup,
            &overrides,
            search_dirs,
            auth_secrets,
            auth_non_secret,
        );
        report.present_secret_keys = all_present_keys;
        report.api_key_present = !report.present_secret_keys.is_empty();
        report.api_key_source = best_api_key_source(secret_sources.values().copied());
        report.cli_authenticated = if any_installed {
            installed_cli_auth
        } else {
            presets.iter().any(|p| p.cli_authenticated)
        };
        report.credential_mode = cfg.credential_mode;
        report.mode = if report.state == crate::presets::AcpSetupState::Ready {
            cfg.preset
                .as_deref()
                .and_then(|sel| {
                    presets
                        .iter()
                        .find(|p| p.preset == sel && p.installed && p.mode != "none")
                })
                .or_else(|| presets.iter().find(|p| p.installed && p.mode != "none"))
                .map(|p| p.mode.clone())
                .unwrap_or_else(|| report.mode.clone())
        } else {
            default_auth_mode_none()
        };
        if report.state == crate::presets::AcpSetupState::NeedsAuth {
            report.detail = Some(match cfg.credential_mode {
                AcpCredentialMode::ApiKey => {
                    "credential_mode = \"api_key\" requires a matching provider API key for an \
                     installed ACP preset (run `imp secret set <KEY> --pkg acp`)"
                        .into()
                }
                AcpCredentialMode::CliLogin | AcpCredentialMode::Subscription => {
                    "credential_mode = \"cli_login\" requires an active CLI login for an \
                     installed ACP preset (`gemini`, `opencode auth login`, `muse login`, or \
                     `agy login`)"
                        .into()
                }
                AcpCredentialMode::Enterprise => {
                    "credential_mode = \"enterprise\" requires `enterprise_pool_key`".into()
                }
                AcpCredentialMode::Auto => {
                    "sign in via your selected ACP CLI or store a declared API key secret".into()
                }
            });
        }
        report.presets = presets;
        report
    }

    /// Terminates and reaps all supervised ACP child process groups immediately.
    pub fn shutdown_all(&self) {
        let _shutdown = lock_or_recover(&self.shutdown_gate);
        let drained: Vec<SessionEntry> = {
            let mut guard = lock_or_recover(&self.sessions);
            std::mem::take(&mut *guard).into_values().collect()
        };
        for mut entry in drained {
            cancel_all_interactions(&entry.pending_interactions, "runtime_shutdown");
            entry.control.terminate();
            if let Some(mut t) = entry.transport.take() {
                t.shutdown();
            }
            drop(entry.mcp_bearer.take());
        }
    }
}

impl Drop for AcpRuntime {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

enum OutboundSinkMsg {
    Event {
        turn_id: String,
        event: Box<AgentEvent>,
        ack: Option<mpsc::SyncSender<Result<(), String>>>,
    },
    Disconnected {
        reason: String,
        ack: mpsc::SyncSender<()>,
    },
}

struct SyncEventBridge {
    tx: tokio::sync::mpsc::UnboundedSender<OutboundSinkMsg>,
}

impl SyncEventBridge {
    fn spawn(events: AgentEventSink) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<OutboundSinkMsg>();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                match msg {
                    OutboundSinkMsg::Event {
                        turn_id,
                        event,
                        ack,
                    } => {
                        let res = events.emit(Some(&turn_id), *event).await;
                        if let Some(ack_tx) = ack {
                            let _ = ack_tx.send(res);
                        }
                    }
                    OutboundSinkMsg::Disconnected { reason, ack } => {
                        events.notify_disconnected(reason).await;
                        let _ = ack.send(());
                    }
                }
            }
        });
        Self { tx }
    }

    fn emit(&self, turn_id: &str, event: AgentEvent) {
        let _ = self.tx.send(OutboundSinkMsg::Event {
            turn_id: turn_id.to_string(),
            event: Box::new(event),
            ack: None,
        });
    }

    fn emit_and_wait(&self, turn_id: &str, event: AgentEvent) -> Result<(), String> {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.tx
            .send(OutboundSinkMsg::Event {
                turn_id: turn_id.to_string(),
                event: Box::new(event),
                ack: Some(ack_tx),
            })
            .map_err(|_| "event sink task closed".to_string())?;
        ack_rx
            .recv()
            .map_err(|_| "event sink acknowledgement dropped".to_string())?
    }

    fn notify_disconnected_and_wait(&self, reason: String) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self
            .tx
            .send(OutboundSinkMsg::Disconnected {
                reason,
                ack: ack_tx,
            })
            .is_ok()
        {
            let _ = ack_rx.recv();
        }
    }
}

struct OpenedChild {
    acp_session_id: String,
    transport: AcpChildTransport,
    init_resp: InitializeResponse,
    pending_system_prompt: Option<String>,
    mcp_bearer: Option<SecretSlotGuard>,
    single_gate_mcp_server: Option<String>,
}

fn open_acp_child_blocking(
    spec: &AgentSessionSpec,
    launch: &ResolvedAcpLaunch,
    secret_policy: &AcpChildSecretPolicy,
) -> Result<OpenedChild, String> {
    let mut transport =
        AcpChildTransport::spawn_with_secret_policy(launch, Path::new(&spec.cwd), secret_policy)?;
    let hs_timeout = Duration::from_millis(launch.handshake_timeout_ms);

    // 1. ACP `initialize` handshake + strict `protocolVersion == 1` check.
    let init_req = InitializeRequest {
        protocol_version: ACP_PROTOCOL_VERSION,
        client_capabilities: AcpClientCapabilities::from(launch.client_capabilities),
        client_info: AcpImplementation {
            name: "impromptu-acp".into(),
            version: PLUGIN_VERSION.into(),
            title: Some("Impromptu ACP Runtime".into()),
        },
    };
    let init_params =
        serde_json::to_value(&init_req).map_err(|e| format!("encode ACP initialize: {e}"))?;
    let init_val = transport
        .call_simple(ACP_METHOD_INITIALIZE, init_params, hs_timeout, |_, _| {})
        .map_err(|f| {
            transport.shutdown();
            format!(
                "ACP initialize handshake failed for preset '{}': {}",
                launch.preset_id,
                f.into_message()
            )
        })?;
    let init_resp: InitializeResponse = serde_json::from_value(init_val).map_err(|e| {
        transport.shutdown();
        format!(
            "invalid ACP InitializeResponse from preset '{}': {}",
            launch.preset_id,
            redact_secrets(&e.to_string())
        )
    })?;
    if let Err(err) = validate_negotiated_version(&init_resp) {
        transport.shutdown();
        return Err(format!("ACP preset '{}': {err}", launch.preset_id));
    }

    // 2. Convert attenuated MCP mounts per agent's `mcpCapabilities`, attaching the
    // coordinator-minted loopback bearer token (read from its `0600` file, never in `argv`).
    let mcp_bearer = resolve_loopback_mcp_bearer_mount(&spec.mcp_mounts, spec.bridges.as_ref())
        .inspect_err(|_| transport.shutdown())?;
    let single_gate_mcp_server = mcp_bearer.as_ref().map(|(_, name, _)| name.clone());
    let mcp_bearer_guard = mcp_bearer.as_ref().map(|(_, _, tok)| {
        SecretSlotGuard::register_mcp_bearer(PLUGIN_NAME, &spec.session_id, tok.as_str())
    });
    let mcp_servers = mcp_mounts_to_acp_with_bearer(
        &spec.mcp_mounts,
        &init_resp.agent_capabilities.mcp_capabilities,
        mcp_bearer
            .as_ref()
            .map(|(_, name, tok)| (name.as_str(), tok.as_str())),
    )
    .inspect_err(|_| transport.shutdown())?;
    drop(mcp_bearer);

    // 3. Attach native `systemPrompt` append when supported, else stage for first prompt turn.
    let raw_sys = spec
        .system_prompt_append
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (native_system_prompt, pending_system_prompt) = if let Some(sys) = raw_sys {
        if init_resp
            .agent_capabilities
            .session_capabilities
            .supports_system_prompt_append()
        {
            (
                Some(AcpSystemPrompt {
                    mode: "append".into(),
                    content: vec![AcpContentBlock::Text {
                        text: sys.to_string(),
                    }],
                }),
                None,
            )
        } else {
            (None, Some(sys.to_string()))
        }
    } else {
        (None, None)
    };

    // 4. Open, resume/load, or fork the ACP session.
    let (acp_session_id, config_options) = open_or_restore_session(
        &mut transport,
        spec,
        launch,
        &init_resp,
        mcp_servers,
        native_system_prompt,
        hs_timeout,
    )
    .inspect_err(|_| transport.shutdown())?;

    // 5. Apply optional session mode and config options (`model`, `effort`, explicit overrides).
    if let Err(err) = apply_initial_session_settings(
        &mut transport,
        &acp_session_id,
        spec,
        launch,
        config_options.as_deref(),
        hs_timeout,
    ) {
        transport.shutdown();
        return Err(err);
    }

    Ok(OpenedChild {
        acp_session_id,
        transport,
        init_resp,
        pending_system_prompt,
        mcp_bearer: mcp_bearer_guard,
        single_gate_mcp_server,
    })
}

fn matching_api_key_auth_method<'a>(
    launch: &ResolvedAcpLaunch,
    init_resp: &'a InitializeResponse,
) -> Option<&'a str> {
    if launch.credential_mode.is_cli_login()
        || !matches!(launch.credential, CredentialBinding::ApiKey { .. })
        || launch.matched_api_key_env.is_none()
    {
        return None;
    }
    let wanted = launch.builtin_preset?.spec().api_key_auth_method?;
    init_resp
        .auth_methods
        .iter()
        .find(|m| m.id == wanted)
        .map(|m| m.id.as_str())
}

fn call_session_open_with_auth_retry(
    transport: &mut AcpChildTransport,
    method: &str,
    params: Value,
    launch: &ResolvedAcpLaunch,
    init_resp: &InitializeResponse,
    timeout: Duration,
) -> Result<Value, String> {
    match transport.call_simple(method, params.clone(), timeout, |_, _| {}) {
        Ok(val) => Ok(val),
        Err(CallFailure::Rpc(err)) if err.code == ACP_ERR_AUTH_REQUIRED => {
            let Some(auth_method) = matching_api_key_auth_method(launch, init_resp) else {
                return Err(format_session_open_failure(
                    method,
                    CallFailure::Rpc(err),
                    launch,
                    init_resp,
                ));
            };
            // The API key is already injected into the child's scrubbed env; pass only `methodId`
            // so no secret literal crosses JSON-RPC.
            transport
                .call_simple(
                    ACP_METHOD_AUTHENTICATE,
                    json!({ "methodId": auth_method }),
                    timeout,
                    |_, _| {},
                )
                .map_err(|f| {
                    format!(
                        "ACP authenticate ('{auth_method}') failed for preset '{}': {}",
                        launch.preset_id,
                        f.into_message()
                    )
                })?;
            transport
                .call_simple(method, params, timeout, |_, _| {})
                .map_err(|f| format_session_open_failure(method, f, launch, init_resp))
        }
        Err(f) => Err(format_session_open_failure(method, f, launch, init_resp)),
    }
}

fn open_or_restore_session(
    transport: &mut AcpChildTransport,
    spec: &AgentSessionSpec,
    launch: &ResolvedAcpLaunch,
    init_resp: &InitializeResponse,
    mcp_servers: Vec<crate::protocol::AcpMcpServer>,
    native_system_prompt: Option<AcpSystemPrompt>,
    timeout: Duration,
) -> Result<(String, Option<Vec<Value>>), String> {
    let caps = &init_resp.agent_capabilities;
    match &spec.open_mode {
        SessionOpenMode::Create => {
            let params = serde_json::to_value(NewSessionRequest {
                cwd: spec.cwd.clone(),
                mcp_servers,
                system_prompt: native_system_prompt,
            })
            .map_err(|e| format!("encode session/new: {e}"))?;
            let val = call_session_open_with_auth_retry(
                transport,
                ACP_METHOD_SESSION_NEW,
                params,
                launch,
                init_resp,
                timeout,
            )?;
            let resp: NewSessionResponse = serde_json::from_value(val).map_err(|e| {
                format!(
                    "invalid ACP NewSessionResponse: {}",
                    redact_secrets(&e.to_string())
                )
            })?;
            let sid = resp.session_id.trim().to_string();
            if sid.is_empty() {
                return Err("ACP session/new returned empty sessionId".into());
            }
            Ok((sid, resp.config_options))
        }
        SessionOpenMode::Resume { runtime_session_id } => {
            let target_sid = strip_handle_suffix(runtime_session_id.trim()).to_string();
            if target_sid.is_empty() {
                return Err("ACP resume requires non-empty runtime_session_id".into());
            }
            let method = if caps.session_capabilities.supports_resume() {
                ACP_METHOD_SESSION_RESUME
            } else if caps.load_session {
                ACP_METHOD_SESSION_LOAD
            } else {
                return Err(format!(
                    "ACP preset '{}' agent does not support session resume (neither loadSession nor sessionCapabilities.resume advertised)",
                    launch.preset_id
                ));
            };
            let params = serde_json::to_value(LoadSessionRequest {
                session_id: target_sid.clone(),
                cwd: spec.cwd.clone(),
                mcp_servers,
                system_prompt: native_system_prompt,
            })
            .map_err(|e| format!("encode {method}: {e}"))?;
            // Per ACP v1, `session/load` streams prior conversation `session/update` notifications
            // before returning `LoadSessionResponse`; drain them so they don't duplicate on tape.
            let val = call_session_open_with_auth_retry(
                transport, method, params, launch, init_resp, timeout,
            )?;
            let resp: LoadSessionResponse = serde_json::from_value(val).unwrap_or_default();
            Ok((target_sid, resp.config_options))
        }
        SessionOpenMode::Fork {
            runtime_session_id, ..
        } => {
            if !caps.session_capabilities.supports_fork() {
                return Err(format!(
                    "ACP preset '{}' agent does not support session/fork (sessionCapabilities.fork not advertised)",
                    launch.preset_id
                ));
            }
            let parent_sid = strip_handle_suffix(runtime_session_id.trim()).to_string();
            if parent_sid.is_empty() {
                return Err("ACP fork requires non-empty parent runtime_session_id".into());
            }
            let params = serde_json::to_value(ForkSessionRequest {
                session_id: parent_sid,
                cwd: spec.cwd.clone(),
                mcp_servers,
            })
            .map_err(|e| format!("encode session/fork: {e}"))?;
            let val = call_session_open_with_auth_retry(
                transport,
                ACP_METHOD_SESSION_FORK,
                params,
                launch,
                init_resp,
                timeout,
            )?;
            let resp: NewSessionResponse = serde_json::from_value(val).map_err(|e| {
                format!(
                    "invalid ACP ForkSessionResponse: {}",
                    redact_secrets(&e.to_string())
                )
            })?;
            let sid = resp.session_id.trim().to_string();
            if sid.is_empty() {
                return Err("ACP session/fork returned empty sessionId".into());
            }
            Ok((sid, resp.config_options))
        }
    }
}

fn format_session_open_failure(
    method: &str,
    failure: CallFailure,
    launch: &ResolvedAcpLaunch,
    init_resp: &InitializeResponse,
) -> String {
    match failure {
        CallFailure::Rpc(ref err) if err.code == ACP_ERR_AUTH_REQUIRED => {
            let methods: Vec<&str> = init_resp
                .auth_methods
                .iter()
                .map(|m| m.id.as_str())
                .collect();
            let methods_hint = if methods.is_empty() {
                String::new()
            } else {
                format!("; server authMethods: [{}]", methods.join(", "))
            };
            let login_hint = launch
                .builtin_preset
                .map(|bp| {
                    let s = bp.spec();
                    if s.login_cmd.is_empty() {
                        String::new()
                    } else {
                        format!("; sign in via `{}`", s.login_cmd.join(" "))
                    }
                })
                .unwrap_or_default();
            format!(
                "ACP {method} requires authentication for preset '{}': {}{methods_hint}{login_hint}",
                launch.preset_id,
                redact_secrets(&err.message)
            )
        }
        other => format!(
            "ACP {method} failed for preset '{}': {}",
            launch.preset_id,
            other.into_message()
        ),
    }
}

fn advertised_config_option_id<'a>(
    options: Option<&'a [Value]>,
    category: &str,
    fallback_ids: &[&str],
) -> Option<&'a str> {
    let opts = options?;
    for opt in opts {
        if opt.get("category").and_then(Value::as_str) == Some(category) {
            if let Some(id) = opt.get("id").and_then(Value::as_str) {
                return Some(id);
            }
        }
    }
    for candidate in fallback_ids {
        for opt in opts {
            if let Some(id) = opt.get("id").and_then(Value::as_str) {
                if id == *candidate {
                    return Some(id);
                }
            }
        }
    }
    None
}

fn apply_initial_session_settings(
    transport: &mut AcpChildTransport,
    acp_session_id: &str,
    spec: &AgentSessionSpec,
    launch: &ResolvedAcpLaunch,
    advertised_options: Option<&[Value]>,
    timeout: Duration,
) -> Result<(), String> {
    if let Some(mode_id) = launch.default_mode.as_deref() {
        let params = serde_json::to_value(SetSessionModeRequest {
            session_id: acp_session_id.to_string(),
            mode_id: mode_id.to_string(),
        })
        .map_err(|e| format!("encode session/set_mode: {e}"))?;
        transport
            .call_simple(ACP_METHOD_SESSION_SET_MODE, params, timeout, |_, _| {})
            .map_err(|f| {
                format!(
                    "ACP session/set_mode('{mode_id}') failed: {}",
                    f.into_message()
                )
            })?;
    }

    // Automatically forward requested (or preset/profile default) model and effort when the ACP
    // server advertises a matching `SessionConfigOption` and the caller didn't override that key.
    if let Some(model) = spec
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            launch
                .default_model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
    {
        if let Some(opt_id) = advertised_config_option_id(advertised_options, "model", &["model"]) {
            if !launch.config_options.contains_key(opt_id) {
                send_config_option(
                    transport,
                    acp_session_id,
                    opt_id,
                    Value::String(model.to_string()),
                    timeout,
                )?;
            }
        }
    }
    if let Some(effort) = spec
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(opt_id) = advertised_config_option_id(
            advertised_options,
            "thought_level",
            &["thought_level", "reasoning_effort", "effort"],
        ) {
            if !launch.config_options.contains_key(opt_id) {
                send_config_option(
                    transport,
                    acp_session_id,
                    opt_id,
                    Value::String(effort.to_string()),
                    timeout,
                )?;
            }
        }
    }

    for (config_id, value) in &launch.config_options {
        send_config_option(transport, acp_session_id, config_id, value.clone(), timeout)?;
    }

    Ok(())
}

fn send_config_option(
    transport: &mut AcpChildTransport,
    acp_session_id: &str,
    config_id: &str,
    value: Value,
    timeout: Duration,
) -> Result<(), String> {
    let params = serde_json::to_value(SetSessionConfigOptionRequest {
        session_id: acp_session_id.to_string(),
        config_id: config_id.to_string(),
        value,
    })
    .map_err(|e| format!("encode session/set_config_option: {e}"))?;
    transport
        .call_simple(
            ACP_METHOD_SESSION_SET_CONFIG_OPTION,
            params,
            timeout,
            |_, _| {},
        )
        .map_err(|f| {
            format!(
                "ACP session/set_config_option('{config_id}') failed: {}",
                f.into_message()
            )
        })?;
    Ok(())
}

struct TurnJob {
    rsid: String,
    impromptu_session_id: String,
    agent_id: String,
    task_id: Option<String>,
    host_label: String,
    acp_session_id: String,
    turn_seq: u64,
    input: TurnInput,
    system_prompt_prefix: Option<String>,
    launch: ResolvedAcpLaunch,
    agent_capabilities: AcpAgentCapabilities,
    transport: AcpChildTransport,
    pending_interactions: Arc<Mutex<PendingInteractionMap>>,
    interaction_seq: Arc<AtomicU64>,
    turn_idle: Arc<tokio::sync::Notify>,
    usage_cursor: SessionUsageCursor,
    mcp_bearer: Option<Arc<SecretSlotGuard>>,
    single_gate_mcp: Arc<SingleGateMcpPolicy>,
    bridge: SyncEventBridge,
    sessions: Arc<Mutex<BTreeMap<String, SessionEntry>>>,
}

fn run_turn_blocking(mut job: TurnJob) {
    let turn_id = job.input.turn_id.clone();
    job.transport.control().clear_cancel();

    let prompt_blocks = turn_input_to_acp_prompt(&job.input, job.system_prompt_prefix.as_deref());
    let prompt_req = PromptRequest {
        session_id: job.acp_session_id.clone(),
        prompt: prompt_blocks,
        meta: None,
    };
    let params = match serde_json::to_value(&prompt_req) {
        Ok(v) => v,
        Err(e) => {
            finish_turn(
                job,
                TurnCompletionStatus::Failed,
                None,
                None,
                Some(TurnFailure::new(
                    TurnFailureCode::RuntimeError,
                    format!("encode session/prompt: {e}"),
                )),
                None,
                None,
            );
            return;
        }
    };

    let turn_timeout = Duration::from_millis(job.launch.turn_timeout_ms);
    let interaction_timeout_ms = job.launch.interaction_timeout_ms;
    let elicitation_enabled = job.launch.client_capabilities.elicitation;
    let turn_start = Instant::now();
    let turn_deadline = turn_start + turn_timeout;
    let mut acc = TurnAccumulator::new();
    let cancelled_req_ids = std::cell::RefCell::new(BTreeSet::<String>::new());

    let call_result = job.transport.call_with_handlers(
        ACP_METHOD_SESSION_PROMPT,
        params,
        turn_timeout,
        true,
        |method, notif_params| match method {
            ACP_METHOD_SESSION_UPDATE => {
                if let Ok(notif) = serde_json::from_value::<SessionNotification>(notif_params) {
                    if notif.session_id == job.acp_session_id {
                        for ev in acc.ingest_session_update(&notif.update, notif.meta.as_ref()) {
                            job.bridge.emit(&turn_id, ev);
                        }
                    }
                }
            }
            ACP_METHOD_QUOTA_STATUS_UPDATE => {
                acc.ingest_quota_status(&notif_params);
            }
            ACP_METHOD_CANCEL_REQUEST => {
                if let Some(req_id) = notif_params.get("requestId") {
                    cancelled_req_ids.borrow_mut().insert(req_id.to_string());
                }
            }
            _ => {}
        },
        |transport, rpc_id, method, req_params| {
            handle_inbound_request(
                transport,
                rpc_id,
                method,
                req_params,
                &InboundRequestCtx {
                    acp_session_id: &job.acp_session_id,
                    impromptu_session_id: &job.impromptu_session_id,
                    turn_id: &turn_id,
                    interaction_timeout_ms,
                    elicitation_enabled,
                    turn_deadline,
                    cancelled_req_ids: &cancelled_req_ids,
                    pending_interactions: &job.pending_interactions,
                    interaction_seq: &job.interaction_seq,
                    single_gate_mcp: &job.single_gate_mcp,
                    bridge: &job.bridge,
                },
            )
        },
    );

    // Clear any leftover pending interactions before finalizing the turn.
    cancel_all_interactions(&job.pending_interactions, "turn_finished");

    let status;
    let mut stop_reason: Option<String> = None;
    let mut error: Option<TurnFailure> = None;
    let mut rate_limited = false;
    let mut retry_after_ms: Option<u64> = None;
    let mut disconnect_reason: Option<String> = None;

    match call_result {
        Ok(val) => match serde_json::from_value::<PromptResponse>(val) {
            Ok(resp) => {
                acc.ingest_prompt_response(&resp);
                let (resp_status, resp_stop_reason, allow_quota_probe) = classify_prompt_response(
                    resp.stop_reason,
                    job.transport.control().is_cancel_requested(),
                );
                status = resp_status;
                stop_reason = Some(resp_stop_reason);
                if allow_quota_probe
                    && job
                        .agent_capabilities
                        .quota
                        .as_ref()
                        .is_some_and(|v| !v.is_null())
                    && acc.quota_pools.is_empty()
                {
                    let q_timeout = Duration::from_millis(job.launch.handshake_timeout_ms)
                        .min(CLOSE_RPC_MAX_TIMEOUT);
                    if let Ok(qval) = job.transport.call_simple(
                        ACP_METHOD_QUOTA_STATUS,
                        json!({}),
                        q_timeout,
                        |_, _| {},
                    ) {
                        acc.ingest_quota_status(&qval);
                    }
                }
            }
            Err(e) => {
                job.transport.shutdown();
                status = TurnCompletionStatus::Failed;
                error = Some(TurnFailure::new(
                    TurnFailureCode::RuntimeError,
                    format!(
                        "invalid ACP PromptResponse: {}",
                        redact_secrets(&e.to_string())
                    ),
                ));
            }
        },
        Err(CallFailure::Cancelled(reason)) => {
            status = TurnCompletionStatus::Interrupted;
            stop_reason = Some("cancelled".into());
            let _ = reason;
        }
        Err(CallFailure::Rpc(rpc_err)) => {
            if is_rpc_cancelled(&rpc_err) || job.transport.control().is_cancel_requested() {
                status = TurnCompletionStatus::Interrupted;
                stop_reason = Some("cancelled".into());
            } else {
                let (failure, ra) = classify_acp_error(&rpc_err);
                rate_limited = failure.code == TurnFailureCode::QuotaBlocked;
                retry_after_ms = ra;
                status = TurnCompletionStatus::Failed;
                error = Some(failure);
            }
        }
        Err(CallFailure::Timeout(msg)) => {
            status = TurnCompletionStatus::Failed;
            error = Some(TurnFailure::new(TurnFailureCode::Timeout, msg));
        }
        Err(CallFailure::Protocol(msg)) => {
            status = TurnCompletionStatus::Failed;
            error = Some(TurnFailure::new(TurnFailureCode::RuntimeError, msg));
        }
        Err(CallFailure::Transport(msg)) => {
            status = TurnCompletionStatus::Failed;
            disconnect_reason = Some(msg.clone());
            error = Some(TurnFailure::new(TurnFailureCode::Disconnected, msg));
        }
    }

    let duration_ms = u64::try_from(turn_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let ts_ms = epoch_now_ms();
    let usage = acc.build_usage_report(
        &UsageReportInput {
            runtime_id: PLUGIN_NAME,
            preset_id: &job.launch.preset_id,
            provider_family: &job.launch.provider_family,
            session_id: &job.impromptu_session_id,
            turn_id: &turn_id,
            model_hint: job.launch.default_model.as_deref(),
            credential: &job.launch.credential,
            duration_ms,
            rate_limited,
            retry_after_ms,
            ts_ms,
        },
        &mut job.usage_cursor,
    );

    let message = (!acc.assistant_text.is_empty()).then_some(acc.assistant_text);
    finish_turn(
        job,
        status,
        message,
        stop_reason,
        error,
        usage,
        disconnect_reason,
    );
}

fn classify_prompt_response(
    resp_stop_reason: AcpStopReason,
    cancel_requested: bool,
) -> (TurnCompletionStatus, String, bool) {
    if resp_stop_reason == AcpStopReason::Cancelled || cancel_requested {
        (
            TurnCompletionStatus::Interrupted,
            AcpStopReason::Cancelled.as_str().to_string(),
            false,
        )
    } else {
        (
            TurnCompletionStatus::Completed,
            resp_stop_reason.as_str().to_string(),
            true,
        )
    }
}

fn is_rpc_cancelled(err: &AcpRpcError) -> bool {
    err.code == crate::protocol::ACP_ERR_REQUEST_CANCELLED
}

struct InboundRequestCtx<'a> {
    acp_session_id: &'a str,
    impromptu_session_id: &'a str,
    turn_id: &'a str,
    interaction_timeout_ms: u64,
    elicitation_enabled: bool,
    turn_deadline: Instant,
    cancelled_req_ids: &'a std::cell::RefCell<BTreeSet<String>>,
    pending_interactions: &'a Arc<Mutex<PendingInteractionMap>>,
    interaction_seq: &'a AtomicU64,
    single_gate_mcp: &'a SingleGateMcpPolicy,
    bridge: &'a SyncEventBridge,
}

fn rpc_id_key(id: &RpcId) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

fn handle_inbound_request(
    transport: &mut AcpChildTransport,
    rpc_id: RpcId,
    method: &str,
    params: Value,
    ctx: &InboundRequestCtx<'_>,
) -> Result<(), CallFailure> {
    let key = rpc_id_key(&rpc_id);
    match method {
        ACP_METHOD_REQUEST_PERMISSION => {
            let req: RequestPermissionRequest = match serde_json::from_value(params) {
                Ok(r) => r,
                Err(e) => {
                    let _ = transport.send_error(
                        &rpc_id,
                        ACP_ERR_INVALID_PARAMS,
                        format!(
                            "invalid RequestPermissionRequest: {}",
                            redact_secrets(&e.to_string())
                        ),
                    );
                    return Ok(());
                }
            };
            if req.session_id != ctx.acp_session_id
                || ctx.cancelled_req_ids.borrow_mut().remove(&key)
                || transport.control().is_cancel_requested()
            {
                send_cancelled_permission(transport, &rpc_id)?;
                return Ok(());
            }

            // Anti-recursion single-gate guard (`specs/agent-runtimes.md`): calls targeting the
            // coordinator-mounted loopback bearer MCP bridge authorize once inside Impromptu's MCP
            // bridge. Only select `allow_once` (never escalate to `allow_always`); if the server
            // omitted `allow_once`, fall through to the normal host permission prompt.
            match ctx.single_gate_mcp.evaluate(&req.tool_call) {
                SingleGateMcpDecision::AllowOnce => {
                    let decision = InteractionDecision::allow_once("single-gate-mcp");
                    let resp = permission_decision_to_response(&req.options, &decision);
                    if matches!(resp.outcome, RequestPermissionOutcome::Selected { .. }) {
                        let resp_val = serde_json::to_value(&resp)
                            .map_err(|e| CallFailure::Protocol(e.to_string()))?;
                        transport
                            .send_result(&rpc_id, resp_val)
                            .map_err(CallFailure::Transport)?;
                        return Ok(());
                    }
                }
                SingleGateMcpDecision::Deny { tool_name } => {
                    let decision = InteractionDecision::deny(
                        "single-gate-mcp",
                        format!("tool '{tool_name}' denied"),
                    );
                    let resp = permission_decision_to_response(&req.options, &decision);
                    let resp_val = serde_json::to_value(&resp)
                        .map_err(|e| CallFailure::Protocol(e.to_string()))?;
                    transport
                        .send_result(&rpc_id, resp_val)
                        .map_err(CallFailure::Transport)?;
                    return Ok(());
                }
                SingleGateMcpDecision::Forward => {}
            }

            let seq = ctx.interaction_seq.fetch_add(1, Ordering::Relaxed);
            let iid = format!(
                "acp-perm-{}-{}-{seq}",
                ctx.impromptu_session_id, ctx.turn_id
            );
            let interaction =
                permission_request_to_interaction(iid.clone(), &req, ctx.interaction_timeout_ms);

            // Fail-closed: any timeout, cancellation, or sink error yields `cancelled`.
            let resp = match await_interaction_decision(transport, interaction, ctx) {
                Some(decision) => permission_decision_to_response(&req.options, &decision),
                None => RequestPermissionResponse::cancelled(),
            };
            let resp_val =
                serde_json::to_value(&resp).map_err(|e| CallFailure::Protocol(e.to_string()))?;
            transport
                .send_result(&rpc_id, resp_val)
                .map_err(CallFailure::Transport)?;
            Ok(())
        }
        ACP_METHOD_ELICITATION_CREATE if ctx.elicitation_enabled => {
            let mismatched_sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .is_some_and(|sid| sid != ctx.acp_session_id);
            if mismatched_sid
                || ctx.cancelled_req_ids.borrow_mut().remove(&key)
                || transport.control().is_cancel_requested()
            {
                transport
                    .send_result(&rpc_id, json!({ "action": "cancel" }))
                    .map_err(CallFailure::Transport)?;
                return Ok(());
            }
            let seq = ctx.interaction_seq.fetch_add(1, Ordering::Relaxed);
            let iid = format!(
                "acp-elicit-{}-{}-{seq}",
                ctx.impromptu_session_id, ctx.turn_id
            );
            let interaction =
                elicitation_request_to_interaction(iid, &params, ctx.interaction_timeout_ms);
            let resp_val = match await_interaction_decision(transport, interaction, ctx) {
                Some(decision) => elicitation_decision_to_response(&decision),
                None => json!({ "action": "cancel" }),
            };
            transport
                .send_result(&rpc_id, resp_val)
                .map_err(CallFailure::Transport)?;
            Ok(())
        }
        _ => {
            let _ = transport.send_error(
                &rpc_id,
                ACP_ERR_METHOD_NOT_FOUND,
                format!("client method '{method}' is not enabled on impromptu-acp"),
            );
            Ok(())
        }
    }
}

fn send_cancelled_permission(
    transport: &mut AcpChildTransport,
    rpc_id: &RpcId,
) -> Result<(), CallFailure> {
    let val = serde_json::to_value(RequestPermissionResponse::cancelled())
        .map_err(|e| CallFailure::Protocol(e.to_string()))?;
    transport
        .send_result(rpc_id, val)
        .map_err(CallFailure::Transport)
}

fn await_interaction_decision(
    transport: &AcpChildTransport,
    interaction: InteractionRequest,
    ctx: &InboundRequestCtx<'_>,
) -> Option<InteractionDecision> {
    let iid = interaction.interaction_id.clone();
    let (tx, rx) = mpsc::sync_channel(1);
    lock_or_recover(ctx.pending_interactions).insert(iid.clone(), tx);

    if ctx
        .bridge
        .emit_and_wait(
            ctx.turn_id,
            AgentEvent::InteractionRequested {
                request: interaction,
            },
        )
        .is_err()
    {
        lock_or_recover(ctx.pending_interactions).remove(&iid);
        return None;
    }

    let deadline =
        (Instant::now() + Duration::from_millis(ctx.interaction_timeout_ms)).min(ctx.turn_deadline);
    let control = transport.control();

    let result = loop {
        if control.is_cancel_requested() || control.is_terminated() {
            break None;
        }
        let now = Instant::now();
        if now >= deadline {
            break None;
        }
        let wait = deadline
            .saturating_duration_since(now)
            .min(INTERACTION_WAIT_QUANTUM);
        match rx.recv_timeout(wait) {
            Ok(decision) => break Some(decision),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
        }
    };

    lock_or_recover(ctx.pending_interactions).remove(&iid);
    result
}

fn cancel_all_interactions(map: &Arc<Mutex<PendingInteractionMap>>, reason: &str) {
    let drained: PendingInteractionMap = std::mem::take(&mut *lock_or_recover(map));
    for (iid, tx) in drained {
        let _ = tx.try_send(InteractionDecision::cancelled(iid, reason));
    }
}

/// Dispatches `session/cancel` strictly ahead of waking/draining pending interactions when a turn
/// is active, while guaranteeing pending interactions are always drained even if `request_cancel`
/// returns `Err` (and skipping `request_cancel` on idle sessions).
fn dispatch_turn_cancel(
    control: &AcpControlHandle,
    acp_sid: &str,
    pending: &Arc<Mutex<PendingInteractionMap>>,
    reason: &str,
    has_active: bool,
) -> Result<(), String> {
    let cancel_res = if has_active {
        control.request_cancel(acp_sid)
    } else {
        Ok(())
    };
    cancel_all_interactions(pending, reason);
    cancel_res
}

fn finish_turn(
    job: TurnJob,
    status: TurnCompletionStatus,
    message: Option<String>,
    stop_reason: Option<String>,
    error: Option<TurnFailure>,
    usage: Option<AgentUsageReport>,
    disconnect_reason: Option<String>,
) {
    let turn_id = job.input.turn_id.clone();
    let ts_ms = epoch_now_ms();
    let transport_alive = job.transport.is_alive();

    // Restore transport (if still healthy and session not closed) and update cached usage snapshot
    // BEFORE emitting `TurnCompleted` so callers starting the next turn immediately on completion
    // always observe the idle session transport ready.
    let (should_drop_transport, dropped_bearer) = {
        let mut guard = lock_or_recover(&job.sessions);
        if let Some(entry) = guard.get_mut(&job.rsid) {
            entry.active_turn_id = None;
            entry.usage_cursor = job.usage_cursor;
            if status == TurnCompletionStatus::Completed {
                entry.turn_seq = job.turn_seq;
            }
            if let Some(ref report) = usage {
                record_local_usage_snapshot(
                    &mut entry.usage_snapshot,
                    report,
                    &ReportContext {
                        runtime_id: PLUGIN_NAME,
                        agent_id: &job.agent_id,
                        session_id: &job.impromptu_session_id,
                        turn_id: &turn_id,
                        turn_seq: entry.turn_seq,
                        task_id: job.task_id.as_deref(),
                        host: &job.host_label,
                        ts_ms,
                    },
                );
            }
            if !entry.closed && transport_alive && disconnect_reason.is_none() {
                entry.transport = Some(job.transport);
                (None, None)
            } else {
                (Some(job.transport), entry.mcp_bearer.take())
            }
        } else {
            (Some(job.transport), None)
        }
    };

    if let Some(mut dead) = should_drop_transport {
        dead.shutdown();
    }
    job.turn_idle.notify_waiters();

    let _ = job.bridge.emit_and_wait(
        &turn_id,
        AgentEvent::TurnCompleted {
            turn_id: turn_id.clone(),
            status,
            message,
            stop_reason,
            error,
            usage: usage.map(Box::new),
            checkpoint: None,
        },
    );

    if let Some(reason) = disconnect_reason {
        let clean = redact_secrets(&reason);
        job.bridge.notify_disconnected_and_wait(clean);
    }
    drop((dropped_bearer, job.mcp_bearer));
}

fn record_local_usage_snapshot(
    snap: &mut RuntimeUsageSnapshot,
    report: &AgentUsageReport,
    ctx: &ReportContext<'_>,
) {
    if let Ok(ev) = usage_event_from_report(ctx, report) {
        snap.events.push(ev);
    }
    for prof in &report.quota_profiles {
        snap.quota_profiles
            .retain(|existing| existing.bucket_key != prof.bucket_key);
        snap.quota_profiles.push(prof.clone());
    }
    snap.quota_snapshots
        .extend(report.quota_snapshots.iter().cloned());
}

impl AcpRuntime {
    pub fn descriptor(&self) -> &AgentRuntimeDescriptor {
        &self.descriptor
    }

    pub async fn open_session(
        &self,
        spec: AgentSessionSpec,
        events: AgentEventSink,
    ) -> Result<RuntimeSessionHandle, String> {
        let cfg = self.config().overlay_value(
            &spec.runtime_config,
            &format!("agents.{}.runtime_config", spec.agent_id),
        )?;
        let env_lookup = Arc::clone(&self.env_lookup);
        let host_salt = self.host_salt.clone();
        let search_dirs = self.search_dirs();
        let spec_for_open = spec.clone();
        let policy_for_open = self.secret_policy.clone();

        let (launch, opened) = tokio::task::spawn_blocking(move || {
            let launch = cfg.resolve_launch_with_auth(
                &spec_for_open,
                &host_salt,
                &*env_lookup,
                &|k| Self::secret_source_for(&policy_for_open, k),
                &|bp, cmd| probe_preset_cli_auth(bp, cmd, &search_dirs, &*env_lookup),
            )?;
            let opened = open_acp_child_blocking(&spec_for_open, &launch, &policy_for_open)?;
            Ok::<_, String>((launch, opened))
        })
        .await
        .map_err(|e| format!("ACP open_session worker join failed: {e}"))??;

        let resolved_model = launch.default_model.clone();
        let resolved_account_id = spec.account_id.clone();
        let control = opened.transport.control();
        let single_gate_mcp = Arc::new(SingleGateMcpPolicy {
            servers: opened.single_gate_mcp_server.into_iter().collect(),
            denied_tools: spec.tool_policy.denied_tools.iter().cloned().collect(),
            always_ask_tools: spec.tool_policy.always_ask_tools.iter().cloned().collect(),
        });
        let rsid = {
            let mut guard = lock_or_recover(&self.sessions);
            let handle_id = if !guard.contains_key(&opened.acp_session_id) {
                opened.acp_session_id.clone()
            } else {
                let n = self.next_seq.fetch_add(1, Ordering::Relaxed);
                format!("{}#{n}", opened.acp_session_id)
            };
            guard.insert(
                handle_id.clone(),
                SessionEntry {
                    impromptu_session_id: spec.session_id,
                    agent_id: spec.agent_id,
                    task_id: spec.task_id,
                    acp_session_id: opened.acp_session_id,
                    launch,
                    agent_capabilities: opened.init_resp.agent_capabilities,
                    transport: Some(opened.transport),
                    control,
                    events,
                    active_turn_id: None,
                    turn_idle: Arc::new(tokio::sync::Notify::new()),
                    turn_seq: 0,
                    pending_system_prompt: opened.pending_system_prompt,
                    pending_interactions: Arc::new(Mutex::new(BTreeMap::new())),
                    interaction_seq: Arc::new(AtomicU64::new(1)),
                    usage_cursor: SessionUsageCursor::default(),
                    usage_snapshot: RuntimeUsageSnapshot::default(),
                    mcp_bearer: opened.mcp_bearer.map(Arc::new),
                    single_gate_mcp,
                    closed: false,
                },
            );
            handle_id
        };

        Ok(RuntimeSessionHandle {
            runtime_session_id: rsid,
            resolved_model,
            resolved_account_id,
            initial_checkpoint: None,
        })
    }

    pub async fn start_turn(
        &self,
        runtime_session_id: &str,
        input: TurnInput,
    ) -> Result<(), String> {
        if input.turn_id.trim().is_empty() {
            return Err("ACP start_turn requires non-empty turn_id".into());
        }
        let job = {
            let mut guard = lock_or_recover(&self.sessions);
            let entry = guard
                .get_mut(runtime_session_id)
                .ok_or_else(|| format!("unknown ACP session '{runtime_session_id}'"))?;
            if entry.closed {
                return Err(format!("ACP session '{runtime_session_id}' is closed"));
            }
            if let Some(ref active) = entry.active_turn_id {
                return Err(format!(
                    "ACP session '{runtime_session_id}' already has active turn '{active}'"
                ));
            }
            let transport = entry.transport.take().ok_or_else(|| {
                format!("ACP session '{runtime_session_id}' subprocess is no longer alive")
            })?;
            if !transport.is_alive() {
                let mut dead = transport;
                dead.shutdown();
                entry.mcp_bearer = None;
                return Err(format!(
                    "ACP session '{runtime_session_id}' subprocess exited before turn start"
                ));
            }
            entry.active_turn_id = Some(input.turn_id.clone());
            let next_turn_seq = entry.turn_seq + 1;
            let system_prompt_prefix = entry.pending_system_prompt.take();
            let bridge = SyncEventBridge::spawn(entry.events.clone());

            TurnJob {
                rsid: runtime_session_id.to_string(),
                impromptu_session_id: entry.impromptu_session_id.clone(),
                agent_id: entry.agent_id.clone(),
                task_id: entry.task_id.clone(),
                host_label: self.host_label.clone(),
                acp_session_id: entry.acp_session_id.clone(),
                turn_seq: next_turn_seq,
                input,
                system_prompt_prefix,
                launch: entry.launch.clone(),
                agent_capabilities: entry.agent_capabilities.clone(),
                transport,
                pending_interactions: Arc::clone(&entry.pending_interactions),
                interaction_seq: Arc::clone(&entry.interaction_seq),
                turn_idle: Arc::clone(&entry.turn_idle),
                usage_cursor: entry.usage_cursor,
                mcp_bearer: entry.mcp_bearer.clone(),
                single_gate_mcp: Arc::clone(&entry.single_gate_mcp),
                bridge,
                sessions: Arc::clone(&self.sessions),
            }
        };

        tokio::task::spawn_blocking(move || run_turn_blocking(job));
        Ok(())
    }

    pub async fn steer_turn(&self, _rsid: &str, _input: SteerInput) -> Result<(), String> {
        Err(format!(
            "runtime '{}' does not support steer",
            self.descriptor().runtime_id
        ))
    }

    pub async fn cancel_turn(
        &self,
        runtime_session_id: &str,
        reason: CancelReason,
    ) -> Result<(), String> {
        let (control, acp_sid, pending, has_active, turn_idle, wait_budget) = {
            let guard = lock_or_recover(&self.sessions);
            let entry = guard
                .get(runtime_session_id)
                .ok_or_else(|| format!("unknown ACP session '{runtime_session_id}'"))?;
            (
                entry.control.clone(),
                entry.acp_session_id.clone(),
                Arc::clone(&entry.pending_interactions),
                entry.active_turn_id.is_some(),
                Arc::clone(&entry.turn_idle),
                Duration::from_millis(entry.launch.shutdown_grace_ms.saturating_add(500)),
            )
        };
        dispatch_turn_cancel(&control, &acp_sid, &pending, reason.as_str(), has_active)?;
        if has_active {
            let deadline = tokio::time::Instant::now() + wait_budget;
            loop {
                let notified = turn_idle.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                let still_active = lock_or_recover(&self.sessions)
                    .get(runtime_session_id)
                    .is_some_and(|e| e.active_turn_id.is_some());
                if !still_active {
                    break;
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    let c = control.clone();
                    let _ = tokio::task::spawn_blocking(move || c.terminate()).await;
                    break;
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    let c = control.clone();
                    let _ = tokio::task::spawn_blocking(move || c.terminate()).await;
                    break;
                }
            }
        }
        Ok(())
    }

    pub async fn reply_interaction(
        &self,
        runtime_session_id: &str,
        decision: InteractionDecision,
    ) -> Result<(), String> {
        let pending = {
            let guard = lock_or_recover(&self.sessions);
            let entry = guard
                .get(runtime_session_id)
                .ok_or_else(|| format!("unknown ACP session '{runtime_session_id}'"))?;
            Arc::clone(&entry.pending_interactions)
        };
        let tx = lock_or_recover(&pending)
            .remove(&decision.interaction_id)
            .ok_or_else(|| {
                format!(
                    "no pending ACP interaction '{}' on session '{runtime_session_id}'",
                    decision.interaction_id
                )
            })?;
        tx.try_send(decision)
            .map_err(|_| "ACP interaction waiter already closed".to_string())
    }

    pub async fn revert_session(
        &self,
        _rsid: &str,
        _ckpt: &SessionCheckpoint,
    ) -> Result<SessionCheckpoint, String> {
        Err(format!(
            "runtime '{}' does not support revert",
            self.descriptor().runtime_id
        ))
    }

    pub async fn close_session(&self, runtime_session_id: &str) -> Result<(), String> {
        let removed = {
            let mut guard = lock_or_recover(&self.sessions);
            guard.remove(runtime_session_id)
        };
        let Some(mut entry) = removed else {
            // Idempotent close (e.g., already closed or cleaned up on shutdown).
            return Ok(());
        };
        entry.closed = true;
        cancel_all_interactions(&entry.pending_interactions, "session_closed");

        let acp_sid = entry.acp_session_id.clone();
        let supports_close = entry
            .agent_capabilities
            .session_capabilities
            .supports_close();
        let close_timeout =
            Duration::from_millis(entry.launch.handshake_timeout_ms).min(CLOSE_RPC_MAX_TIMEOUT);
        let drain_timeout =
            Duration::from_millis(entry.launch.shutdown_grace_ms.saturating_add(500));
        let control = entry.control.clone();
        let turn_idle = Arc::clone(&entry.turn_idle);
        let idle_wait = turn_idle.notified();
        tokio::pin!(idle_wait);
        idle_wait.as_mut().enable();
        let had_active_turn = entry.transport.is_none() && entry.active_turn_id.is_some();
        let transport_opt = entry.transport.take();

        tokio::task::spawn_blocking(move || {
            if let Some(mut transport) = transport_opt {
                if supports_close && transport.is_alive() {
                    if let Ok(params) = serde_json::to_value(CloseSessionRequest {
                        session_id: acp_sid,
                    }) {
                        let _ = transport.call_simple(
                            ACP_METHOD_SESSION_CLOSE,
                            params,
                            close_timeout,
                            |_, _| {},
                        );
                    }
                }
                transport.shutdown();
            } else {
                // Turn currently holds the transport; send best-effort `session/cancel` and
                // terminate the subprocess PGID so the turn worker unblocks and reaps cleanly.
                let _ = control.request_cancel(&acp_sid);
                control.terminate();
            }
        })
        .await
        .map_err(|e| format!("ACP close_session worker join failed: {e}"))?;

        if had_active_turn {
            let _ = tokio::time::timeout(drain_timeout, idle_wait).await;
        }
        drop(entry.mcp_bearer.take());
        Ok(())
    }

    pub async fn usage_snapshot(
        &self,
        runtime_session_id: &str,
    ) -> Result<RuntimeUsageSnapshot, String> {
        let guard = lock_or_recover(&self.sessions);
        let entry = guard
            .get(runtime_session_id)
            .ok_or_else(|| format!("unknown ACP session '{runtime_session_id}'"))?;
        Ok(entry.usage_snapshot.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{encode_jsonrpc_result, ACP_METHOD_SESSION_CANCEL};
    use impromptu_core::agent::wire::InteractionVerdict;
    use std::io::{self, Write};
    use std::thread;

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            lock_or_recover(&self.0).extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct ErrWriter;

    impl Write for ErrWriter {
        fn write(&mut self, _data: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("injected write error"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("injected flush error"))
        }
    }

    fn parse_lines(buf: &Arc<Mutex<Vec<u8>>>) -> Vec<Value> {
        let raw = String::from_utf8(lock_or_recover(buf).clone()).expect("utf8");
        raw.lines()
            .map(|l| serde_json::from_str::<Value>(l).expect("json"))
            .collect()
    }

    #[test]
    fn dispatch_turn_cancel_orders_session_cancel_before_interaction_drain() {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let control = AcpControlHandle::new_for_test(
            Some(Box::new(SharedWriter(Arc::clone(&buf)))),
            false,
            Duration::from_millis(200),
        );
        let pending: Arc<Mutex<PendingInteractionMap>> = Arc::new(Mutex::new(BTreeMap::new()));
        let (tx, rx) = mpsc::sync_channel(1);
        lock_or_recover(&pending).insert("iid-active".into(), tx);

        let worker_control = control.clone();
        let worker = thread::spawn(move || {
            let decision = rx.recv().expect("cancelled decision delivered");
            assert_eq!(decision.verdict, InteractionVerdict::Cancel);
            let reply = encode_jsonrpc_result(
                &RpcId::Int(505),
                serde_json::to_value(RequestPermissionResponse::cancelled()).expect("encode"),
            )
            .expect("jsonrpc result");
            worker_control
                .write_raw_line(&reply)
                .expect("write cancelled permission response");
        });

        dispatch_turn_cancel(&control, "acp-s1", &pending, "user_requested", true)
            .expect("active cancel succeeds");
        worker.join().expect("worker joins");

        assert!(lock_or_recover(&pending).is_empty());
        assert!(control.is_cancel_requested());
        assert!(control.cancel_deadline().is_some());

        let frames = parse_lines(&buf);
        assert_eq!(frames.len(), 2, "got {frames:?}");
        assert_eq!(frames[0]["method"], ACP_METHOD_SESSION_CANCEL);
        assert_eq!(frames[0]["params"]["sessionId"], "acp-s1");
        assert_eq!(frames[1]["id"], 505);
        assert_eq!(frames[1]["result"]["outcome"]["outcome"], "cancelled");
    }

    #[test]
    fn dispatch_turn_cancel_drains_interactions_on_error_and_idle_session() {
        // Error path (EC1): request_cancel fails, yet pending interactions are still drained.
        let err_control = AcpControlHandle::new_for_test(
            Some(Box::new(ErrWriter)),
            false,
            Duration::from_millis(200),
        );
        let err_pending: Arc<Mutex<PendingInteractionMap>> = Arc::new(Mutex::new(BTreeMap::new()));
        let (tx, rx) = mpsc::sync_channel(1);
        lock_or_recover(&err_pending).insert("iid-err".into(), tx);

        let err = dispatch_turn_cancel(&err_control, "acp-err", &err_pending, "timeout", true)
            .expect_err("write failure propagates Err");
        assert!(err.contains("write to ACP subprocess stdin"), "{err}");
        assert!(lock_or_recover(&err_pending).is_empty());
        assert_eq!(
            rx.try_recv().expect("interaction drained on Err").verdict,
            InteractionVerdict::Cancel
        );
        assert!(err_control.is_cancel_requested());
        assert!(err_control.cancel_deadline().is_some());

        // Idle session (EC2): drains pending interactions without sending session/cancel.
        let idle_buf = Arc::new(Mutex::new(Vec::new()));
        let idle_control = AcpControlHandle::new_for_test(
            Some(Box::new(SharedWriter(Arc::clone(&idle_buf)))),
            false,
            Duration::from_millis(200),
        );
        let idle_pending: Arc<Mutex<PendingInteractionMap>> = Arc::new(Mutex::new(BTreeMap::new()));
        let (idle_tx, idle_rx) = mpsc::sync_channel(1);
        lock_or_recover(&idle_pending).insert("iid-idle".into(), idle_tx);

        dispatch_turn_cancel(
            &idle_control,
            "acp-idle",
            &idle_pending,
            "user_requested",
            false,
        )
        .expect("idle cancel succeeds");
        assert!(lock_or_recover(&idle_pending).is_empty());
        assert_eq!(
            idle_rx.try_recv().expect("idle interaction drained").verdict,
            InteractionVerdict::Cancel
        );
        assert!(!idle_control.is_cancel_requested());
        assert!(idle_control.cancel_deadline().is_none());
        assert!(lock_or_recover(&idle_buf).is_empty());
    }

    #[test]
    fn classify_prompt_response_distinguishes_cancel_race_from_normal_and_timeout_turns() {
        // Normal completion, user deny, and interaction timeout do not set cancel_requested.
        assert_eq!(
            classify_prompt_response(AcpStopReason::EndTurn, false),
            (TurnCompletionStatus::Completed, "end_turn".to_string(), true)
        );
        // PromptResponse racing with cancel_turn yields Interrupted and skips quota RPC.
        assert_eq!(
            classify_prompt_response(AcpStopReason::EndTurn, true),
            (
                TurnCompletionStatus::Interrupted,
                "cancelled".to_string(),
                false
            )
        );
        // Server-reported Cancelled stop reason also yields Interrupted and skips quota RPC.
        assert_eq!(
            classify_prompt_response(AcpStopReason::Cancelled, false),
            (
                TurnCompletionStatus::Interrupted,
                "cancelled".to_string(),
                false
            )
        );
        assert_eq!(
            classify_prompt_response(AcpStopReason::Cancelled, true),
            (
                TurnCompletionStatus::Interrupted,
                "cancelled".to_string(),
                false
            )
        );
    }
}

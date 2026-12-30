//! `impromptu_slack` (`packages/slack`): opt-in, 100% OSS Slack AI App and bot
//! integration bridging Slack's AI Agent/Assistant panel, DMs, and channel
//! `@mention` threads bidirectionally with an Impromptu Store.

pub mod bridge;
pub mod client;
pub mod config;
pub mod events;
pub mod mrkdwn;
pub mod socket;
pub mod webhook;

pub use bridge::{
    BridgeNotification, DeliveredReply, EDGE_REPLIES_TO, IgnoreReason, InboundCallerMode,
    InboundOutcome, KIND_SLACK_SYNC_STATE, SLACK_STATE_NODE_PREFIX, SLACK_STATE_PRINCIPAL,
    SOURCE_SLACK, SlackBridge, SlackThreadLink, TAG_SOURCE_SLACK, inbound_message_node_id,
    register_slack_graph_schemas, render_outbound_chunks,
};
pub use client::{AuthIdentity, PostedMessage, SlackApiError, SlackClient};
pub use config::{
    APP_TOKEN_PREFIX, BOT_TOKEN_PREFIX, DEFAULT_API_BASE, DEFAULT_EVENTS_BIND_ADDR,
    DEFAULT_EVENTS_PATH, DEFAULT_MAX_MESSAGE_CHARS, DEFAULT_STORE_CHANNEL, DEFAULT_TARGET_AGENT,
    DEFAULT_THINKING_STATUS, ENV_SLACK_APP_TOKEN, ENV_SLACK_BOT_TOKEN, ENV_SLACK_SIGNING_SECRET,
    SlackConfig, SlackCredentials, SlackTransport, SuggestedPrompt, default_suggested_prompts,
    is_valid_slack_id, redact_slack_text, validate_api_base, validate_ws_url,
};
pub use events::{
    AssistantThreadContext, AssistantThreadInfo, DedupCache, EventCallback, EventsApiPayload,
    MessageEvent, SlackEvent, SlackThreadKey, SocketEnvelope, SocketEnvelopeKind,
    derive_thread_title, message_dedup_key, strip_bot_mention,
};
pub use mrkdwn::{chunk_mrkdwn, escape_mrkdwn, markdown_to_mrkdwn};
pub use socket::{compute_backoff, run_socket_mode};
pub use webhook::{
    ClockFn, EventHandler, EventsWebhookState, HEADER_SLACK_SIGNATURE, HEADER_SLACK_TIMESTAMP,
    MAX_TIMESTAMP_SKEW_SECS, MAX_WEBHOOK_BODY_BYTES, SignatureError, compute_slack_signature,
    events_router, serve_events_api, verify_slack_signature,
};

use impromptu_core::plugin::{
    CORE_PLUGIN_RPC_VERSION, Capability, ConfigReloadParams, ConfigReloadResult, HelloParams,
    PluginBuilder, PluginPeerSlot,
};
use impromptu_core::redact::ScopedSecretEnv;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    BridgeStoreBackend, Caller, PERMISSION_DENIED_PREFIX, PluginStoreHost, STORE_SOCKET_ENV,
    StoreBackend, StoreTarget, is_noop_target, redact_uri_passwords_in_text,
};
use impromptu_core::{Context, Plugin, lock_or_recover};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub const PLUGIN_NAME: &str = "slack";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const SLACK_BIN_NAME: &str = "impromptu-slack";
pub const SLACK_PLUGIN_TOML: &str = include_str!("../plugin.toml");
pub const SLACK_MANIFEST_YAML: &str = include_str!("../manifest.yaml");

pub const METHOD_SLACK_AUTH_TEST: &str = "slack/auth_test";
pub const METHOD_SLACK_VERIFY_APP_TOKEN: &str = "slack/verify_app_token";
pub const METHOD_SLACK_STATUS: &str = "slack/status";
pub const METHOD_SLACK_MANIFEST: &str = "slack/manifest";
pub const METHOD_SLACK_SEND: &str = "slack/send";

pub const EVENT_SLACK_CONNECTED: &str = "slack.connected";
pub const EVENT_SLACK_DISCONNECTED: &str = "slack.disconnected";
pub const EVENT_SLACK_MESSAGE_INBOUND: &str = "slack.message.inbound";
pub const EVENT_SLACK_MESSAGE_OUTBOUND: &str = "slack.message.outbound";

const STORE_BRIDGE_TIMEOUT: Duration = Duration::from_secs(30);
const NOTIFY_CHANNEL_CAP: usize = 128;

/// Empty request payload for zero-argument Slack RPC probes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct EmptyReq {}

/// Response returned by `slack/auth_test` (compatible with `[setup]` RPC probes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlackAuthTestResp {
    pub ok: bool,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<AuthIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Response returned by `slack/verify_app_token` (never includes the `wss://` ticket URL).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlackVerifyAppTokenResp {
    pub ok: bool,
    pub authenticated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

/// Response returned by `slack/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlackStatusResp {
    pub transport: SlackTransport,
    pub target_agent: String,
    pub store_channel: String,
    pub has_bot_token: bool,
    pub has_app_token: bool,
    pub has_signing_secret: bool,
    pub credentials_ready: bool,
    pub connected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<AuthIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Response returned by `slack/manifest`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlackManifestResp {
    pub format: String,
    pub manifest: String,
}

/// Request payload for `slack/send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SlackSendReq {
    pub channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<String>,
    pub text: String,
}

/// Response returned by `slack/send`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SlackSendResp {
    pub channel: String,
    pub ts: Vec<String>,
}

/// Bare-noun `core::Plugin` handle for `packages/slack`.
#[derive(Debug, Clone, Default)]
pub struct Slack {
    config: SlackConfig,
    credentials: SlackCredentials,
}

impl Slack {
    pub fn new(config: SlackConfig, credentials: SlackCredentials) -> Result<Self, String> {
        config.validate()?;
        Ok(Self {
            config,
            credentials,
        })
    }

    pub fn config(&self) -> &SlackConfig {
        &self.config
    }

    pub fn plugin_builder(&self) -> PluginBuilder {
        build_plugin_from_slot(SlackSlot::with_config(
            self.config.clone(),
            self.credentials.clone(),
        ))
    }
}

impl Plugin for Slack {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, _ctx: &mut Context) -> Result<(), String> {
        self.config.validate()
    }
}

#[derive(Clone, Default)]
struct SlotState {
    config: SlackConfig,
    credentials: SlackCredentials,
    env: BTreeMap<String, String>,
    cfg_path: Option<PathBuf>,
    target: Option<StoreTarget>,
    target_is_noop: bool,
    bridge_can_read: bool,
    bridge_can_write: bool,
    connected_transports: BTreeSet<String>,
    identity: Option<AuthIdentity>,
    last_error: Option<String>,
    active_bridge: Option<Arc<SlackBridge>>,
}

#[derive(Clone, Default)]
struct SlackSlot {
    inner: Arc<Mutex<SlotState>>,
    store_host: Option<Arc<dyn PluginStoreHost>>,
    store_socket: Option<PathBuf>,
    peer_slot: Option<PluginPeerSlot>,
}

impl SlackSlot {
    fn with_config(config: SlackConfig, credentials: SlackCredentials) -> Self {
        let state = SlotState {
            config,
            credentials,
            ..SlotState::default()
        };
        Self {
            inner: Arc::new(Mutex::new(state)),
            ..Self::default()
        }
    }

    fn with_env_and_secrets(
        env: &BTreeMap<String, String>,
        scoped_secrets: &[ScopedSecretEnv],
    ) -> Self {
        let credentials = SlackCredentials::from_scoped_and_env(scoped_secrets, env);
        let mut scrubbed_env = env.clone();
        for key in [
            ENV_SLACK_BOT_TOKEN,
            ENV_SLACK_APP_TOKEN,
            ENV_SLACK_SIGNING_SECRET,
        ] {
            scrubbed_env.remove(key);
        }
        let store_socket = scrubbed_env
            .get(STORE_SOCKET_ENV)
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let state = SlotState {
            credentials,
            env: scrubbed_env,
            ..SlotState::default()
        };
        Self {
            inner: Arc::new(Mutex::new(state)),
            store_socket,
            ..Self::default()
        }
    }

    fn env_var(&self, key: &str) -> Option<String> {
        let g = lock_or_recover(&self.inner);
        g.env
            .get(key)
            .filter(|s| !s.trim().is_empty())
            .cloned()
            .or_else(|| std::env::var(key).ok().filter(|s| !s.trim().is_empty()))
    }

    fn configure_from_hello(&self, params: &HelloParams) -> Result<(), String> {
        let cfg_path = params
            .host
            .config_path
            .clone()
            .or_else(|| self.env_var("IMP_CONFIG_PATH").map(PathBuf::from));
        let raw_cfg = params
            .group_configs
            .get(PLUGIN_NAME)
            .map(|g| &g.config)
            .filter(|v| config::has_non_policy_config(v))
            .unwrap_or(&params.config);
        let cfg = SlackConfig::load_merged(cfg_path.as_deref(), Some(raw_cfg))?;

        let raw_target = params
            .host
            .store_target
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| self.env_var("IMP_STORE_TARGET"))
            .or_else(|| self.env_var("IMP_STORE_PATH"));
        let target_is_noop = raw_target.as_deref().is_some_and(is_noop_target);
        let target = raw_target.as_deref().map(StoreTarget::parse).transpose()?;
        let bridge_can_read = params
            .granted
            .iter()
            .any(|c| c == Capability::GraphRead.as_str());
        let bridge_can_write = params
            .granted
            .iter()
            .any(|c| c == Capability::GraphWrite.as_str());

        let mut g = lock_or_recover(&self.inner);
        g.config = cfg;
        g.cfg_path = cfg_path;
        g.target = target;
        g.target_is_noop = target_is_noop;
        g.bridge_can_read = bridge_can_read;
        g.bridge_can_write = bridge_can_write;
        Ok(())
    }

    fn reload_config(&self, config: &Value, group_cfg: Option<&Value>) -> Result<(), String> {
        let raw = group_cfg
            .filter(|v| config::has_non_policy_config(v))
            .unwrap_or(config);
        let (cfg_path, active) = {
            let g = lock_or_recover(&self.inner);
            (g.cfg_path.clone(), g.active_bridge.clone())
        };
        let next = SlackConfig::load_merged(cfg_path.as_deref(), Some(raw))?;
        if let Some(bridge) = active {
            bridge.update_config(next.clone())?;
        }
        lock_or_recover(&self.inner).config = next;
        Ok(())
    }

    fn can_run_background(&self) -> bool {
        let g = lock_or_recover(&self.inner);
        g.target.is_some()
            && !g.target_is_noop
            && g.credentials
                .validate_for_transport(g.config.transport)
                .is_ok()
    }

    fn build_client(&self) -> Result<(SlackConfig, SlackClient), String> {
        let (cfg, creds) = {
            let g = lock_or_recover(&self.inner);
            (g.config.clone(), g.credentials.clone())
        };
        let client = SlackClient::new(
            &cfg.api_base,
            creds,
            Duration::from_secs(cfg.request_timeout_secs),
        )?;
        Ok((cfg, client))
    }

    fn set_error(&self, err: &str) {
        lock_or_recover(&self.inner).last_error = Some(redact_slack_text(err));
    }

    fn status(&self) -> SlackStatusResp {
        let g = lock_or_recover(&self.inner);
        let cred_check = g.credentials.validate_for_transport(g.config.transport);
        let last_error = g
            .active_bridge
            .as_ref()
            .and_then(|b| b.last_error())
            .or_else(|| g.last_error.clone())
            .or_else(|| cred_check.as_ref().err().cloned());
        SlackStatusResp {
            transport: g.config.transport,
            target_agent: g.config.target_agent.clone(),
            store_channel: g.config.store_channel.clone(),
            has_bot_token: g.credentials.has_bot_token(),
            has_app_token: g.credentials.has_app_token(),
            has_signing_secret: g.credentials.has_signing_secret(),
            credentials_ready: cred_check.is_ok(),
            connected: !g.connected_transports.is_empty(),
            identity: g.identity.clone(),
            last_error,
        }
    }

    async fn open_store(&self) -> Result<(Arc<dyn StoreBackend>, InboundCallerMode), String> {
        let (target, target_is_noop, cfg_path, can_read, can_write) = {
            let g = lock_or_recover(&self.inner);
            (
                g.target.clone(),
                g.target_is_noop,
                g.cfg_path.clone(),
                g.bridge_can_read,
                g.bridge_can_write,
            )
        };
        let target = target.ok_or_else(|| "slack bridge has no configured Store target".to_string())?;
        if target_is_noop {
            return Err("slack bridge cannot run against a noop Store target".to_string());
        }
        if !can_read {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}slack Store bridge requires capability '{}'",
                Capability::GraphRead.as_str()
            ));
        }
        if !can_write {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}slack Store bridge requires capability '{}'",
                Capability::GraphWrite.as_str()
            ));
        }
        if let Some(ref host) = self.store_host {
            let host = Arc::clone(host);
            let socket = self.store_socket.clone();
            let store = tokio::task::spawn_blocking(move || {
                host.open_from_config_with_socket(&target, cfg_path.as_deref(), socket.as_deref())
            })
            .await
            .map_err(|e| format!("slack store open task failed: {e}"))?
            .map_err(|e| format!("slack store open: {}", redact_uri_passwords_in_text(&e)))?;
            return Ok((store, InboundCallerMode::HumanPerUser));
        }
        let peer_slot = self
            .peer_slot
            .clone()
            .ok_or_else(|| "slack Store bridge peer unavailable".to_string())?;
        let handle = tokio::runtime::Handle::try_current()
            .map_err(|e| format!("slack Store bridge runtime unavailable: {e}"))?;
        let store = build_bridge_store_backend(peer_slot, handle);
        let caller = Caller::from_external(SLACK_STATE_PRINCIPAL)?;
        Ok((store, InboundCallerMode::Fixed(caller)))
    }
}

fn build_bridge_store_backend(
    slot: PluginPeerSlot,
    handle: tokio::runtime::Handle,
) -> Arc<dyn StoreBackend> {
    Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            let slot = slot.clone();
            let method = method.to_string();
            let cancel = slot.stop.clone();
            handle.block_on(async move {
                let peer = tokio::time::timeout(STORE_BRIDGE_TIMEOUT, slot.wait())
                    .await
                    .map_err(|_| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "timed out waiting for Store bridge peer",
                        )
                    })?
                    .ok_or_else(|| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            "Store bridge peer unavailable",
                        )
                    })?
                    .clone();
                peer.call(&method, params, Some(STORE_BRIDGE_TIMEOUT), Some(cancel))
                    .await
                    .map_err(normalize_bridge_rpc_error)
            })
        },
    )))
}

/// Ensures `RpcErrorCode::Forbidden` carries [`PERMISSION_DENIED_PREFIX`] so
/// `BridgeStoreBackend::read` (which preserves only `RpcError::message`) lets
/// outbound scans distinguish forbidden reads from transient Store failures.
pub fn normalize_bridge_rpc_error(mut err: RpcError) -> RpcError {
    if err.code == RpcErrorCode::Forbidden.code()
        && !err
            .message
            .to_ascii_lowercase()
            .contains(PERMISSION_DENIED_PREFIX)
    {
        err.message = format!("{PERMISSION_DENIED_PREFIX}{}", err.message);
    }
    err
}

fn slack_rpc_err(msg: String) -> RpcError {
    let safe = redact_slack_text(&msg);
    if safe.starts_with(PERMISSION_DENIED_PREFIX) {
        RpcError::new(RpcErrorCode::Forbidden, safe)
    } else {
        RpcError::new(RpcErrorCode::InternalError, safe)
    }
}

fn build_plugin_from_slot(mut slot: SlackSlot) -> PluginBuilder {
    let peer_slot = PluginPeerSlot::default();
    slot.peer_slot = Some(peer_slot.clone());

    let slot_hello = slot.clone();
    let slot_reload = slot.clone();
    let slot_auth = slot.clone();
    let slot_app = slot.clone();
    let slot_status = slot.clone();
    let slot_send = slot.clone();
    let slot_src = slot.clone();
    let initial_bg = slot.can_run_background();

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(peer_slot)
        .config::<SlackConfig>()
        .has_background_source(initial_bg)
        .on_hello(move |params, reply, _| {
            slot_hello
                .configure_from_hello(&params)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, redact_slack_text(&e)))?;
            reply.has_background_source = slot_hello.can_run_background();
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let slot_reload = slot_reload.clone();
            async move {
                let group_cfg = params.group_configs.get(PLUGIN_NAME).map(|g| &g.config);
                slot_reload
                    .reload_config(&params.config, group_cfg)
                    .map_err(|e| {
                        RpcError::new(RpcErrorCode::InvalidParams, redact_slack_text(&e))
                    })?;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups: vec![PLUGIN_NAME.to_string()],
                    tools: Vec::new(),
                    events: Vec::new(),
                })
            }
        })
        .rpc_method(METHOD_SLACK_AUTH_TEST, move |_req: EmptyReq| {
            let slot = slot_auth.clone();
            async move { Ok(run_auth_test_rpc(&slot).await) }
        })
        .rpc_method(METHOD_SLACK_VERIFY_APP_TOKEN, move |_req: EmptyReq| {
            let slot = slot_app.clone();
            async move { Ok(run_verify_app_token_rpc(&slot).await) }
        })
        .rpc_method(METHOD_SLACK_STATUS, move |_req: EmptyReq| {
            let slot = slot_status.clone();
            async move { Ok(slot.status()) }
        })
        .rpc_method(METHOD_SLACK_MANIFEST, move |_req: EmptyReq| async move {
            Ok(SlackManifestResp {
                format: "yaml".to_string(),
                manifest: SLACK_MANIFEST_YAML.to_string(),
            })
        })
        .rpc_method(METHOD_SLACK_SEND, move |req: SlackSendReq| {
            let slot = slot_send.clone();
            async move { run_send_rpc(&slot, req).await }
        })
        .source(move |_host, emitter, stop| {
            let slot = slot_src.clone();
            async move {
                run_bridge_source(slot, emitter, stop).await;
            }
        })
}

async fn run_auth_test_rpc(slot: &SlackSlot) -> SlackAuthTestResp {
    let (_, client) = match slot.build_client() {
        Ok(pair) => pair,
        Err(err) => {
            return SlackAuthTestResp {
                ok: false,
                authenticated: false,
                identity: None,
                detail: Some(redact_slack_text(&err)),
                remediation: Some("Check [plugins.slack].api_base and retry.".to_string()),
            };
        }
    };
    match client.auth_test().await {
        Ok(identity) => {
            lock_or_recover(&slot.inner).identity = Some(identity.clone());
            let detail = format!(
                "Authenticated as {} in workspace {}",
                identity.user_id, identity.team_id
            );
            SlackAuthTestResp {
                ok: true,
                authenticated: true,
                identity: Some(identity),
                detail: Some(detail),
                remediation: None,
            }
        }
        Err(err) => SlackAuthTestResp {
            ok: false,
            authenticated: false,
            identity: None,
            detail: Some(err.to_string()),
            remediation: Some(format!(
                "Save a valid xoxb- bot token via `imp secret set {ENV_SLACK_BOT_TOKEN} --pkg slack` and retry."
            )),
        },
    }
}

async fn run_verify_app_token_rpc(slot: &SlackSlot) -> SlackVerifyAppTokenResp {
    let (_, client) = match slot.build_client() {
        Ok(pair) => pair,
        Err(err) => {
            return SlackVerifyAppTokenResp {
                ok: false,
                authenticated: false,
                detail: Some(redact_slack_text(&err)),
                remediation: Some("Check [plugins.slack].api_base and retry.".to_string()),
            };
        }
    };
    match client.open_socket_connection().await {
        Ok(_ws_url) => SlackVerifyAppTokenResp {
            ok: true,
            authenticated: true,
            detail: Some("Socket Mode app-level token verified via apps.connections.open.".into()),
            remediation: None,
        },
        Err(err) => SlackVerifyAppTokenResp {
            ok: false,
            authenticated: false,
            detail: Some(err.to_string()),
            remediation: Some(format!(
                "Save a valid xapp- token with connections:write via `imp secret set {ENV_SLACK_APP_TOKEN} --pkg slack`."
            )),
        },
    }
}

async fn run_send_rpc(slot: &SlackSlot, req: SlackSendReq) -> Result<SlackSendResp, RpcError> {
    let channel = req.channel.trim().to_string();
    if !is_valid_slack_id(&channel) {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            "invalid Slack channel ID",
        ));
    }
    let (cfg, client) = slot.build_client().map_err(slack_rpc_err)?;
    if !cfg.is_channel_allowed(&channel) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("channel '{channel}' is not in [plugins.slack].allowed_channels"),
        ));
    }
    let chunks = render_outbound_chunks(&req.text, cfg.max_message_chars);
    if chunks.is_empty() {
        return Err(RpcError::new(
            RpcErrorCode::InvalidParams,
            "message text must not be empty",
        ));
    }
    let thread_ts = req
        .thread_ts
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut ts_list = Vec::with_capacity(chunks.len());
    for chunk in &chunks {
        let posted = client
            .post_message(&channel, thread_ts, chunk)
            .await
            .map_err(|e| slack_rpc_err(e.to_string()))?;
        ts_list.push(posted.ts);
    }
    Ok(SlackSendResp {
        channel,
        ts: ts_list,
    })
}

async fn run_bridge_source(
    slot: SlackSlot,
    emitter: impromptu_core::plugin::PluginEmitter,
    stop: CancellationToken,
) {
    if !slot.can_run_background() {
        stop.cancelled().await;
        return;
    }
    let (cfg, client) = match slot.build_client() {
        Ok(pair) => pair,
        Err(err) => {
            slot.set_error(&err);
            stop.cancelled().await;
            return;
        }
    };
    let (store, caller_mode) = match slot.open_store().await {
        Ok(pair) => pair,
        Err(err) => {
            slot.set_error(&err);
            stop.cancelled().await;
            return;
        }
    };

    let (notify_tx, mut notify_rx) = mpsc::channel::<BridgeNotification>(NOTIFY_CHANNEL_CAP);
    let mut attempt: u32 = 0;
    let bridge = loop {
        if stop.is_cancelled() {
            return;
        }
        let auth_res = tokio::select! {
            _ = stop.cancelled() => return,
            res = client.auth_test() => res,
        };
        match auth_res {
            Ok(identity) => {
                match SlackBridge::new(
                    client.clone(),
                    Arc::clone(&store),
                    identity,
                    cfg.clone(),
                    caller_mode.clone(),
                ) {
                    Ok(b) => break Arc::new(b.with_notifier(notify_tx)),
                    Err(err) => {
                        slot.set_error(&err);
                        stop.cancelled().await;
                        return;
                    }
                }
            }
            Err(err) if err.is_auth_error() => {
                slot.set_error(&err.to_string());
                stop.cancelled().await;
                return;
            }
            Err(err) => {
                slot.set_error(&err.to_string());
                let delay = compute_backoff(attempt, cfg.reconnect_base_ms, cfg.reconnect_max_ms);
                attempt = attempt.saturating_add(1);
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    };

    if let Err(err) = bridge.ensure_cursor_initialized().await {
        slot.set_error(&err);
        stop.cancelled().await;
        return;
    }

    {
        let mut g = lock_or_recover(&slot.inner);
        g.identity = Some(bridge.identity().clone());
        g.active_bridge = Some(Arc::clone(&bridge));
        g.last_error = None;
    }

    let slot_ev = slot.clone();
    let stop_ev = stop.clone();
    let ev_task = tokio::spawn(async move {
        loop {
            let note = tokio::select! {
                _ = stop_ev.cancelled() => break,
                n = notify_rx.recv() => match n {
                    Some(n) => n,
                    None => break,
                },
            };
            match note {
                BridgeNotification::Connected {
                    transport,
                    team_id,
                    bot_user_id,
                } => {
                    lock_or_recover(&slot_ev.inner)
                        .connected_transports
                        .insert(transport.clone());
                    let _ = emitter
                        .emit_event(
                            EVENT_SLACK_CONNECTED,
                            json!({
                                "transport": transport,
                                "team_id": team_id,
                                "bot_user_id": bot_user_id,
                            }),
                        )
                        .await;
                }
                BridgeNotification::Disconnected { transport, reason } => {
                    lock_or_recover(&slot_ev.inner)
                        .connected_transports
                        .remove(&transport);
                    let _ = emitter
                        .emit_event(
                            EVENT_SLACK_DISCONNECTED,
                            json!({ "transport": transport, "reason": reason }),
                        )
                        .await;
                }
                BridgeNotification::Inbound {
                    node_id,
                    thread_id,
                    channel_id,
                    slack_thread_ts,
                } => {
                    let _ = emitter
                        .emit_event(
                            EVENT_SLACK_MESSAGE_INBOUND,
                            json!({
                                "node_id": node_id,
                                "thread_id": thread_id,
                                "channel_id": channel_id,
                                "slack_thread_ts": slack_thread_ts,
                            }),
                        )
                        .await;
                }
                BridgeNotification::Outbound {
                    node_id,
                    channel_id,
                    slack_thread_ts,
                    chunks,
                } => {
                    let _ = emitter
                        .emit_event(
                            EVENT_SLACK_MESSAGE_OUTBOUND,
                            json!({
                                "node_id": node_id,
                                "channel_id": channel_id,
                                "slack_thread_ts": slack_thread_ts,
                                "chunks": chunks,
                            }),
                        )
                        .await;
                }
            }
        }
    });

    let b_out = Arc::clone(&bridge);
    let stop_out = stop.clone();
    let out_task = tokio::spawn(async move {
        b_out.run_outbound_loop(stop_out).await;
    });

    let ws_task = cfg.transport.uses_socket_mode().then(|| {
        let b_ws = Arc::clone(&bridge);
        let stop_ws = stop.clone();
        let slot_ws = slot.clone();
        tokio::spawn(async move {
            if let Err(err) = run_socket_mode(b_ws, stop_ws).await {
                slot_ws.set_error(&err);
            }
        })
    });

    let http_task = cfg.transport.uses_events_api().then(|| {
        let b_http = Arc::clone(&bridge);
        let stop_http = stop.clone();
        let slot_http = slot.clone();
        tokio::spawn(async move {
            if let Err(err) = serve_events_api(b_http, stop_http).await {
                slot_http.set_error(&err);
            }
        })
    });

    stop.cancelled().await;
    let _ = out_task.await;
    if let Some(t) = ws_task {
        let _ = t.await;
    }
    if let Some(t) = http_task {
        let _ = t.await;
    }
    let _ = ev_task.await;

    let mut g = lock_or_recover(&slot.inner);
    g.connected_transports.clear();
    g.active_bridge = None;
}

/// Builds a default `core::rpc` [`PluginBuilder`] for `packages/slack`.
pub fn plugin_builder() -> PluginBuilder {
    build_plugin_from_slot(SlackSlot::default())
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let slot = SlackSlot::with_env_and_secrets(env, &[]);
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env_and_secrets<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    scoped_secrets: Vec<ScopedSecretEnv>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let slot = SlackSlot::with_env_and_secrets(env, &scoped_secrets);
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env_secrets_and_host<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    scoped_secrets: Vec<ScopedSecretEnv>,
    host: Arc<dyn PluginStoreHost>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let mut slot = SlackSlot::with_env_and_secrets(env, &scoped_secrets);
    slot.store_host = Some(host);
    build_plugin_from_slot(slot).serve_io(reader, writer).await
}

/// Runs the standalone out-of-process JSON-RPC stdio server (`impromptu-slack`).
pub async fn run_stdio_plugin() -> Result<(), String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    run_plugin_io_with_env(tokio::io::stdin(), tokio::io::stdout(), &env).await
}

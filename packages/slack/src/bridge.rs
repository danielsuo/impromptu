//! Bidirectional Slack ↔ Impromptu Store thread bridge.
//!
//! Persists thread mappings, reverse lookups, per-chunk outbound receipts, and
//! the monotonic outbound Store event cursor under plugin-prefixed `slack:*`
//! nodes (kind [`KIND_SLACK_SYNC_STATE`], owned by [`SLACK_STATE_PRINCIPAL`])
//! so both direct strict `GraphSchemaRegistry` Stores and the OOP
//! `BridgeStoreBackend` (which rejects `state:*` nodes) accept them, while the
//! `state` tag keeps `WakeRouter` ignoring internal bridge mutations.

use crate::client::{AuthIdentity, SlackClient};
use crate::config::{SlackConfig, redact_slack_text};
use crate::events::{
    AssistantThreadContext, AssistantThreadInfo, DedupCache, EventCallback, MessageEvent,
    SlackEvent, SlackThreadKey, derive_thread_title, message_dedup_key, strip_bot_mention,
};
use crate::mrkdwn::{chunk_mrkdwn, markdown_to_mrkdwn};
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    Caller, CommitError, CommitOp, GraphSchemaRegistry, Handle, Node, NodeKind, NodeSchema,
    PERMISSION_DENIED_PREFIX, Precondition, StoreBackend, StoreBackendExt, StoreEventKind,
    is_policy_node_id, node_visibility_markers, normalize_tags,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_util::sync::CancellationToken;

pub const SLACK_STATE_PRINCIPAL: &str = "agent:plugin.slack";
pub const SLACK_STATE_NODE_PREFIX: &str = "slack:";
pub const KIND_SLACK_SYNC_STATE: &str = "slack_sync_state";
pub const SOURCE_SLACK: &str = "slack";
pub const TAG_MESSAGE: &str = "message";
pub const TAG_POST: &str = "post";
pub const TAG_STATE: &str = "state";
pub const TAG_SLACK: &str = "slack";
pub const TAG_SOURCE_SLACK: &str = "source:slack";
pub const EDGE_REPLIES_TO: &str = "replies_to";
pub const STORE_EVENT_MESSAGE: &str = "message";

const STORE_POLL_BATCH: usize = 256;
const MAX_POLL_BATCHES_PER_TICK: usize = 16;
const MAX_THREAD_HOPS: usize = 16;
const MAX_PENDING_ACKS: usize = 16;
const CURSOR_STATE_KEY: &str = "cursor";

/// Idempotently registers `packages/slack`'s internal [`KIND_SLACK_SYNC_STATE`]
/// node schema for strict `GraphSchemaRegistry` Stores.
pub fn register_slack_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    let schema = NodeSchema::new(NodeKind::new(KIND_SLACK_SYNC_STATE)?);
    if reg
        .node_schema(KIND_SLACK_SYNC_STATE)
        .is_none_or(|cur| cur != &schema)
    {
        reg.register_node(schema)?;
    }
    Ok(())
}

/// Caller identity policy for inbound Slack messages committed to the Store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundCallerMode {
    /// Commit each Slack human message as `human:slack-<team>-<user>` so
    /// `AttentionCap` delivers immediately and standing agents reply in-thread.
    /// Used on direct / in-process `PluginStoreHost` Stores.
    HumanPerUser,
    /// Commit under a fixed caller (e.g. `agent:plugin.slack` over the OOP
    /// reverse-RPC `BridgeStoreBackend`, which forbids caller spoofing).
    Fixed(Caller),
}

/// Lifecycle notification emitted by the bridge for `plugin.toml` `emits`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeNotification {
    Connected {
        transport: String,
        team_id: String,
        bot_user_id: String,
    },
    Disconnected {
        transport: String,
        reason: String,
    },
    Inbound {
        node_id: String,
        thread_id: String,
        channel_id: String,
        slack_thread_ts: String,
    },
    Outbound {
        node_id: String,
        channel_id: String,
        slack_thread_ts: String,
        chunks: usize,
    },
}

/// Reason an inbound Slack event was cleanly skipped without committing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    DuplicateEvent,
    DuplicateMessage,
    BotOrSelf,
    Subtype,
    ExternalWorkspace,
    DisallowedChannel,
    DisallowedUser,
    UnlinkedChannelMessage,
    EmptyText,
    Malformed,
    UnsupportedEvent,
}

/// Result of processing a single Slack [`EventCallback`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboundOutcome {
    AssistantThreadStarted {
        channel_id: String,
        thread_ts: String,
        prompts_sent: usize,
    },
    AssistantContextUpdated {
        channel_id: String,
        thread_ts: String,
    },
    Ingested {
        node_id: String,
        store_thread_id: String,
        created_thread: bool,
    },
    Ignored(IgnoreReason),
}

/// Summary of one outbound Store message delivered to Slack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredReply {
    pub store_node_id: String,
    pub channel_id: String,
    pub thread_ts: String,
    pub slack_ts: Vec<String>,
}

/// Durable bidirectional mapping between a Slack thread and a Store thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackThreadLink {
    pub team_id: String,
    pub channel_id: String,
    pub thread_ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_thread_id: Option<String>,
    #[serde(default)]
    pub is_assistant_or_dm: bool,
    #[serde(default)]
    pub title_set: bool,
    #[serde(default)]
    pub status_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<AssistantThreadContext>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_ack_ts: Vec<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ReverseThreadLink {
    team_id: String,
    channel_id: String,
    thread_ts: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct OutboundReceipt {
    store_node_id: String,
    channel_id: String,
    thread_ts: String,
    #[serde(default)]
    slack_ts: Vec<String>,
    #[serde(default)]
    complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_error: Option<String>,
    updated_at_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct SyncCursor {
    last_seq: u64,
    updated_at_ms: i64,
}

struct PreparedInbound {
    key: SlackThreadKey,
    ts: String,
    user_id: String,
    event_id: Option<String>,
    text: String,
    is_dm: bool,
    is_app_mention: bool,
    cfg: SlackConfig,
}

enum CommitInboundResult {
    Unlinked,
    Duplicate,
    Committed {
        node_id: String,
        store_thread_id: String,
        created_thread: bool,
        is_assistant_or_dm: bool,
        was_title_set: bool,
    },
}

/// Core bidirectional Slack ↔ Store bridge.
pub struct SlackBridge {
    client: SlackClient,
    store: Arc<dyn StoreBackend>,
    identity: AuthIdentity,
    config: Mutex<SlackConfig>,
    caller_mode: InboundCallerMode,
    state_caller: Caller,
    emit_message_event: bool,
    event_dedup: Mutex<DedupCache>,
    msg_dedup: Mutex<DedupCache>,
    state_lock: AsyncMutex<()>,
    poll_lock: AsyncMutex<()>,
    last_error: Mutex<Option<String>>,
    notify_tx: Option<mpsc::Sender<BridgeNotification>>,
}

impl SlackBridge {
    /// Creates a bridge for an already-authenticated [`AuthIdentity`].
    pub fn new(
        client: SlackClient,
        store: Arc<dyn StoreBackend>,
        identity: AuthIdentity,
        config: SlackConfig,
        caller_mode: InboundCallerMode,
    ) -> Result<Self, String> {
        config.validate()?;
        let state_caller = Caller::from_external(SLACK_STATE_PRINCIPAL)?;
        let emit_message_event = matches!(caller_mode, InboundCallerMode::HumanPerUser);
        let cap = config.dedup_capacity;
        Ok(Self {
            client,
            store,
            identity,
            config: Mutex::new(config),
            caller_mode,
            state_caller,
            emit_message_event,
            event_dedup: Mutex::new(DedupCache::new(cap)),
            msg_dedup: Mutex::new(DedupCache::new(cap)),
            state_lock: AsyncMutex::new(()),
            poll_lock: AsyncMutex::new(()),
            last_error: Mutex::new(None),
            notify_tx: None,
        })
    }

    /// Resolves the bot's identity via `auth.test` and constructs a bridge.
    pub async fn connect(
        client: SlackClient,
        store: Arc<dyn StoreBackend>,
        config: SlackConfig,
        caller_mode: InboundCallerMode,
    ) -> Result<Self, String> {
        config.validate()?;
        let identity = client.auth_test().await.map_err(|e| e.to_string())?;
        Self::new(client, store, identity, config, caller_mode)
    }

    /// Attaches a bounded channel receiving lifecycle notifications.
    pub fn with_notifier(mut self, tx: mpsc::Sender<BridgeNotification>) -> Self {
        self.notify_tx = Some(tx);
        self
    }

    pub fn client(&self) -> &SlackClient {
        &self.client
    }

    pub fn identity(&self) -> &AuthIdentity {
        &self.identity
    }

    pub fn config(&self) -> SlackConfig {
        lock_or_recover(&self.config).clone()
    }

    /// Updates hot-reloadable configuration after validation.
    pub fn update_config(&self, next: SlackConfig) -> Result<(), String> {
        next.validate()?;
        *lock_or_recover(&self.config) = next;
        Ok(())
    }

    pub fn last_error(&self) -> Option<String> {
        lock_or_recover(&self.last_error).clone()
    }

    pub fn record_error(&self, err: &str) {
        *lock_or_recover(&self.last_error) = Some(redact_slack_text(err));
    }

    pub fn clear_error(&self) {
        *lock_or_recover(&self.last_error) = None;
    }

    pub fn notify(&self, event: BridgeNotification) {
        if let Some(ref tx) = self.notify_tx {
            let _ = tx.try_send(event);
        }
    }

    /// Seeds the durable outbound Store cursor to `head_seq` if no cursor node
    /// exists yet, avoiding scanning unrelated historical events on first boot.
    pub async fn ensure_cursor_initialized(&self) -> Result<u64, String> {
        let _guard = self.poll_lock.lock().await;
        let state_caller = self.state_caller.clone();
        run_store_blocking(&self.store, move |store| {
            if let Some(cur) = load_state::<SyncCursor>(store, CURSOR_STATE_KEY)? {
                return Ok(cur.last_seq);
            }
            let head = store.head_seq()?;
            let cur = SyncCursor {
                last_seq: head,
                updated_at_ms: store.now_ms(),
            };
            save_state(store, &state_caller, CURSOR_STATE_KEY, &cur)?;
            Ok(head)
        })
        .await
    }

    /// Looks up the persisted [`SlackThreadLink`] for `key`.
    pub async fn get_thread_link(
        &self,
        key: &SlackThreadKey,
    ) -> Result<Option<SlackThreadLink>, String> {
        let skey = thread_state_key(key);
        run_store_blocking(&self.store, move |store| {
            load_state::<SlackThreadLink>(store, &skey)
        })
        .await
    }

    /// Processes one Slack `event_callback` with bounded `event_id` dedup,
    /// loop prevention, access control, and durable Store persistence.
    pub async fn handle_event_callback(&self, cb: EventCallback) -> Result<InboundOutcome, String> {
        let event_id = cb
            .event_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(ref eid) = event_id {
            if !lock_or_recover(&self.event_dedup).insert(eid.clone()) {
                return Ok(InboundOutcome::Ignored(IgnoreReason::DuplicateEvent));
            }
        }

        let res = self.dispatch_event_callback(cb, event_id.clone()).await;
        if let Err(ref err) = res {
            // Release event_id on transient failure so Slack retries can succeed.
            if let Some(ref eid) = event_id {
                lock_or_recover(&self.event_dedup).remove(eid);
            }
            self.record_error(err);
        }
        res
    }

    async fn dispatch_event_callback(
        &self,
        cb: EventCallback,
        event_id: Option<String>,
    ) -> Result<InboundOutcome, String> {
        let cfg = self.config();
        let team_id = cb
            .team_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.identity.team_id)
            .to_string();
        if cfg.block_external_users && team_id != self.identity.team_id {
            return Ok(InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace));
        }
        let is_ext_shared = cb.is_ext_shared_channel == Some(true);

        match cb.event {
            SlackEvent::AssistantThreadStarted { assistant_thread } => {
                if cfg.block_external_users && is_ext_shared {
                    return Ok(InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace));
                }
                self.handle_assistant_thread(&cfg, &team_id, assistant_thread, true)
                    .await
            }
            SlackEvent::AssistantThreadContextChanged { assistant_thread } => {
                if cfg.block_external_users && is_ext_shared {
                    return Ok(InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace));
                }
                self.handle_assistant_thread(&cfg, &team_id, assistant_thread, false)
                    .await
            }
            SlackEvent::AppMention(msg) => {
                self.handle_message(cfg, team_id, event_id, *msg, true, is_ext_shared)
                    .await
            }
            SlackEvent::Message(msg) => {
                self.handle_message(cfg, team_id, event_id, *msg, false, is_ext_shared)
                    .await
            }
            SlackEvent::Other => Ok(InboundOutcome::Ignored(IgnoreReason::UnsupportedEvent)),
        }
    }

    async fn handle_assistant_thread(
        &self,
        cfg: &SlackConfig,
        team_id: &str,
        info: AssistantThreadInfo,
        started: bool,
    ) -> Result<InboundOutcome, String> {
        let channel_id = info.channel_id.trim().to_string();
        let thread_ts = info.thread_ts.trim().to_string();
        let user_id = info.user_id.trim().to_string();
        if channel_id.is_empty() || thread_ts.is_empty() || user_id.is_empty() {
            return Ok(InboundOutcome::Ignored(IgnoreReason::Malformed));
        }
        if user_id == self.identity.user_id {
            return Ok(InboundOutcome::Ignored(IgnoreReason::BotOrSelf));
        }
        if !cfg.is_channel_allowed(&channel_id) {
            return Ok(InboundOutcome::Ignored(IgnoreReason::DisallowedChannel));
        }
        if !cfg.is_user_allowed(&user_id) {
            return Ok(InboundOutcome::Ignored(IgnoreReason::DisallowedUser));
        }

        let key = SlackThreadKey::new(team_id, &channel_id, &thread_ts);
        let ctx = info.context.filter(|c| !c.is_empty());
        {
            let _guard = self.state_lock.lock().await;
            let state_caller = self.state_caller.clone();
            let key_c = key.clone();
            run_store_blocking(&self.store, move |store| {
                let skey = thread_state_key(&key_c);
                let now = store.now_ms();
                let mut link = load_state::<SlackThreadLink>(store, &skey)?.unwrap_or_else(|| {
                    SlackThreadLink {
                        team_id: key_c.team_id.clone(),
                        channel_id: key_c.channel_id.clone(),
                        thread_ts: key_c.thread_ts.clone(),
                        store_thread_id: None,
                        is_assistant_or_dm: true,
                        title_set: false,
                        status_active: false,
                        context: None,
                        pending_ack_ts: Vec::new(),
                        created_at_ms: now,
                        updated_at_ms: now,
                    }
                });
                link.is_assistant_or_dm = true;
                link.context = ctx;
                link.updated_at_ms = now;
                save_state(store, &state_caller, &skey, &link)
            })
            .await?;
        }

        if !started {
            return Ok(InboundOutcome::AssistantContextUpdated {
                channel_id,
                thread_ts,
            });
        }

        let prompts_sent = if cfg.suggested_prompts.is_empty() {
            0
        } else {
            self.client
                .set_suggested_prompts(
                    &channel_id,
                    &thread_ts,
                    Some(&cfg.suggested_prompts_title),
                    &cfg.suggested_prompts,
                )
                .await
                .map_err(|e| e.to_string())?;
            cfg.suggested_prompts.len()
        };
        Ok(InboundOutcome::AssistantThreadStarted {
            channel_id,
            thread_ts,
            prompts_sent,
        })
    }

    async fn handle_message(
        &self,
        cfg: SlackConfig,
        team_id: String,
        event_id: Option<String>,
        msg: MessageEvent,
        is_app_mention: bool,
        is_ext_shared_channel: bool,
    ) -> Result<InboundOutcome, String> {
        if msg.is_bot_or_self(&self.identity.user_id, self.identity.bot_id.as_deref()) {
            return Ok(InboundOutcome::Ignored(IgnoreReason::BotOrSelf));
        }
        if msg.is_ignored_subtype() {
            return Ok(InboundOutcome::Ignored(IgnoreReason::Subtype));
        }
        let Some(channel_id) = trimmed_opt(msg.channel.as_deref()) else {
            return Ok(InboundOutcome::Ignored(IgnoreReason::Malformed));
        };
        let Some(user_id) = trimmed_opt(msg.user.as_deref()) else {
            return Ok(InboundOutcome::Ignored(IgnoreReason::Malformed));
        };
        let Some(ts) = trimmed_opt(msg.ts.as_deref()) else {
            return Ok(InboundOutcome::Ignored(IgnoreReason::Malformed));
        };
        if cfg.block_external_users
            && msg.is_external_or_unverified_sender(&self.identity.team_id, is_ext_shared_channel)
        {
            return Ok(InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace));
        }
        if !cfg.is_channel_allowed(&channel_id) {
            return Ok(InboundOutcome::Ignored(IgnoreReason::DisallowedChannel));
        }
        if !cfg.is_user_allowed(&user_id) {
            return Ok(InboundOutcome::Ignored(IgnoreReason::DisallowedUser));
        }

        let is_dm = msg.is_direct_message();
        let explicit_thread_ts = trimmed_opt(msg.thread_ts.as_deref());
        if !is_app_mention && !is_dm && explicit_thread_ts.is_none() {
            // Top-level non-mention channel message: do not touch msg_dedup so a
            // paired `app_mention` carrying the same `ts` is still ingested.
            return Ok(InboundOutcome::Ignored(IgnoreReason::UnlinkedChannelMessage));
        }

        let raw_text = msg.text.as_deref().unwrap_or("");
        let clean_text = strip_bot_mention(raw_text, &self.identity.user_id);
        if clean_text.is_empty() {
            return Ok(InboundOutcome::Ignored(IgnoreReason::EmptyText));
        }

        let thread_ts = explicit_thread_ts.unwrap_or_else(|| ts.clone());
        let key = SlackThreadKey::new(team_id.clone(), channel_id.clone(), thread_ts.clone());
        let msg_key = message_dedup_key(&team_id, &channel_id, &ts);

        let committed = {
            let _guard = self.state_lock.lock().await;
            // Check unlinked channel replies BEFORE inserting into `msg_dedup` so
            // an unlinked `message.channels` arriving ahead of `app_mention` in
            // the same thread never poisons the shared `(team, channel, ts)` key.
            if !is_app_mention && !is_dm {
                let skey = thread_state_key(&key);
                let is_linked = run_store_blocking(&self.store, move |store| {
                    Ok(load_state::<SlackThreadLink>(store, &skey)?
                        .is_some_and(|l| l.store_thread_id.is_some()))
                })
                .await?;
                if !is_linked {
                    return Ok(InboundOutcome::Ignored(IgnoreReason::UnlinkedChannelMessage));
                }
            }

            if !lock_or_recover(&self.msg_dedup).insert(msg_key.clone()) {
                return Ok(InboundOutcome::Ignored(IgnoreReason::DuplicateMessage));
            }

            let prepared = PreparedInbound {
                key: key.clone(),
                ts: ts.clone(),
                user_id,
                event_id,
                text: clean_text.clone(),
                is_dm,
                is_app_mention,
                cfg: cfg.clone(),
            };
            let caller_mode = self.caller_mode.clone();
            let state_caller = self.state_caller.clone();
            let emit_msg_ev = self.emit_message_event;
            let res = run_store_blocking(&self.store, move |store| {
                commit_inbound_message(store, prepared, &caller_mode, &state_caller, emit_msg_ev)
            })
            .await;
            match res {
                Ok(CommitInboundResult::Unlinked) => {
                    lock_or_recover(&self.msg_dedup).remove(&msg_key);
                    return Ok(InboundOutcome::Ignored(IgnoreReason::UnlinkedChannelMessage));
                }
                Ok(CommitInboundResult::Duplicate) => {
                    return Ok(InboundOutcome::Ignored(IgnoreReason::DuplicateMessage));
                }
                Ok(CommitInboundResult::Committed {
                    node_id,
                    store_thread_id,
                    created_thread,
                    is_assistant_or_dm,
                    was_title_set,
                }) => (
                    node_id,
                    store_thread_id,
                    created_thread,
                    is_assistant_or_dm,
                    was_title_set,
                ),
                Err(err) => {
                    lock_or_recover(&self.msg_dedup).remove(&msg_key);
                    return Err(err);
                }
            }
        };

        let (node_id, store_thread_id, created_thread, is_assistant_or_dm, was_title_set) =
            committed;
        self.apply_inbound_feedback(
            &cfg,
            &key,
            &ts,
            &clean_text,
            is_assistant_or_dm,
            was_title_set,
        )
        .await;

        self.notify(BridgeNotification::Inbound {
            node_id: node_id.clone(),
            thread_id: store_thread_id.clone(),
            channel_id,
            slack_thread_ts: thread_ts,
        });

        Ok(InboundOutcome::Ingested {
            node_id,
            store_thread_id,
            created_thread,
        })
    }

    async fn apply_inbound_feedback(
        &self,
        cfg: &SlackConfig,
        key: &SlackThreadKey,
        ts: &str,
        text: &str,
        is_assistant_or_dm: bool,
        was_title_set: bool,
    ) {
        let mut set_status_ok = false;
        let mut set_title_ok = false;
        let mut added_ack: Option<String> = None;

        if is_assistant_or_dm {
            let status = cfg.thinking_status.trim();
            if !status.is_empty() {
                match self
                    .client
                    .set_assistant_status(&key.channel_id, &key.thread_ts, status)
                    .await
                {
                    Ok(()) => set_status_ok = true,
                    Err(err) => self.record_error(&err.to_string()),
                }
            }
            if cfg.auto_title && !was_title_set {
                if let Some(title) = derive_thread_title(text) {
                    match self
                        .client
                        .set_assistant_title(&key.channel_id, &key.thread_ts, &title)
                        .await
                    {
                        Ok(()) => set_title_ok = true,
                        Err(err) => self.record_error(&err.to_string()),
                    }
                }
            }
        } else if !cfg.ack_reaction.is_empty() {
            match self
                .client
                .add_reaction(&key.channel_id, ts, &cfg.ack_reaction)
                .await
            {
                Ok(()) => added_ack = Some(ts.to_string()),
                Err(err) => self.record_error(&err.to_string()),
            }
        }

        if !set_status_ok && !set_title_ok && added_ack.is_none() {
            return;
        }
        let _guard = self.state_lock.lock().await;
        let state_caller = self.state_caller.clone();
        let skey = thread_state_key(key);
        let res = run_store_blocking(&self.store, move |store| {
            let Some(mut link) = load_state::<SlackThreadLink>(store, &skey)? else {
                return Ok(());
            };
            if set_status_ok {
                link.status_active = true;
            }
            if set_title_ok {
                link.title_set = true;
            }
            if let Some(ack_ts) = added_ack {
                if !link.pending_ack_ts.contains(&ack_ts) {
                    if link.pending_ack_ts.len() >= MAX_PENDING_ACKS {
                        link.pending_ack_ts.remove(0);
                    }
                    link.pending_ack_ts.push(ack_ts);
                }
            }
            link.updated_at_ms = store.now_ms();
            save_state(store, &state_caller, &skey, &link)
        })
        .await;
        if let Err(err) = res {
            self.record_error(&err);
        }
    }

    /// Scans new Store events once and relays replies in linked threads back to
    /// Slack, clearing active assistant status and pending ack reactions.
    ///
    /// On a Slack delivery error, the cursor is persisted up to the last
    /// successfully processed event (and any already-sent chunks are recorded in
    /// the node's receipt) so the next poll retries without duplicating chunks.
    pub async fn poll_store_once(&self) -> Result<Vec<DeliveredReply>, String> {
        let _poll_guard = self.poll_lock.lock().await;
        let mut cursor = run_store_blocking(&self.store, |store| {
            Ok(load_state::<SyncCursor>(store, CURSOR_STATE_KEY)?
                .map_or(0, |c| c.last_seq))
        })
        .await?;
        let start_cursor = cursor;
        let mut cursor_dirty = false;
        let cursor_node_id = slack_state_node_id(CURSOR_STATE_KEY);
        let mut delivered = Vec::new();
        let cfg = self.config();

        for _ in 0..MAX_POLL_BATCHES_PER_TICK {
            let since = cursor;
            let batch = run_store_blocking(&self.store, move |store| {
                store.events_since(since, Some(STORE_POLL_BATCH))
            })
            .await?;
            if batch.is_empty() {
                break;
            }
            let full = batch.len() >= STORE_POLL_BATCH;
            for ev in batch {
                if ev.kind == StoreEventKind::NodePut.as_str() && !is_internal_node_id(&ev.target) {
                    let target = ev.target.clone();
                    match self.maybe_deliver_node(&cfg, &target).await {
                        Ok(Some(rep)) => delivered.push(rep),
                        Ok(None) => {}
                        Err(err) => {
                            if cursor_dirty && cursor > start_cursor {
                                let _ = self.persist_cursor(cursor).await;
                            }
                            self.record_error(&err);
                            return Err(err);
                        }
                    }
                }
                // Never persist the cursor solely in response to our own cursor
                // write, avoiding a 1-event-per-poll Store write loop.
                if ev.target != cursor_node_id {
                    cursor_dirty = true;
                }
                if ev.seq > cursor {
                    cursor = ev.seq;
                }
            }
            if !full {
                break;
            }
        }

        if cursor_dirty && cursor > start_cursor {
            self.persist_cursor(cursor).await?;
        }
        Ok(delivered)
    }

    async fn persist_cursor(&self, last_seq: u64) -> Result<(), String> {
        let state_caller = self.state_caller.clone();
        run_store_blocking(&self.store, move |store| {
            let cur = SyncCursor {
                last_seq,
                updated_at_ms: store.now_ms(),
            };
            save_state(store, &state_caller, CURSOR_STATE_KEY, &cur)
        })
        .await
    }

    async fn maybe_deliver_node(
        &self,
        cfg: &SlackConfig,
        node_id: &str,
    ) -> Result<Option<DeliveredReply>, String> {
        let nid = node_id.to_string();
        let candidate = run_store_blocking(&self.store, move |store| {
            let node = match store.node_get(&nid) {
                Ok(Some(node)) => node,
                Ok(None) => return Ok(None),
                Err(err) if is_permission_denied_read(&err) => return Ok(None),
                Err(err) => return Err(err),
            };
            if !is_relayable_store_message(&node) {
                return Ok(None);
            }
            let Some(raw_text) = extract_message_text(&node) else {
                return Ok(None);
            };
            let Some(root_id) = resolve_thread_root(store, &node)? else {
                return Ok(None);
            };
            if root_id == node.id {
                return Ok(None);
            }
            let Some(rev) = load_state::<ReverseThreadLink>(store, &reverse_state_key(&root_id))?
            else {
                return Ok(None);
            };
            let key = SlackThreadKey::new(rev.team_id, rev.channel_id, rev.thread_ts);
            let Some(link) = load_state::<SlackThreadLink>(store, &thread_state_key(&key))? else {
                return Ok(None);
            };
            let receipt = load_state::<OutboundReceipt>(store, &sent_state_key(&node.id))?;
            if receipt.as_ref().is_some_and(|r| r.complete) {
                return Ok(None);
            }
            Ok(Some((raw_text, key, link, receipt)))
        })
        .await?;

        let Some((raw_text, key, link, existing_receipt)) = candidate else {
            return Ok(None);
        };
        if !cfg.is_channel_allowed(&link.channel_id) {
            return Ok(None);
        }

        let chunks = render_outbound_chunks(&raw_text, cfg.max_message_chars);
        if chunks.is_empty() {
            return Ok(None);
        }

        let mut receipt = existing_receipt.unwrap_or_else(|| OutboundReceipt {
            store_node_id: node_id.to_string(),
            channel_id: link.channel_id.clone(),
            thread_ts: link.thread_ts.clone(),
            slack_ts: Vec::new(),
            complete: false,
            failed_error: None,
            updated_at_ms: 0,
        });

        let already_sent = receipt.slack_ts.len();
        for (idx, chunk) in chunks.iter().enumerate().skip(already_sent) {
            let posted = match self
                .client
                .post_message(&link.channel_id, Some(&link.thread_ts), chunk)
                .await
            {
                Ok(posted) => posted,
                Err(err) if err.is_permanent_post_error() => {
                    let msg = redact_slack_text(&err.to_string());
                    receipt.complete = true;
                    receipt.failed_error = Some(msg.clone());
                    self.persist_receipt(&receipt).await?;
                    self.record_error(&msg);
                    return Ok(None);
                }
                Err(err) => return Err(err.to_string()),
            };
            receipt.slack_ts.push(posted.ts);
            receipt.complete = idx + 1 >= chunks.len();
            self.persist_receipt(&receipt).await?;
        }
        if !receipt.complete {
            receipt.complete = true;
            self.persist_receipt(&receipt).await?;
        }

        self.clear_outbound_feedback(cfg, &key, &link).await;
        self.notify(BridgeNotification::Outbound {
            node_id: node_id.to_string(),
            channel_id: link.channel_id.clone(),
            slack_thread_ts: link.thread_ts.clone(),
            chunks: receipt.slack_ts.len(),
        });

        Ok(Some(DeliveredReply {
            store_node_id: node_id.to_string(),
            channel_id: link.channel_id,
            thread_ts: link.thread_ts,
            slack_ts: receipt.slack_ts,
        }))
    }

    async fn persist_receipt(&self, receipt: &OutboundReceipt) -> Result<(), String> {
        let state_caller = self.state_caller.clone();
        let mut rec = receipt.clone();
        let skey = sent_state_key(&rec.store_node_id);
        run_store_blocking(&self.store, move |store| {
            rec.updated_at_ms = store.now_ms();
            save_state(store, &state_caller, &skey, &rec)
        })
        .await
    }

    async fn clear_outbound_feedback(
        &self,
        cfg: &SlackConfig,
        key: &SlackThreadKey,
        link: &SlackThreadLink,
    ) {
        let mut cleared_status = false;
        if link.status_active {
            match self
                .client
                .set_assistant_status(&link.channel_id, &link.thread_ts, "")
                .await
            {
                Ok(()) => cleared_status = true,
                Err(err) => self.record_error(&err.to_string()),
            }
        }

        let mut removed_acks = Vec::new();
        if !cfg.ack_reaction.is_empty() {
            for ack_ts in &link.pending_ack_ts {
                match self
                    .client
                    .remove_reaction(&link.channel_id, ack_ts, &cfg.ack_reaction)
                    .await
                {
                    Ok(()) => removed_acks.push(ack_ts.clone()),
                    Err(err) => self.record_error(&err.to_string()),
                }
            }
        }

        if !cleared_status && removed_acks.is_empty() {
            return;
        }
        let _guard = self.state_lock.lock().await;
        let state_caller = self.state_caller.clone();
        let skey = thread_state_key(key);
        let res = run_store_blocking(&self.store, move |store| {
            let Some(mut cur) = load_state::<SlackThreadLink>(store, &skey)? else {
                return Ok(());
            };
            if cleared_status {
                cur.status_active = false;
            }
            if !removed_acks.is_empty() {
                cur.pending_ack_ts.retain(|ts| !removed_acks.contains(ts));
            }
            cur.updated_at_ms = store.now_ms();
            save_state(store, &state_caller, &skey, &cur)
        })
        .await;
        if let Err(err) = res {
            self.record_error(&err);
        }
    }

    /// Runs the outbound Store polling loop until `stop` is cancelled.
    pub async fn run_outbound_loop(&self, stop: CancellationToken) {
        let interval = Duration::from_millis(self.config().store_poll_interval_ms);
        loop {
            if stop.is_cancelled() {
                break;
            }
            if let Err(err) = self.poll_store_once().await {
                self.record_error(&err);
            }
            tokio::select! {
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(interval) => {}
            }
        }
    }
}

/// Redacts secrets, converts Markdown to Slack `mrkdwn`, and chunks safely.
pub fn render_outbound_chunks(markdown: &str, max_chars: usize) -> Vec<String> {
    let redacted = redact_slack_text(markdown);
    let mrkdwn = markdown_to_mrkdwn(&redacted);
    chunk_mrkdwn(&mrkdwn, max_chars)
}

/// Deterministic Store node ID for an inbound Slack message `(team, channel, ts)`.
pub fn inbound_message_node_id(team_id: &str, channel_id: &str, ts: &str) -> String {
    let digest = sha256_prefix(&message_dedup_key(team_id, channel_id, ts), 24);
    format!("slack-msg-{digest}")
}

fn slack_state_node_id(key: &str) -> String {
    format!("{SLACK_STATE_NODE_PREFIX}{key}")
}

fn thread_state_key(key: &SlackThreadKey) -> String {
    format!("thread:{}", sha256_prefix(&key.canonical_bytes(), 32))
}

fn reverse_state_key(store_thread_id: &str) -> String {
    format!("rev:{}", sha256_prefix(store_thread_id, 32))
}

fn sent_state_key(store_node_id: &str) -> String {
    format!("sent:{}", sha256_prefix(store_node_id, 32))
}

fn sha256_prefix(input: &str, hex_len: usize) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let full = hex::encode(hasher.finalize());
    full[..hex_len.min(full.len())].to_string()
}

fn sanitize_principal_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() {
            out.push((b as char).to_ascii_lowercase());
        } else if matches!(b, b'-' | b'_') {
            out.push(b as char);
        }
    }
    if out.is_empty() {
        "unknown".to_string()
    } else {
        out
    }
}

fn slack_human_caller(team_id: &str, user_id: &str) -> Result<Caller, String> {
    let id = format!(
        "slack-{}-{}",
        sanitize_principal_segment(team_id),
        sanitize_principal_segment(user_id)
    );
    Caller::human(&id)
}

fn commit_inbound_message(
    store: &dyn StoreBackend,
    p: PreparedInbound,
    caller_mode: &InboundCallerMode,
    state_caller: &Caller,
    emit_message_event: bool,
) -> Result<CommitInboundResult, String> {
    let skey = thread_state_key(&p.key);
    let existing_link = load_state::<SlackThreadLink>(store, &skey)?;
    let parent_id = existing_link.as_ref().and_then(|l| l.store_thread_id.clone());
    if !p.is_app_mention && !p.is_dm && parent_id.is_none() {
        return Ok(CommitInboundResult::Unlinked);
    }

    let msg_id = inbound_message_node_id(&p.key.team_id, &p.key.channel_id, &p.ts);
    let is_assistant_or_dm =
        p.is_dm || existing_link.as_ref().is_some_and(|l| l.is_assistant_or_dm);
    let now_ms = store.now_ms();
    if store.node_get(&msg_id)?.is_some() {
        // Heal a missing thread/reverse link if a prior attempt committed the
        // root message node and failed before saving its state mapping.
        if parent_id.is_none() {
            ensure_thread_link_saved(
                store,
                state_caller,
                &p.key,
                existing_link,
                &msg_id,
                is_assistant_or_dm,
                now_ms,
            )?;
        } else if let Some(ref pid) = parent_id {
            let rkey = reverse_state_key(pid);
            if load_state::<ReverseThreadLink>(store, &rkey)?.is_none() {
                let rev = ReverseThreadLink {
                    team_id: p.key.team_id,
                    channel_id: p.key.channel_id,
                    thread_ts: p.key.thread_ts,
                };
                save_state(store, state_caller, &rkey, &rev)?;
            }
        }
        return Ok(CommitInboundResult::Duplicate);
    }

    let created_thread = parent_id.is_none();
    let store_thread_id = parent_id.clone().unwrap_or_else(|| msg_id.clone());
    let human_author = slack_human_caller(&p.key.team_id, &p.user_id)?;
    let caller = match caller_mode {
        InboundCallerMode::HumanPerUser => human_author.clone(),
        InboundCallerMode::Fixed(fixed) => fixed.clone(),
    };
    let actor = caller.principal.clone();
    let external_id = format!("{}:{}:{}", p.key.team_id, p.key.channel_id, p.ts);
    let was_title_set = existing_link.as_ref().is_some_and(|l| l.title_set);

    let mut raw_tags = vec![
        TAG_MESSAGE.to_string(),
        format!("channel:{}", p.cfg.store_channel),
        TAG_SOURCE_SLACK.to_string(),
    ];
    if let Some(ref pid) = parent_id {
        raw_tags.push(format!("thread:{pid}"));
    }
    let tags = normalize_tags(raw_tags)?;

    let mut body = Map::new();
    body.insert("text".into(), json!(p.text));
    body.insert("body".into(), json!(p.text));
    body.insert("author".into(), json!(human_author.principal));
    body.insert("channel".into(), json!(p.cfg.store_channel));
    body.insert("created_at".into(), json!(now_ms));
    body.insert("source".into(), json!(SOURCE_SLACK));
    body.insert("external_id".into(), json!(external_id));
    body.insert("slack_team_id".into(), json!(p.key.team_id));
    body.insert("slack_channel_id".into(), json!(p.key.channel_id));
    body.insert("slack_thread_ts".into(), json!(p.key.thread_ts));
    body.insert("slack_ts".into(), json!(p.ts));
    body.insert("slack_user_id".into(), json!(p.user_id));
    body.insert("slack_is_dm".into(), json!(is_assistant_or_dm));
    body.insert("notify".into(), json!([p.cfg.target_agent]));
    body.insert("to".into(), json!([p.cfg.target_agent]));
    if let Some(ref eid) = p.event_id {
        body.insert("slack_event_id".into(), json!(eid));
    }
    if let Some(ctx_ch) = existing_link
        .as_ref()
        .and_then(|l| l.context.as_ref())
        .and_then(|c| c.channel_id.as_deref())
        .filter(|s| !s.is_empty())
    {
        body.insert("slack_context_channel_id".into(), json!(ctx_ch));
    }
    if let Some(ref pid) = parent_id {
        body.insert("thread_id".into(), json!(pid));
        body.insert("parent_id".into(), json!(pid));
    }

    let mut ops = vec![CommitOp::PutNode {
        id: Some(msg_id.clone()),
        tags: tags.clone(),
        owner: actor.clone(),
        body: Value::Object(body),
    }];
    if let Some(ref pid) = parent_id {
        ops.push(CommitOp::PutEdge {
            actor: actor.clone(),
            src: msg_id.clone(),
            dst: Handle::Node(pid.clone()),
            kind: Some(EDGE_REPLIES_TO.to_string()),
        });
    }
    if emit_message_event {
        let mut payload = json!({
            "tags": tags,
            "message_id": msg_id,
            "author": human_author.principal,
            "body": p.text,
            "channel": p.cfg.store_channel,
            "source": SOURCE_SLACK,
            "external_id": external_id,
        });
        if let Some(ref pid) = parent_id {
            payload["thread_id"] = json!(pid);
            payload["parent_id"] = json!(pid);
        }
        ops.push(CommitOp::EmitEvent {
            kind: STORE_EVENT_MESSAGE.to_string(),
            actor,
            target: store_thread_id.clone(),
            payload,
        });
    }

    let pre = [Precondition::NodeVersion {
        id: msg_id.clone(),
        expected: 0,
    }];
    match store.commit_as(&caller, &pre, &ops) {
        Ok(_) => {}
        Err(CommitError::PreconditionFailed(_)) => return Ok(CommitInboundResult::Duplicate),
        Err(err) => return Err(format!("slack store commit failed: {err}")),
    }

    ensure_thread_link_saved(
        store,
        state_caller,
        &p.key,
        existing_link,
        &store_thread_id,
        is_assistant_or_dm,
        now_ms,
    )?;

    Ok(CommitInboundResult::Committed {
        node_id: msg_id,
        store_thread_id,
        created_thread,
        is_assistant_or_dm,
        was_title_set,
    })
}

fn ensure_thread_link_saved(
    store: &dyn StoreBackend,
    state_caller: &Caller,
    key: &SlackThreadKey,
    existing_link: Option<SlackThreadLink>,
    store_thread_id: &str,
    is_assistant_or_dm: bool,
    now_ms: i64,
) -> Result<(), String> {
    let skey = thread_state_key(key);
    let mut link = existing_link.unwrap_or_else(|| SlackThreadLink {
        team_id: key.team_id.clone(),
        channel_id: key.channel_id.clone(),
        thread_ts: key.thread_ts.clone(),
        store_thread_id: None,
        is_assistant_or_dm,
        title_set: false,
        status_active: false,
        context: None,
        pending_ack_ts: Vec::new(),
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
    });
    let had_thread = link.store_thread_id.as_deref() == Some(store_thread_id);
    link.store_thread_id = Some(store_thread_id.to_string());
    link.is_assistant_or_dm = is_assistant_or_dm;
    link.updated_at_ms = now_ms;
    save_state(store, state_caller, &skey, &link)?;

    let rkey = reverse_state_key(store_thread_id);
    if !had_thread || load_state::<ReverseThreadLink>(store, &rkey)?.is_none() {
        let rev = ReverseThreadLink {
            team_id: key.team_id.clone(),
            channel_id: key.channel_id.clone(),
            thread_ts: key.thread_ts.clone(),
        };
        save_state(store, state_caller, &rkey, &rev)?;
    }
    Ok(())
}

fn is_internal_node_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    let bare = trimmed.strip_prefix("node:").unwrap_or(trimmed).trim();
    bare.starts_with("state:")
        || bare.starts_with(SLACK_STATE_NODE_PREFIX)
        || is_policy_node_id(bare)
}

fn is_permission_denied_read(err: &str) -> bool {
    let low = err.to_ascii_lowercase();
    low.contains(PERMISSION_DENIED_PREFIX) || low.contains("e_permission_denied")
}

fn is_relayable_store_message(node: &Node) -> bool {
    if node.deleted
        || is_internal_node_id(&node.id)
        || node.has_tag(TAG_STATE)
        || node.has_tag(KIND_SLACK_SYNC_STATE)
        || node.has_tag(TAG_SOURCE_SLACK)
        || node_visibility_markers(&node.tags, &node.body)
            .iter()
            .any(|m| matches!(m.as_str(), "private" | "self" | "owner_only"))
    {
        return false;
    }
    if !node.has_tag(TAG_MESSAGE) && !node.has_tag(TAG_POST) {
        return false;
    }
    if node.body.get("source").and_then(Value::as_str) == Some(SOURCE_SLACK) {
        return false;
    }
    true
}

fn extract_message_text(node: &Node) -> Option<String> {
    for key in ["text", "body", "content"] {
        if let Some(s) = node.body.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn resolve_thread_root(store: &dyn StoreBackend, start: &Node) -> Result<Option<String>, String> {
    let mut cur = start.clone();
    let mut visited = BTreeSet::new();
    for _ in 0..MAX_THREAD_HOPS {
        if !visited.insert(cur.id.clone()) {
            return Ok(Some(cur.id));
        }
        if let Some(tid) = body_node_ref(&cur.body, "thread_id") {
            if tid != cur.id {
                return Ok(Some(tid));
            }
        }
        if let Some(tid) = cur
            .tags
            .iter()
            .find_map(|t| t.strip_prefix("thread:"))
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != cur.id)
        {
            return Ok(Some(tid.to_string()));
        }
        let next_id = body_node_ref(&cur.body, "parent_id").or_else(|| {
            store
                .edge_list_kind(Some(&cur.id), None, Some(EDGE_REPLIES_TO))
                .ok()
                .and_then(|edges| {
                    edges.into_iter().find_map(|e| {
                        let dst = e.dst.trim();
                        let bare = dst.strip_prefix("node:").unwrap_or(dst);
                        (!bare.is_empty() && bare != cur.id).then(|| bare.to_string())
                    })
                })
        });
        let Some(parent_id) = next_id else {
            return Ok(Some(cur.id));
        };
        if is_internal_node_id(&parent_id) {
            return Ok(None);
        }
        match store.node_get(&parent_id) {
            Ok(Some(parent)) if !parent.deleted => cur = parent,
            Ok(_) => return Ok(Some(parent_id)),
            Err(err) if is_permission_denied_read(&err) => return Ok(None),
            Err(err) => return Err(err),
        }
    }
    Ok(Some(cur.id))
}

fn body_node_ref(body: &Value, key: &str) -> Option<String> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.strip_prefix("node:").unwrap_or(s).to_string())
}

fn trimmed_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn load_state<T: for<'de> Deserialize<'de>>(
    store: &dyn StoreBackend,
    key: &str,
) -> Result<Option<T>, String> {
    let id = slack_state_node_id(key);
    let Some(node) = store.node_get(&id)?.filter(|n| !n.deleted) else {
        return Ok(None);
    };
    let val = serde_json::from_value::<T>(node.body)
        .map_err(|e| format!("invalid slack state node '{id}': {e}"))?;
    Ok(Some(val))
}

fn save_state<T: Serialize>(
    store: &dyn StoreBackend,
    caller: &Caller,
    key: &str,
    value: &T,
) -> Result<(), String> {
    let id = slack_state_node_id(key);
    let tags = normalize_tags([
        KIND_SLACK_SYNC_STATE.to_string(),
        TAG_STATE.to_string(),
        TAG_SLACK.to_string(),
    ])?;
    let body =
        serde_json::to_value(value).map_err(|e| format!("serialize slack state '{id}': {e}"))?;
    let expected = store
        .node_get(&id)?
        .filter(|n| !n.deleted)
        .map_or(0, |n| n.version);
    let pre = [Precondition::NodeVersion {
        id: id.clone(),
        expected,
    }];
    let op = CommitOp::PutNode {
        id: Some(id.clone()),
        tags,
        owner: caller.principal.clone(),
        body,
    };
    store
        .commit_as(caller, &pre, &[op])
        .map(|_| ())
        .map_err(|e| format!("save slack state '{id}': {e}"))
}

async fn run_store_blocking<T, F>(store: &Arc<dyn StoreBackend>, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&dyn StoreBackend) -> Result<T, String> + Send + 'static,
{
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || f(store.as_ref()))
        .await
        .map_err(|e| format!("slack store task failed: {e}"))?
}

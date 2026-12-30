//! Typed Slack Socket Mode envelopes, Events API payloads, bounded
//! deduplication cache, and pure event-filtering helpers.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};

pub const MAX_THREAD_TITLE_CHARS: usize = 80;

/// Canonical `(team_id, channel_id, thread_ts)` key identifying one Slack thread.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SlackThreadKey {
    pub team_id: String,
    pub channel_id: String,
    pub thread_ts: String,
}

impl SlackThreadKey {
    pub fn new(
        team_id: impl Into<String>,
        channel_id: impl Into<String>,
        thread_ts: impl Into<String>,
    ) -> Self {
        Self {
            team_id: team_id.into(),
            channel_id: channel_id.into(),
            thread_ts: thread_ts.into(),
        }
    }

    pub fn canonical_bytes(&self) -> String {
        format!("{}\0{}\0{}", self.team_id, self.channel_id, self.thread_ts)
    }
}

/// Socket Mode WebSocket frame envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct SocketEnvelope {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub envelope_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub payload: Option<Value>,
}

/// Typed classification of a Socket Mode envelope's `type`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketEnvelopeKind {
    Hello,
    Disconnect,
    EventsApi,
    Other,
}

impl SocketEnvelope {
    pub fn envelope_kind(&self) -> SocketEnvelopeKind {
        match self.kind.as_str() {
            "hello" => SocketEnvelopeKind::Hello,
            "disconnect" => SocketEnvelopeKind::Disconnect,
            "events_api" => SocketEnvelopeKind::EventsApi,
            _ => SocketEnvelopeKind::Other,
        }
    }
}

/// Top-level Slack Events API HTTP request body.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventsApiPayload {
    UrlVerification {
        challenge: String,
    },
    EventCallback(Box<EventCallback>),
    #[serde(other)]
    Other,
}

/// Slack `event_callback` wrapper delivered via Socket Mode or Events API.
#[derive(Debug, Clone, Deserialize)]
pub struct EventCallback {
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub event_id: Option<String>,
    #[serde(default)]
    pub is_ext_shared_channel: Option<bool>,
    pub event: SlackEvent,
}

/// Context describing the channel a user is viewing beside the AI Assistant panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantThreadContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enterprise_id: Option<String>,
}

impl AssistantThreadContext {
    pub fn is_empty(&self) -> bool {
        self.channel_id.as_deref().is_none_or(str::is_empty)
            && self.team_id.as_deref().is_none_or(str::is_empty)
            && self.enterprise_id.as_deref().is_none_or(str::is_empty)
    }
}

/// Payload of `assistant_thread_started` / `assistant_thread_context_changed`.
#[derive(Debug, Clone, Deserialize)]
pub struct AssistantThreadInfo {
    pub user_id: String,
    pub channel_id: String,
    pub thread_ts: String,
    #[serde(default)]
    pub context: Option<AssistantThreadContext>,
}

/// Payload of Slack `message` and `app_mention` events.
#[derive(Debug, Clone, Deserialize)]
pub struct MessageEvent {
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub channel_type: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub bot_profile: Option<Value>,
    #[serde(default)]
    pub subtype: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub ts: Option<String>,
    #[serde(default)]
    pub thread_ts: Option<String>,
    #[serde(default)]
    pub team: Option<String>,
    #[serde(default)]
    pub user_team: Option<String>,
    #[serde(default)]
    pub source_team: Option<String>,
    #[serde(default)]
    pub hidden: Option<bool>,
}

impl MessageEvent {
    /// Returns `true` when this message originates from a 1:1 DM / AI Assistant panel.
    pub fn is_direct_message(&self) -> bool {
        self.channel_type.as_deref() == Some("im")
            || self
                .channel
                .as_deref()
                .is_some_and(|ch| ch.starts_with('D'))
    }

    /// Returns `true` when the message belongs to a bot, our own `bot_user_id`,
    /// or carries `bot_profile` / `subtype: bot_message`.
    pub fn is_bot_or_self(&self, bot_user_id: &str, own_bot_id: Option<&str>) -> bool {
        if self.subtype.as_deref() == Some("bot_message") {
            return true;
        }
        if self
            .bot_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
        {
            return true;
        }
        if self.bot_profile.as_ref().is_some_and(|v| !v.is_null()) {
            return true;
        }
        if let Some(user) = self.user.as_deref().map(str::trim) {
            if user == bot_user_id || own_bot_id.is_some_and(|bid| user == bid) {
                return true;
            }
        }
        false
    }

    /// Returns `true` when the message subtype represents noise/edits/system
    /// traffic rather than a new human message.
    ///
    /// Only normal messages (`None`), `thread_broadcast` (also-send-to-channel
    /// replies), and `file_share` (when carrying text) are admitted; everything
    /// else (`bot_message`, `message_changed`, `message_deleted`,
    /// `channel_join`, `assistant_app_thread`, etc.) is dropped.
    pub fn is_ignored_subtype(&self) -> bool {
        if self.hidden == Some(true) {
            return true;
        }
        match self.subtype.as_deref().map(str::trim) {
            None | Some("") | Some("thread_broadcast") | Some("file_share") => false,
            Some(_) => true,
        }
    }

    fn sender_teams(&self) -> impl Iterator<Item = &str> {
        [
            self.user_team.as_deref(),
            self.source_team.as_deref(),
            self.team.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    }

    /// Returns `true` when any present sender-team field differs from `workspace_team_id`.
    pub fn is_external_sender(&self, workspace_team_id: &str) -> bool {
        self.sender_teams().any(|t| t != workspace_team_id)
    }

    /// Returns `true` when any present sender-team field differs from `workspace_team_id`,
    /// or when `is_ext_shared_channel` is `true` and all sender-team fields are absent.
    pub fn is_external_or_unverified_sender(
        &self,
        workspace_team_id: &str,
        is_ext_shared_channel: bool,
    ) -> bool {
        let mut saw_team = false;
        for team in self.sender_teams() {
            saw_team = true;
            if team != workspace_team_id {
                return true;
            }
        }
        is_ext_shared_channel && !saw_team
    }
}

/// Supported inner Slack `event` variants.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SlackEvent {
    AssistantThreadStarted {
        assistant_thread: AssistantThreadInfo,
    },
    AssistantThreadContextChanged {
        assistant_thread: AssistantThreadInfo,
    },
    AppMention(Box<MessageEvent>),
    Message(Box<MessageEvent>),
    #[serde(other)]
    Other,
}

/// Bounded FIFO deduplication set used for `event_id` and `(team, channel, ts)`.
#[derive(Debug)]
pub struct DedupCache {
    capacity: usize,
    order: VecDeque<String>,
    seen: HashSet<String>,
}

impl DedupCache {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            order: VecDeque::new(),
            seen: HashSet::new(),
        }
    }

    /// Inserts `key`, returning `true` if newly seen or `false` if duplicate.
    pub fn insert(&mut self, key: String) -> bool {
        if self.seen.contains(&key) {
            return false;
        }
        while self.seen.len() >= self.capacity {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.seen.remove(&oldest);
        }
        self.seen.insert(key.clone());
        self.order.push_back(key);
        true
    }

    /// Removes `key` so a transiently failed event may be retried by Slack.
    pub fn remove(&mut self, key: &str) {
        if self.seen.remove(key) {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Removes `<@BOT_USER_ID>` (and `<@BOT_USER_ID|label>`) mentions from `text`
/// and trims surrounding whitespace.
pub fn strip_bot_mention(text: &str, bot_user_id: &str) -> String {
    if bot_user_id.is_empty() {
        return text.trim().to_string();
    }
    let prefix = format!("<@{bot_user_id}");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(&prefix) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + prefix.len()..];
        if let Some(tail) = after.strip_prefix('>') {
            rest = collapse_mention_gap(&out, tail);
        } else if let Some(labeled) = after.strip_prefix('|') {
            if let Some(close) = labeled.find('>') {
                rest = collapse_mention_gap(&out, &labeled[close + 1..]);
            } else {
                out.push_str(&prefix);
                rest = after;
            }
        } else {
            out.push_str(&prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn collapse_mention_gap<'a>(before: &str, tail: &'a str) -> &'a str {
    if before.ends_with(' ') || before.trim().is_empty() {
        tail.strip_prefix(' ').unwrap_or(tail)
    } else {
        tail
    }
}

/// Derives a concise, single-line, UTF-8-safe assistant thread title from the
/// user's opening message.
pub fn derive_thread_title(text: &str) -> Option<String> {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.chars().count() <= MAX_THREAD_TITLE_CHARS {
        return Some(collapsed);
    }
    let budget = MAX_THREAD_TITLE_CHARS - 1;
    let prefix: String = collapsed.chars().take(budget).collect();
    let trimmed = match prefix.rfind(' ') {
        Some(pos) if pos >= budget / 2 => prefix[..pos].trim_end(),
        _ => prefix.trim_end(),
    };
    Some(format!("{trimmed}…"))
}

/// Canonical deduplication key for a Slack message `(team_id, channel_id, ts)`.
pub fn message_dedup_key(team_id: &str, channel_id: &str, ts: &str) -> String {
    format!("{team_id}\0{channel_id}\0{ts}")
}

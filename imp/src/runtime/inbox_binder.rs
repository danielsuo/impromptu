//! Host protocol binder, topic subscription validator, per-topic cursor tracker, and
//! scoped event router (`specs/packages.md` §§2.4, 2.7, 3.5, 7.3 `W4.1a`).

use super::markdown_protocol::MarkdownProtocol;
use impromptu_core::agent::{InboxItem, InboxItemKind, InboxQueue};
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::append_system_prompt;
use impromptu_core::pkg::{
    is_proto_segment, validate_emit_allow_scope, TrustRing, RESERVED_NAMESPACE_ONLY,
    RESERVED_PACKAGE_NAMES, RING1A_ONLY_NAMESPACES,
};
use impromptu_core::protocol::{topic_matches_subscription, Action, Binding, Event, Protocol};
use impromptu_core::state::wire::{CommitOp, StoreEvent};
use impromptu_core::state::StoreBackend;
use impromptu_core::tool::ToolSpec;
use impromptu_core::types::AgentId;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Maximum length of an SSE subscription or emit topic (matches `store_http` SSE validation).
pub const MAX_TOPIC_LEN: usize = 256;

/// Maximum length of `<id>` in `channel:<id>` (matches `store_http` SSE validation).
pub const MAX_CHANNEL_ID_LEN: usize = 128;

/// Maximum direct `inbox:` emits permitted from a single protocol `on(&event)` batch
/// (`specs/packages.md` §2.4 / `specs/agentic-calculus.md` §4.5).
pub const MAX_DIRECT_INBOX_FANOUT: usize = 32;

const INBOX_PREFIX: &str = "inbox:";
const CHANNEL_PREFIX: &str = "channel:";
const NODE_PREFIX: &str = "node:";
const EVENTS_SSE_ENDPOINT: &str = "/api/v1/events";

/// Validates a protocol/topic namespace (`1..=64` ASCII `[A-Za-z0-9._-]`, no trailing `.`,
/// no `..`, and not `inbox` or `channel`), matching `store_http` SSE topic rules.
pub fn is_valid_protocol_namespace(ns: &str) -> bool {
    let b = ns.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b[0].is_ascii_alphanumeric()
        && !ns.ends_with('.')
        && !ns.contains("..")
        && ns != "inbox"
        && ns != "channel"
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
}

/// Validates a protocol namespace against reserved names and its server-derived [`TrustRing`].
pub(crate) fn validate_namespace_for_ring(
    namespace: &str,
    trust_ring: TrustRing,
) -> Result<(), String> {
    if trust_ring == TrustRing::Ring0 {
        return Err("protocol cannot bind with kernel-only TrustRing::Ring0".to_string());
    }
    if !is_valid_protocol_namespace(namespace) {
        return Err(format!(
            "invalid protocol namespace '{namespace}': expected 1..=64 ASCII [A-Za-z0-9._-] without trailing '.' or '..'"
        ));
    }
    if namespace.split('.').any(is_proto_segment)
        || RESERVED_PACKAGE_NAMES.contains(&namespace)
        || RESERVED_NAMESPACE_ONLY.contains(&namespace)
    {
        return Err(format!("protocol namespace '{namespace}' is reserved"));
    }
    if trust_ring != TrustRing::Ring1a && RING1A_ONLY_NAMESPACES.contains(&namespace) {
        return Err(format!(
            "protocol namespace '{namespace}' is reserved for Ring1a built-ins (got {})",
            trust_ring.as_str()
        ));
    }
    Ok(())
}

/// Validates `<id>` in an exact `channel:<id>` topic (no wildcards, matching `store_http`).
pub fn is_valid_channel_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_CHANNEL_ID_LEN
        && b[0].is_ascii_alphanumeric()
        && !id.ends_with(':')
        && !id.ends_with('.')
        && !id.contains("::")
        && !id.contains("..")
        && b.iter()
            .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'))
}

/// Formats and validates an exact `channel:<id>` topic string.
pub fn format_channel_topic(id: &str) -> Result<String, String> {
    if !is_valid_channel_id(id) {
        return Err(format!(
            "invalid channel id '{id}': expected exact 1..={MAX_CHANNEL_ID_LEN} ASCII [A-Za-z0-9._:-] without wildcards"
        ));
    }
    Ok(format!("{CHANNEL_PREFIX}{id}"))
}

fn parse_inbox_topic(topic: &str) -> Option<(&str, &str)> {
    let rest = topic.strip_prefix(INBOX_PREFIX)?;
    let (ns, agent_id) = rest.split_once(':')?;
    if is_valid_protocol_namespace(ns) && AgentId::is_valid_str(agent_id) {
        Some((ns, agent_id))
    } else {
        None
    }
}

fn is_valid_ring_emit_pattern(pat: &str) -> bool {
    let p = pat.trim();
    if p.is_empty() || p == "*" || p.starts_with(NODE_PREFIX) || p.chars().any(char::is_control) {
        return false;
    }
    if let Some(prefix) = p.strip_suffix(".*") {
        return is_valid_protocol_namespace(prefix);
    }
    if let Some(rest) = p.strip_prefix(INBOX_PREFIX) {
        if let Some(ns) = rest.strip_suffix(":*") {
            return is_valid_protocol_namespace(ns);
        }
        return parse_inbox_topic(p).is_some();
    }
    !p.contains('*')
}

fn emit_target_matches_pattern(target: &str, pat: &str) -> bool {
    let p = pat.trim();
    if !is_valid_ring_emit_pattern(p)
        || target.starts_with(NODE_PREFIX)
        || target.contains('*')
        || target.chars().any(char::is_control)
    {
        return false;
    }
    if let Some(prefix) = p.strip_suffix(".*") {
        return target.starts_with(prefix)
            && target.as_bytes().get(prefix.len()) == Some(&b'.')
            && target.len() > prefix.len() + 1;
    }
    if let Some(rest) = p.strip_prefix(INBOX_PREFIX) {
        if let Some(ns) = rest.strip_suffix(":*") {
            return parse_inbox_topic(target).is_some_and(|(t_ns, _)| t_ns == ns);
        }
    }
    target == p
}

/// Validated SSE subscription topic (`specs/packages.md` §2.4).
///
/// `Inbox` and `Channel` match strictly by exact equality; `NamespaceWildcard` matches
/// by delimiter-bounded `<ns>.` prefix.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SubscriptionTopic {
    Inbox { namespace: String, agent_id: AgentId },
    Channel { id: String },
    NamespaceWildcard { namespace: String },
}

impl SubscriptionTopic {
    /// Parses `inbox:<ns>:<agent_id>`, `channel:<id>`, or bounded `<ns>.*` fail-closed.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed != raw
            || trimmed.len() > MAX_TOPIC_LEN
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(format!(
                "invalid topic '{raw}': must be a non-empty bounded identifier without whitespace or control chars"
            ));
        }
        if let Some(ns) = trimmed.strip_suffix(".*") {
            if is_valid_protocol_namespace(ns) {
                return Ok(Self::NamespaceWildcard {
                    namespace: ns.to_string(),
                });
            }
            return Err(format!(
                "invalid wildcard topic '{trimmed}': expected bounded '<ns>.*'"
            ));
        }
        if trimmed.starts_with(INBOX_PREFIX) {
            if let Some((ns, agent_id)) = parse_inbox_topic(trimmed) {
                return Ok(Self::Inbox {
                    namespace: ns.to_string(),
                    agent_id: AgentId::new(agent_id)?,
                });
            }
            return Err(format!(
                "invalid inbox topic '{trimmed}': expected exact 'inbox:<ns>:<agent_id>'"
            ));
        }
        if let Some(cid) = trimmed.strip_prefix(CHANNEL_PREFIX) {
            if is_valid_channel_id(cid) {
                return Ok(Self::Channel {
                    id: cid.to_string(),
                });
            }
            return Err(format!(
                "invalid channel topic '{trimmed}': expected exact 'channel:<id>'"
            ));
        }
        Err(format!(
            "invalid topic '{trimmed}': expected 'inbox:<ns>:<agent_id>', 'channel:<id>', or '<ns>.*'"
        ))
    }

    pub fn parse_channel(raw: &str) -> Result<Self, String> {
        match Self::parse(raw)? {
            ch @ Self::Channel { .. } => Ok(ch),
            _ => Err(format!("expected exact 'channel:<id>' topic, got '{raw}'")),
        }
    }

    pub fn as_topic_string(&self) -> String {
        match self {
            Self::Inbox {
                namespace,
                agent_id,
            } => format!("{INBOX_PREFIX}{namespace}:{agent_id}"),
            Self::Channel { id } => format!("{CHANNEL_PREFIX}{id}"),
            Self::NamespaceWildcard { namespace } => format!("{namespace}.*"),
        }
    }

    pub const fn delivers_to_inbox(&self) -> bool {
        matches!(self, Self::Inbox { .. } | Self::Channel { .. })
    }

    pub fn matches_event_topic(&self, event_topic: &str) -> bool {
        let sub = self.as_topic_string();
        if !topic_matches_subscription(&sub, event_topic) {
            return false;
        }
        if let Self::NamespaceWildcard { namespace } = self {
            return event_topic.len() > namespace.len() + 1;
        }
        true
    }
}

impl fmt::Display for SubscriptionTopic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_topic_string())
    }
}

/// Formats a validated `GET /api/v1/events?topic=...&since=<since_seq>` request path.
pub fn format_events_sse_path(topics: &[String], since_seq: u64) -> Result<String, String> {
    if topics.is_empty() {
        return Err("cannot format SSE events path with zero topics".to_string());
    }
    let mut query = String::with_capacity(EVENTS_SSE_ENDPOINT.len() + topics.len() * 32 + 24);
    query.push_str(EVENTS_SSE_ENDPOINT);
    query.push('?');
    for (idx, raw) in topics.iter().enumerate() {
        let parsed = SubscriptionTopic::parse(raw)?;
        if idx > 0 {
            query.push('&');
        }
        query.push_str("topic=");
        query.push_str(&parsed.as_topic_string());
    }
    query.push_str(&format!("&since={since_seq}"));
    Ok(query)
}

/// Converts a pure [`StoreEvent`] into a [`Protocol`] fabric [`Event`].
pub fn store_event_to_protocol_event(ev: &StoreEvent) -> Event {
    let sender = {
        let actor = ev.actor.trim();
        if actor.is_empty() {
            None
        } else {
            Some(actor.to_string())
        }
    };
    Event {
        topic: ev.target.trim().to_string(),
        kind: ev.kind.clone(),
        seq: ev.seq,
        sender,
        payload: ev.payload.clone(),
    }
}

/// Host-supplied options for binding a [`Protocol`] into an [`InboxBinder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindOptions {
    pub namespace: String,
    pub trust_ring: TrustRing,
    /// Exact `channel:<id>` broadcast topics attached from Store membership/config.
    pub channels: Vec<String>,
    /// Explicit `policy:rbac`-authorized `channel:<id>` write topics for `Ring2`/`Ring3a`.
    pub allowed_emit_channels: BTreeSet<String>,
    /// Optional narrower `emit_allow` scope for `Ring2`/`Ring3a` (`specs/packages.md` §3.5).
    pub emit_allow: Option<Vec<String>>,
    /// When `true`, also subscribes to `<ns>.*` for lease-held coordinator reactive moves.
    pub subscribe_coordinator: bool,
    /// Initial `since` cursor (events with `seq <= initial_since_seq` are skipped as stale).
    pub initial_since_seq: u64,
}

impl BindOptions {
    pub fn new(namespace: impl Into<String>, trust_ring: TrustRing) -> Self {
        Self {
            namespace: namespace.into(),
            trust_ring,
            channels: Vec::new(),
            allowed_emit_channels: BTreeSet::new(),
            emit_allow: None,
            subscribe_coordinator: false,
            initial_since_seq: 0,
        }
    }

    pub fn with_channel_id(mut self, id: &str) -> Result<Self, String> {
        self.channels.push(format_channel_topic(id)?);
        Ok(self)
    }

    pub fn with_channel_topic(mut self, topic: impl Into<String>) -> Self {
        self.channels.push(topic.into());
        self
    }

    pub fn with_allowed_emit_channel(mut self, topic: impl Into<String>) -> Self {
        self.allowed_emit_channels.insert(topic.into());
        self
    }

    pub fn with_emit_allow(mut self, allow: Vec<String>) -> Self {
        self.emit_allow = Some(allow);
        self
    }

    pub fn with_coordinator(mut self, enabled: bool) -> Self {
        self.subscribe_coordinator = enabled;
        self
    }

    pub fn with_initial_since_seq(mut self, since_seq: u64) -> Self {
        self.initial_since_seq = since_seq;
        self
    }

    fn validate(&self) -> Result<BTreeSet<SubscriptionTopic>, String> {
        validate_namespace_for_ring(&self.namespace, self.trust_ring)?;
        if self.trust_ring == TrustRing::Ring3b {
            if self.subscribe_coordinator {
                return Err(format!(
                    "Ring3b protocol '{}' cannot subscribe as a '<ns>.*' coordinator",
                    self.namespace
                ));
            }
            if !self.allowed_emit_channels.is_empty() {
                return Err(format!(
                    "Ring3b protocol '{}' is read-only and cannot hold allowed_emit_channels",
                    self.namespace
                ));
            }
        }
        let mut channels = BTreeSet::new();
        for raw in &self.channels {
            channels.insert(SubscriptionTopic::parse_channel(raw)?);
        }
        for raw in &self.allowed_emit_channels {
            let _ = SubscriptionTopic::parse_channel(raw)?;
        }
        if let Some(allow) = &self.emit_allow {
            if !self.trust_ring.is_first_party_plugin() {
                validate_emit_allow_scope(&self.namespace, allow)
                    .map_err(|err| err.to_string())?;
            }
            for pat in allow {
                if !is_valid_ring_emit_pattern(pat) {
                    return Err(format!(
                        "invalid emit_allow pattern '{pat}' for namespace '{}'",
                        self.namespace
                    ));
                }
            }
        }
        Ok(channels)
    }
}

/// Immutable snapshot of a protocol bound into an [`InboxBinder`].
#[derive(Debug, Clone, PartialEq)]
pub struct BoundProtocol {
    pub namespace: String,
    pub trust_ring: TrustRing,
    pub qualified_agent_id: String,
    pub inbox_topic: String,
    pub binding: Binding,
    pub subscriptions: Vec<SubscriptionTopic>,
    pub allowed_emit_channels: BTreeSet<String>,
    pub emit_allow: Option<Vec<String>>,
}

/// Combined epoch-frozen `system[1]` instructions and tool list across bound protocols
/// (`specs/packages.md` §2.4).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EpochPromptPrefix {
    pub pinned_instructions: String,
    pub tools: Vec<ToolSpec>,
    pub qualified_agent_ids: Vec<String>,
}

/// A validated, namespace-scoped [`Action`] produced by `Protocol::on(&event)`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedAction {
    pub namespace: String,
    pub actor: String,
    pub target_topic: Option<String>,
    pub action: Action,
}

impl ScopedAction {
    /// Maps `Action::Send` and `Action::Emit` onto `CommitOp::EmitEvent`
    /// (`specs/packages.md` §2.4). Returns `None` for `Spawn`, `Cancel`, and `Schedule`.
    pub fn to_commit_op(&self) -> Option<CommitOp> {
        match &self.action {
            Action::Send { kind, payload, .. } | Action::Emit { kind, payload, .. } => {
                Some(CommitOp::EmitEvent {
                    kind: kind.clone(),
                    actor: self.actor.clone(),
                    target: self.target_topic.clone()?,
                    payload: payload.clone(),
                })
            }
            Action::Spawn { .. } | Action::Cancel { .. } | Action::Schedule { .. } => None,
        }
    }

    fn is_direct_inbox_emit(&self) -> bool {
        matches!(self.action, Action::Send { .. } | Action::Emit { .. })
            && self
                .target_topic
                .as_deref()
                .is_some_and(|t| t.starts_with(INBOX_PREFIX))
    }
}

/// An [`Action`] rejected by host trust-ring, emit-scope, or fan-out enforcement.
#[derive(Debug, Clone, PartialEq)]
pub struct RejectedAction {
    pub namespace: String,
    pub action: Action,
    pub reason: String,
}

/// An `inbox:<ns>:<agent_id>` or `channel:<id>` event delivered to a bound protocol's agent.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxDelivery {
    pub namespace: String,
    pub target_agent: AgentId,
    pub inbox_topic: String,
    pub matched_topic: String,
    pub event: Event,
}

impl InboxDelivery {
    /// Converts this delivery into a pure [`InboxItem`] for [`InboxQueue::enqueue`].
    pub fn to_inbox_item(&self, kind: InboxItemKind, created_at_ms: i64) -> InboxItem {
        InboxItem {
            id: format!("{}:{}:{}", self.namespace, self.matched_topic, self.event.seq),
            scope_id: self.matched_topic.clone(),
            target_agent: self.target_agent.clone(),
            sender_principal: self.event.sender.clone().unwrap_or_default(),
            kind,
            seq: self.event.seq,
            created_at_ms,
            payload: self.event.payload.clone(),
        }
    }

    pub fn to_wake_item(&self, created_at_ms: i64) -> InboxItem {
        self.to_inbox_item(InboxItemKind::WakeSignal, created_at_ms)
    }
}

/// Host-supplied sink executing non-commit [`Action::Spawn`], [`Action::Cancel`],
/// and optional [`Action::Schedule`] items returned by a bound [`Protocol`].
///
/// Kept package-agnostic so `imp/src/runtime/` remains free of `packages/*`
/// crate imports (`INV-PKG-03`).
pub trait ProtocolActionDispatcher: Send + Sync {
    /// Dispatches a validated `Action::Spawn` request for `namespace`.
    fn dispatch_spawn(
        &self,
        namespace: &str,
        actor: &str,
        scope_id: &str,
        spec: &Value,
    ) -> Result<(), String>;

    /// Dispatches a validated `Action::Cancel` request for `namespace`.
    fn dispatch_cancel(
        &self,
        namespace: &str,
        actor: &str,
        target: &str,
        reason: &str,
    ) -> Result<(), String>;

    /// Optionally observes a validated `Action::Schedule` (protocols that
    /// persist timers directly in their own Store tables may leave this a no-op).
    fn dispatch_schedule(
        &self,
        _namespace: &str,
        _timer_id: &str,
        _at_ms: i64,
        _topic: &str,
        _payload: &Value,
    ) -> Result<(), String> {
        Ok(())
    }
}

/// Summary of dispatching validated [`ScopedAction`]s through a
/// [`ProtocolActionDispatcher`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionDispatchReport {
    pub commit_ops: Vec<CommitOp>,
    pub spawned: usize,
    pub cancelled: usize,
    pub scheduled: usize,
}

/// Result of routing one fabric [`Event`] through an [`InboxBinder`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteOutcome {
    pub matched_namespaces: Vec<String>,
    pub inbox_deliveries: Vec<InboxDelivery>,
    pub actions: Vec<ScopedAction>,
    pub rejected_actions: Vec<RejectedAction>,
    pub skipped_stale: bool,
}

fn validate_non_empty_token(label: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(format!("{label} must be non-empty and free of control chars"));
    }
    Ok(())
}

fn validate_concrete_topic_syntax(topic: &str) -> Result<(), String> {
    if topic.is_empty()
        || topic.len() > MAX_TOPIC_LEN
        || topic.starts_with(NODE_PREFIX)
        || topic.contains('*')
        || topic.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("malformed or wildcard emit topic '{topic}'"));
    }
    if topic.starts_with(INBOX_PREFIX) && parse_inbox_topic(topic).is_none() {
        return Err(format!(
            "malformed inbox topic '{topic}': expected exact 'inbox:<ns>:<agent_id>'"
        ));
    }
    if let Some(cid) = topic.strip_prefix(CHANNEL_PREFIX) {
        if !is_valid_channel_id(cid) {
            return Err(format!(
                "malformed channel topic '{topic}': expected exact 'channel:<id>'"
            ));
        }
    }
    Ok(())
}

fn is_topic_within_namespace(topic: &str, ns: &str) -> bool {
    if topic == ns {
        return true;
    }
    if let Some((inbox_ns, _)) = parse_inbox_topic(topic) {
        return inbox_ns == ns;
    }
    if let Some(rest) = topic.strip_prefix(ns).and_then(|s| s.strip_prefix('.')) {
        return !rest.is_empty()
            && !rest.starts_with('.')
            && !rest.ends_with('.')
            && !rest.contains("..");
    }
    false
}

fn validate_emit_topic_for_bound(bound: &BoundProtocol, topic: &str) -> Result<(), String> {
    validate_concrete_topic_syntax(topic)?;
    if !bound.trust_ring.is_first_party_plugin() {
        if topic.starts_with(CHANNEL_PREFIX) {
            if bound.allowed_emit_channels.contains(topic) {
                return Ok(());
            }
            return Err(format!(
                "{} protocol '{}' lacks explicit write authority for '{topic}'",
                bound.trust_ring.as_str(),
                bound.namespace
            ));
        }
        if !is_topic_within_namespace(topic, &bound.namespace) {
            return Err(format!(
                "{} protocol '{}' cannot target '{topic}' outside namespace '{}'",
                bound.trust_ring.as_str(),
                bound.namespace,
                bound.namespace
            ));
        }
    }
    if let Some(allow) = &bound.emit_allow {
        if !allow.iter().any(|pat| emit_target_matches_pattern(topic, pat)) {
            return Err(format!(
                "protocol '{}' target '{topic}' is outside declared emit_allow",
                bound.namespace
            ));
        }
    }
    Ok(())
}

fn scope_single_action(bound: &BoundProtocol, action: &Action) -> Result<Option<String>, String> {
    if bound.trust_ring == TrustRing::Ring3b {
        return Err(format!(
            "Ring3b protocol '{}' is read-only and cannot emit actions",
            bound.namespace
        ));
    }
    match action {
        Action::Send { to, kind, .. } => {
            validate_non_empty_token("Action::Send.kind", kind)?;
            let target = to.inbox_topic(&bound.namespace)?;
            validate_emit_topic_for_bound(bound, &target)?;
            Ok(Some(target))
        }
        Action::Emit { topic, kind, .. } => {
            validate_non_empty_token("Action::Emit.kind", kind)?;
            validate_emit_topic_for_bound(bound, topic)?;
            Ok(Some(topic.clone()))
        }
        Action::Schedule {
            timer_id, topic, ..
        } => {
            validate_non_empty_token("Action::Schedule.timer_id", timer_id)?;
            validate_emit_topic_for_bound(bound, topic)?;
            Ok(Some(topic.clone()))
        }
        Action::Spawn { scope_id, .. } => {
            validate_non_empty_token("Action::Spawn.scope_id", scope_id)?;
            Ok(None)
        }
        Action::Cancel { target, .. } => {
            validate_non_empty_token("Action::Cancel.target", target)?;
            Ok(None)
        }
    }
}

/// Validates and scopes all actions returned by one `Protocol::on(&event)` invocation
/// (`specs/packages.md` §§2.4, 3.5).
///
/// If direct `inbox:` emits exceed [`MAX_DIRECT_INBOX_FANOUT`], the entire accepted batch
/// for that protocol invocation is rejected so a partial broadcast is never emitted.
pub fn validate_protocol_actions(
    bound: &BoundProtocol,
    actions: Vec<Action>,
) -> (Vec<ScopedAction>, Vec<RejectedAction>) {
    let mut accepted = Vec::with_capacity(actions.len());
    let mut rejected = Vec::new();
    let mut direct_inbox_count = 0usize;

    for action in actions {
        match scope_single_action(bound, &action) {
            Ok(target_topic) => {
                let scoped = ScopedAction {
                    namespace: bound.namespace.clone(),
                    actor: bound.qualified_agent_id.clone(),
                    target_topic,
                    action,
                };
                if scoped.is_direct_inbox_emit() {
                    direct_inbox_count += 1;
                }
                accepted.push(scoped);
            }
            Err(reason) => rejected.push(RejectedAction {
                namespace: bound.namespace.clone(),
                action,
                reason,
            }),
        }
    }

    if direct_inbox_count > MAX_DIRECT_INBOX_FANOUT {
        let reason = format!(
            "direct inbox fan-out {direct_inbox_count} exceeds maximum {MAX_DIRECT_INBOX_FANOUT} per batch; publish wider broadcasts to a shared channel:<id> topic"
        );
        for scoped in accepted.drain(..) {
            rejected.push(RejectedAction {
                namespace: scoped.namespace,
                action: scoped.action,
                reason: reason.clone(),
            });
        }
    }

    (accepted, rejected)
}

struct BoundEntry {
    bound: BoundProtocol,
    protocol: Arc<dyn Protocol>,
    initial_since_seq: u64,
}

#[derive(Default)]
struct CursorState {
    /// Per `(namespace, exact_event_topic)` cursor so sharded `<ns>.*` topics do not
    /// clobber one another's sequence numbers.
    topic_cursors: BTreeMap<(String, String), u64>,
    /// Per `(namespace, subscription_string)` cursor used to build SSE `since=` URLs.
    sub_cursors: BTreeMap<(String, String), u64>,
    /// Explicit floor per `namespace` for unseen `<ns>.*` topics (updated only by `set_cursor`).
    wildcard_floors: BTreeMap<String, u64>,
}

struct MatchedCandidate {
    bound: BoundProtocol,
    protocol: Arc<dyn Protocol>,
    matched_subs: Vec<String>,
    deliver_to_inbox: bool,
}

/// Host binder managing one or more namespaced [`Protocol`] bindings, their exact
/// `inbox:<ns>:<agent_id>` / `channel:<id>` (and optional `<ns>.*`) subscriptions,
/// per-topic cursors, and scoped event routing.
#[derive(Default)]
pub struct InboxBinder {
    entries: Vec<BoundEntry>,
    cursors: Mutex<CursorState>,
    store: Option<Arc<dyn StoreBackend>>,
}

impl InboxBinder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an [`InboxBinder`] carrying a host-injected [`StoreBackend`] for
    /// in-process protocols registered via [`Self::bind_with_store`].
    pub fn with_store(store: Arc<dyn StoreBackend>) -> Self {
        Self {
            store: Some(store),
            ..Self::default()
        }
    }

    /// Attaches or replaces the host-injected [`StoreBackend`].
    pub fn set_store(&mut self, store: Arc<dyn StoreBackend>) {
        self.store = Some(store);
    }

    /// Returns the host-injected [`StoreBackend`], if configured.
    pub fn store(&self) -> Option<&Arc<dyn StoreBackend>> {
        self.store.as_ref()
    }

    fn prepare_bind(&self, opts: &BindOptions) -> Result<BTreeSet<SubscriptionTopic>, String> {
        let channels = opts.validate()?;
        if self.entries.iter().any(|e| e.bound.namespace == opts.namespace) {
            return Err(format!(
                "protocol namespace '{}' is already bound",
                opts.namespace
            ));
        }
        Ok(channels)
    }

    fn finish_bind(
        &mut self,
        opts: BindOptions,
        channels: BTreeSet<SubscriptionTopic>,
        binding: Binding,
        protocol: Arc<dyn Protocol>,
    ) -> Result<BoundProtocol, String> {
        let qualified_agent_id = binding.agent_id.qualified(&opts.namespace)?;
        let inbox_topic = binding.agent_id.inbox_topic(&opts.namespace)?;
        let mut subscriptions = Vec::with_capacity(1 + usize::from(opts.subscribe_coordinator) + channels.len());
        subscriptions.push(SubscriptionTopic::Inbox {
            namespace: opts.namespace.clone(),
            agent_id: binding.agent_id.clone(),
        });
        if opts.subscribe_coordinator {
            subscriptions.push(SubscriptionTopic::NamespaceWildcard {
                namespace: opts.namespace.clone(),
            });
        }
        subscriptions.extend(channels);

        {
            let mut cursors = lock_or_recover(&self.cursors);
            for sub in &subscriptions {
                let key = (opts.namespace.clone(), sub.as_topic_string());
                cursors.sub_cursors.insert(key.clone(), opts.initial_since_seq);
                if sub.delivers_to_inbox() {
                    cursors.topic_cursors.insert(key, opts.initial_since_seq);
                }
            }
        }

        let bound = BoundProtocol {
            namespace: opts.namespace,
            trust_ring: opts.trust_ring,
            qualified_agent_id,
            inbox_topic,
            binding,
            subscriptions,
            allowed_emit_channels: opts.allowed_emit_channels,
            emit_allow: opts.emit_allow,
        };
        self.entries.push(BoundEntry {
            bound: bound.clone(),
            protocol,
            initial_since_seq: opts.initial_since_seq,
        });
        Ok(bound)
    }

    /// Synchronously validates `opts`, calls `protocol.bind()`, and registers subscriptions.
    pub fn bind(
        &mut self,
        opts: BindOptions,
        protocol: Arc<dyn Protocol>,
    ) -> Result<BoundProtocol, String> {
        let channels = self.prepare_bind(&opts)?;
        let binding = protocol.bind();
        self.finish_bind(opts, channels, binding, protocol)
    }

    /// Runs `protocol.bind()` on `tokio::task::spawn_blocking` so durable protocols
    /// performing blocking I/O never stall the async executor (`specs/packages.md` §2.4).
    pub async fn bind_async(
        &mut self,
        opts: BindOptions,
        protocol: Arc<dyn Protocol>,
    ) -> Result<BoundProtocol, String> {
        let channels = self.prepare_bind(&opts)?;
        let proto = Arc::clone(&protocol);
        let binding = tokio::task::spawn_blocking(move || proto.bind())
            .await
            .map_err(|err| format!("protocol '{}' bind task failed: {err}", opts.namespace))?;
        self.finish_bind(opts, channels, binding, protocol)
    }

    /// Constructs and binds an in-process [`Protocol`] by injecting this
    /// binder's configured `Arc<dyn StoreBackend>` (`specs/packages.md`).
    pub fn bind_with_store<F>(
        &mut self,
        opts: BindOptions,
        factory: F,
    ) -> Result<BoundProtocol, String>
    where
        F: FnOnce(Arc<dyn StoreBackend>) -> Result<Arc<dyn Protocol>, String>,
    {
        let store = self
            .store
            .as_ref()
            .cloned()
            .ok_or_else(|| {
                format!(
                    "cannot bind store-backed protocol '{}': InboxBinder has no injected StoreBackend",
                    opts.namespace
                )
            })?;
        let _ = self.prepare_bind(&opts)?;
        let protocol = factory(store)?;
        self.bind(opts, protocol)
    }

    /// Async counterpart to [`Self::bind_with_store`], running `protocol.bind()`
    /// on `tokio::task::spawn_blocking`.
    pub async fn bind_with_store_async<F>(
        &mut self,
        opts: BindOptions,
        factory: F,
    ) -> Result<BoundProtocol, String>
    where
        F: FnOnce(Arc<dyn StoreBackend>) -> Result<Arc<dyn Protocol>, String>,
    {
        let store = self
            .store
            .as_ref()
            .cloned()
            .ok_or_else(|| {
                format!(
                    "cannot bind store-backed protocol '{}': InboxBinder has no injected StoreBackend",
                    opts.namespace
                )
            })?;
        let _ = self.prepare_bind(&opts)?;
        let protocol = factory(store)?;
        self.bind_async(opts, protocol).await
    }

    /// Loads a `PROTOCOL.md` file into [`MarkdownProtocol`] and binds it under `opts`.
    pub fn bind_markdown_file(
        &mut self,
        opts: BindOptions,
        path: &Path,
        agent_id: AgentId,
    ) -> Result<BoundProtocol, String> {
        let proto = MarkdownProtocol::load_file_with_ring(
            opts.namespace.clone(),
            opts.trust_ring,
            path,
            agent_id,
        )
        .map_err(|err| err.to_string())?;
        self.bind(opts, Arc::new(proto))
    }

    /// Attaches an exact `channel:<id>` broadcast topic starting at cursor `0`,
    /// leaving the protocol's [`Binding`] unchanged.
    pub fn attach_channel(&mut self, namespace: &str, channel_topic: &str) -> Result<(), String> {
        self.attach_channel_since(namespace, channel_topic, 0)
    }

    /// Attaches an exact `channel:<id>` broadcast topic starting at `since_seq`.
    pub fn attach_channel_since(
        &mut self,
        namespace: &str,
        channel_topic: &str,
        since_seq: u64,
    ) -> Result<(), String> {
        let channel = SubscriptionTopic::parse_channel(channel_topic)?;
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.bound.namespace == namespace)
            .ok_or_else(|| format!("protocol namespace '{namespace}' is not bound"))?;
        if entry.bound.subscriptions.contains(&channel) {
            return Ok(());
        }
        let key = (namespace.to_string(), channel.as_topic_string());
        entry.bound.subscriptions.push(channel);
        let mut cursors = lock_or_recover(&self.cursors);
        cursors.sub_cursors.insert(key.clone(), since_seq);
        cursors.topic_cursors.insert(key, since_seq);
        Ok(())
    }

    /// Detaches an exact `channel:<id>` topic from `namespace`. Returns `true` if removed.
    pub fn detach_channel(&mut self, namespace: &str, channel_topic: &str) -> Result<bool, String> {
        let channel = SubscriptionTopic::parse_channel(channel_topic)?;
        let entry = self
            .entries
            .iter_mut()
            .find(|e| e.bound.namespace == namespace)
            .ok_or_else(|| format!("protocol namespace '{namespace}' is not bound"))?;
        let before = entry.bound.subscriptions.len();
        entry.bound.subscriptions.retain(|s| s != &channel);
        let removed = entry.bound.subscriptions.len() != before;
        if removed {
            let key = (namespace.to_string(), channel.as_topic_string());
            let mut cursors = lock_or_recover(&self.cursors);
            cursors.sub_cursors.remove(&key);
            cursors.topic_cursors.remove(&key);
        }
        Ok(removed)
    }

    pub fn bindings(&self) -> Vec<&BoundProtocol> {
        self.entries.iter().map(|e| &e.bound).collect()
    }

    pub fn binding(&self, namespace: &str) -> Option<&BoundProtocol> {
        self.entries
            .iter()
            .find(|e| e.bound.namespace == namespace)
            .map(|e| &e.bound)
    }

    /// Returns all unique subscription topic strings across bound protocols, sorted.
    pub fn subscriptions(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for entry in &self.entries {
            for sub in &entry.bound.subscriptions {
                set.insert(sub.as_topic_string());
            }
        }
        set.into_iter().collect()
    }

    /// Returns the replay-safe (minimum across bound subscribers) cursor for `topic`.
    pub fn cursor(&self, topic: &str) -> u64 {
        let cursors = lock_or_recover(&self.cursors);
        if let Some(min_sub) = cursors
            .sub_cursors
            .iter()
            .filter(|((_, t), _)| t == topic)
            .map(|(_, &seq)| seq)
            .min()
        {
            return min_sub;
        }
        cursors
            .topic_cursors
            .iter()
            .filter(|((_, t), _)| t == topic)
            .map(|(_, &seq)| seq)
            .min()
            .unwrap_or(0)
    }

    /// Sets the cursor for `topic` on every bound protocol subscribed to it.
    pub fn set_cursor(&self, topic: &str, seq: u64) -> Result<(), String> {
        let parsed = SubscriptionTopic::parse(topic)?;
        let canon = parsed.as_topic_string();
        let mut matched_any = false;
        let mut cursors = lock_or_recover(&self.cursors);
        for entry in &self.entries {
            if entry.bound.subscriptions.contains(&parsed) {
                matched_any = true;
                let key = (entry.bound.namespace.clone(), canon.clone());
                cursors.sub_cursors.insert(key.clone(), seq);
                if parsed.delivers_to_inbox() {
                    cursors.topic_cursors.insert(key, seq);
                } else {
                    let ns = &entry.bound.namespace;
                    cursors
                        .topic_cursors
                        .retain(|(k_ns, t), _| !(k_ns == ns && parsed.matches_event_topic(t)));
                    cursors.wildcard_floors.insert(ns.clone(), seq);
                }
            }
        }
        if !matched_any {
            return Err(format!("topic '{canon}' is not currently subscribed"));
        }
        Ok(())
    }

    /// Returns replay-safe cursors for every active subscription topic.
    pub fn cursors(&self) -> BTreeMap<String, u64> {
        self.subscriptions()
            .into_iter()
            .map(|topic| {
                let seq = self.cursor(&topic);
                (topic, seq)
            })
            .collect()
    }

    /// Formats `/api/v1/events?topic=<topic>&since=<last_seq>` for one subscribed topic.
    pub fn sse_path_for_topic(&self, topic: &str) -> Result<String, String> {
        let parsed = SubscriptionTopic::parse(topic)?;
        let canon = parsed.as_topic_string();
        if !self
            .entries
            .iter()
            .any(|e| e.bound.subscriptions.contains(&parsed))
        {
            return Err(format!("topic '{canon}' is not currently subscribed"));
        }
        format_events_sse_path(std::slice::from_ref(&canon), self.cursor(&canon))
    }

    /// Formats `/api/v1/events?topic=...&since=<min_seq>` across all active subscriptions.
    pub fn sse_path(&self) -> Result<String, String> {
        let topics = self.subscriptions();
        let since = topics.iter().map(|t| self.cursor(t)).min().unwrap_or(0);
        format_events_sse_path(&topics, since)
    }

    /// Freezes the combined `system[1]` instructions and tool specs in bind order.
    pub fn frozen_epoch_prefix(&self) -> EpochPromptPrefix {
        let mut pinned_instructions = String::new();
        let mut tools = Vec::new();
        let mut qualified_agent_ids = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            append_system_prompt(&mut pinned_instructions, &entry.bound.binding.pinned_instructions);
            tools.extend(entry.bound.binding.tools.iter().cloned());
            qualified_agent_ids.push(entry.bound.qualified_agent_id.clone());
        }
        EpochPromptPrefix {
            pinned_instructions,
            tools,
            qualified_agent_ids,
        }
    }

    fn select_candidates(&self, event: &Event) -> Result<(Vec<MatchedCandidate>, bool), String> {
        if event.topic.is_empty()
            || event.topic.len() > MAX_TOPIC_LEN
            || event.topic.contains('*')
            || event
                .topic
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(format!("malformed event topic '{}'", event.topic));
        }
        let cursors = lock_or_recover(&self.cursors);
        let mut candidates = Vec::new();
        let mut any_topic_match = false;
        for entry in &self.entries {
            let mut matched_subs = Vec::new();
            let mut deliver_to_inbox = false;
            for sub in &entry.bound.subscriptions {
                if sub.matches_event_topic(&event.topic) {
                    matched_subs.push(sub.as_topic_string());
                    if sub.delivers_to_inbox() {
                        deliver_to_inbox = true;
                    }
                }
            }
            if matched_subs.is_empty() {
                continue;
            }
            any_topic_match = true;
            let floor = cursors
                .wildcard_floors
                .get(&entry.bound.namespace)
                .copied()
                .unwrap_or(entry.initial_since_seq);
            let last_seq = cursors
                .topic_cursors
                .get(&(entry.bound.namespace.clone(), event.topic.clone()))
                .copied()
                .unwrap_or(floor);
            if event.seq <= last_seq {
                continue;
            }
            candidates.push(MatchedCandidate {
                bound: entry.bound.clone(),
                protocol: Arc::clone(&entry.protocol),
                matched_subs,
                deliver_to_inbox,
            });
        }
        let skipped_stale = any_topic_match && candidates.is_empty();
        Ok((candidates, skipped_stale))
    }

    fn advance_cursors(&self, candidates: &[MatchedCandidate], event: &Event) {
        let mut cursors = lock_or_recover(&self.cursors);
        for cand in candidates {
            let t_key = (cand.bound.namespace.clone(), event.topic.clone());
            cursors
                .topic_cursors
                .entry(t_key)
                .and_modify(|cur| *cur = (*cur).max(event.seq))
                .or_insert(event.seq);
            for sub in &cand.matched_subs {
                let s_key = (cand.bound.namespace.clone(), sub.clone());
                cursors
                    .sub_cursors
                    .entry(s_key)
                    .and_modify(|cur| *cur = (*cur).max(event.seq))
                    .or_insert(event.seq);
            }
        }
    }

    fn record_candidate_result(
        outcome: &mut RouteOutcome,
        cand: &MatchedCandidate,
        event: &Event,
        raw_actions: Vec<Action>,
    ) {
        outcome.matched_namespaces.push(cand.bound.namespace.clone());
        if cand.deliver_to_inbox {
            outcome.inbox_deliveries.push(InboxDelivery {
                namespace: cand.bound.namespace.clone(),
                target_agent: cand.bound.binding.agent_id.clone(),
                inbox_topic: cand.bound.inbox_topic.clone(),
                matched_topic: event.topic.clone(),
                event: event.clone(),
            });
        }
        let (accepted, rejected) = validate_protocol_actions(&cand.bound, raw_actions);
        outcome.actions.extend(accepted);
        outcome.rejected_actions.extend(rejected);
    }

    /// Synchronously routes `event` to all matching non-stale bound protocols, validates
    /// returned actions, and advances per-topic cursors.
    pub fn route_event(&self, event: &Event) -> Result<RouteOutcome, String> {
        let (candidates, skipped_stale) = self.select_candidates(event)?;
        let mut outcome = RouteOutcome {
            skipped_stale,
            ..Default::default()
        };
        for cand in &candidates {
            let raw_actions = cand.protocol.on(event);
            Self::record_candidate_result(&mut outcome, cand, event, raw_actions);
        }
        self.advance_cursors(&candidates, event);
        Ok(outcome)
    }

    async fn route_event_async_uncommitted(
        &self,
        event: &Event,
    ) -> Result<(Vec<MatchedCandidate>, RouteOutcome), String> {
        let (candidates, skipped_stale) = self.select_candidates(event)?;
        let mut outcome = RouteOutcome {
            skipped_stale,
            ..Default::default()
        };
        for cand in &candidates {
            let proto = Arc::clone(&cand.protocol);
            let ev = event.clone();
            let raw_actions = tokio::task::spawn_blocking(move || proto.on(&ev))
                .await
                .map_err(|err| {
                    format!("protocol '{}' on() task failed: {err}", cand.bound.namespace)
                })?;
            Self::record_candidate_result(&mut outcome, cand, event, raw_actions);
        }
        Ok((candidates, outcome))
    }

    /// Routes `event` by running each matched `protocol.on(&event)` on
    /// `tokio::task::spawn_blocking`, advancing cursors only after all callbacks complete.
    pub async fn route_event_async(&self, event: &Event) -> Result<RouteOutcome, String> {
        let (candidates, outcome) = self.route_event_async_uncommitted(event).await?;
        self.advance_cursors(&candidates, event);
        Ok(outcome)
    }

    /// Routes `event` asynchronously and enqueues matching deliveries whose `inbox_topic`
    /// equals `queue.topic()` onto `queue` before advancing cursors (so failed enqueues
    /// remain retryable).
    pub async fn route_into_queue(
        &self,
        event: &Event,
        queue: &dyn InboxQueue,
        now_ms: i64,
    ) -> Result<RouteOutcome, String> {
        let (candidates, outcome) = self.route_event_async_uncommitted(event).await?;
        for delivery in &outcome.inbox_deliveries {
            if delivery.inbox_topic == queue.topic() {
                queue
                    .enqueue(delivery.to_wake_item(now_ms))
                    .await
                    .map_err(|err| err.to_string())?;
            }
        }
        self.advance_cursors(&candidates, event);
        Ok(outcome)
    }

    /// Partitions validated [`ScopedAction`]s into `CommitOp::EmitEvent`s
    /// (`Send`/`Emit`) and dispatches `Spawn`, `Cancel`, and `Schedule` to
    /// `dispatcher`.
    pub fn dispatch_actions(
        &self,
        actions: &[ScopedAction],
        dispatcher: &dyn ProtocolActionDispatcher,
    ) -> Result<ActionDispatchReport, String> {
        let mut report = ActionDispatchReport::default();
        for scoped in actions {
            if let Some(op) = scoped.to_commit_op() {
                report.commit_ops.push(op);
                continue;
            }
            match &scoped.action {
                Action::Spawn { scope_id, spec } => {
                    dispatcher.dispatch_spawn(
                        &scoped.namespace,
                        &scoped.actor,
                        scope_id,
                        spec,
                    )?;
                    report.spawned += 1;
                }
                Action::Cancel { target, reason } => {
                    dispatcher.dispatch_cancel(
                        &scoped.namespace,
                        &scoped.actor,
                        target,
                        reason,
                    )?;
                    report.cancelled += 1;
                }
                Action::Schedule {
                    timer_id,
                    at_ms,
                    topic,
                    payload,
                } => {
                    dispatcher.dispatch_schedule(
                        &scoped.namespace,
                        timer_id,
                        *at_ms,
                        topic,
                        payload,
                    )?;
                    report.scheduled += 1;
                }
                Action::Send { .. } | Action::Emit { .. } => {
                    return Err(format!(
                        "validated Send/Emit action for '{}' missing target_topic",
                        scoped.namespace
                    ));
                }
            }
        }
        Ok(report)
    }

    /// Synchronously routes `event` and dispatches resulting `Spawn`/`Cancel`/
    /// `Schedule` actions before advancing cursors (so failed dispatches remain
    /// retryable).
    pub fn route_and_dispatch(
        &self,
        event: &Event,
        dispatcher: &dyn ProtocolActionDispatcher,
    ) -> Result<(RouteOutcome, ActionDispatchReport), String> {
        let (candidates, skipped_stale) = self.select_candidates(event)?;
        let mut outcome = RouteOutcome {
            skipped_stale,
            ..Default::default()
        };
        for cand in &candidates {
            let raw_actions = cand.protocol.on(event);
            Self::record_candidate_result(&mut outcome, cand, event, raw_actions);
        }
        let report = self.dispatch_actions(&outcome.actions, dispatcher)?;
        self.advance_cursors(&candidates, event);
        Ok((outcome, report))
    }

    /// Async counterpart to [`Self::route_and_dispatch`], advancing cursors
    /// only after `dispatcher` succeeds.
    pub async fn route_and_dispatch_async(
        &self,
        event: &Event,
        dispatcher: &dyn ProtocolActionDispatcher,
    ) -> Result<(RouteOutcome, ActionDispatchReport), String> {
        let (candidates, outcome) = self.route_event_async_uncommitted(event).await?;
        let report = self.dispatch_actions(&outcome.actions, dispatcher)?;
        self.advance_cursors(&candidates, event);
        Ok((outcome, report))
    }
}

//! Pure zero-I/O store watch filter ([`StoreWatchFilter`], [`TagPredicate`]), event matching,
//! [`WakeOrigin`] provenance stamping, `<system-reminder>` preview formatting, and bounded
//! `watch_since_backend` scanning over `&dyn StoreBackend`.

use super::backend::StoreBackend;
use super::helpers::DEFAULT_STORE_ALIAS;
use super::seam::{StoreBackendExt, StoreProfile};
use super::wire::{
    canonical_caller_principal, extend_unique, is_agent_principal, is_human_principal,
    is_store_principal, opt_trimmed, Caller, CommitProvenance, EventsPageQuery, Handle, StoreEvent,
    StoreEventKind, StoreNotification, StoreSubscription, WatchFilter,
};
use super::STORE_META_NODE_ID;
use crate::{lock_or_recover, Event};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

// ── Pure watcher constants & callback aliases ─────────────────────────────────────────────────

/// Default `Event::kind` emitted by store event-stream watchers.
pub const DEFAULT_STORE_EVENT_KIND: &str = "store.event";

/// Event kind matching the turn driver's mid-turn steer primitive.
pub const STEER_EVENT_KIND: &str = "steer";

/// Out-of-band `Event::meta` key carrying host/watcher-stamped [`WakeOrigin`].
pub const META_WAKE_ORIGIN_KEY: &str = "wake_origin";

/// Maximum Unicode scalar values retained in a mid-turn `<system-reminder>` preview body.
pub const MAX_PREVIEW_CHARS: usize = 150;

const MAX_PREVIEW_META_CHARS: usize = 128;
const MAX_REUSED_PREVIEW_BYTES: usize = 2048;
const SYSTEM_REMINDER_OPEN: &str = "<system-reminder>\n";
const SYSTEM_REMINDER_CLOSE: &str = "\n</system-reminder>";
const PREVIEW_HINT: &str = "Read the full event or node from the store if truncated.";

/// Predicate deciding whether a [`StoreEvent`] is urgent for `principal`.
pub type UrgentEventPredicate = Arc<dyn Fn(&StoreEvent, &str) -> bool + Send + Sync>;

/// Predicate deciding whether a [`StoreEvent`] is a lifecycle control signal.
pub type ControlEventPredicate = Arc<dyn Fn(&StoreEvent) -> bool + Send + Sync>;

/// Backend-scoped callback resolving canonical node tags for a `node_id`.
pub type BackendNodeTagLookup =
    Arc<dyn Fn(&dyn StoreBackend, &str) -> Result<Vec<String>, String> + Send + Sync>;

// ── `WakeProvenance` & `WakeOrigin` out-of-band envelope stamping ─────────────────────────────

/// Provenance classification stamped out-of-band on [`WakeOrigin`] (`specs/multi-user.md`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WakeProvenance {
    Directive,
    #[default]
    Request,
    UntrustedData,
}

impl WakeProvenance {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Directive => "directive",
            Self::Request => "request",
            Self::UntrustedData => "untrusted_data",
        }
    }

    const fn to_commit(self) -> CommitProvenance {
        match self {
            Self::Directive => CommitProvenance::Directive,
            Self::Request => CommitProvenance::Request,
            Self::UntrustedData => CommitProvenance::UntrustedData,
        }
    }

    const fn from_commit(prov: CommitProvenance) -> Self {
        match prov {
            CommitProvenance::Directive => Self::Directive,
            CommitProvenance::Request => Self::Request,
            CommitProvenance::UntrustedData => Self::UntrustedData,
        }
    }

    /// Clamps this provenance tier downward (never upward) to at most `ceil`.
    pub fn clamp_down(self, ceil: CommitProvenance) -> Self {
        Self::from_commit(self.to_commit().min(ceil))
    }
}

/// Immutable out-of-band envelope provenance stamped on watcher-emitted events
/// (`Event::meta["wake_origin"]`; `specs/multi-user.md`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WakeOrigin {
    pub store_alias: String,
    pub store_uid: String,
    pub seq: u64,
    pub recipient_principal: String,
    pub initiating_principal: String,
    pub provenance: WakeProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partition_key: Option<String>,
    #[serde(default)]
    pub origin_remote: bool,
    #[serde(default)]
    pub origin_profile: String,
    #[serde(default)]
    pub urgent: bool,
    #[serde(default)]
    pub primary: bool,
}

/// Stamps `origin` into `ev.meta["wake_origin"]` without disturbing any existing `Event::meta` keys.
pub fn stamp_wake_origin(mut ev: Event, origin: &WakeOrigin) -> Event {
    if !ev.meta.is_object() {
        ev.meta = Value::Object(Map::new());
    }
    if let (Some(obj), Ok(val)) = (ev.meta.as_object_mut(), serde_json::to_value(origin)) {
        obj.insert(META_WAKE_ORIGIN_KEY.into(), val);
    }
    ev
}

/// Reads an out-of-band [`WakeOrigin`] from `ev.meta["wake_origin"]`, if present and valid.
pub fn read_wake_origin(ev: &Event) -> Option<WakeOrigin> {
    ev.meta
        .get(META_WAKE_ORIGIN_KEY)
        .and_then(|v| serde_json::from_value::<WakeOrigin>(v.clone()).ok())
}

fn resolve_initiating_principal(ev: &StoreEvent) -> String {
    if is_store_principal(&ev.actor) {
        for key in ["actor", "author"] {
            if let Some(s) = opt_trimmed(ev.payload.get(key).and_then(Value::as_str)) {
                return s;
            }
        }
    }
    ev.actor.clone()
}

fn parse_declared_provenance(val: &Value) -> Option<CommitProvenance> {
    match val.get("provenance") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            Some(CommitProvenance::parse(s).unwrap_or(CommitProvenance::UntrustedData))
        }
        Some(_) => Some(CommitProvenance::UntrustedData),
    }
}

fn payload_provenance_ceiling(payload: &Value) -> Option<CommitProvenance> {
    let mut ceil = parse_declared_provenance(payload);
    if let Some(items) = payload.get("items").and_then(Value::as_array) {
        for item in items {
            if let Some(item_prov) = parse_declared_provenance(item) {
                ceil = Some(ceil.map_or(item_prov, |cur| cur.min(item_prov)));
            }
        }
    }
    ceil
}

fn classify_wake_provenance(
    initiating_principal: &str,
    profile: StoreProfile,
    payload: &Value,
) -> WakeProvenance {
    let base = if profile.is_personal() && is_human_principal(initiating_principal) {
        WakeProvenance::Directive
    } else if is_human_principal(initiating_principal) || is_agent_principal(initiating_principal) {
        WakeProvenance::Request
    } else {
        WakeProvenance::UntrustedData
    };
    payload_provenance_ceiling(payload).map_or(base, |ceil| base.clamp_down(ceil))
}

/// Host-resolved attachment metadata used by [`build_wake_origin_for_profile`].
#[derive(Debug, Clone, Copy)]
pub struct WakeOriginContext<'a> {
    pub store_alias: Option<&'a str>,
    pub store_uid: &'a str,
    pub recipient_principal: &'a str,
    pub primary: bool,
    pub origin_remote: bool,
    pub profile: StoreProfile,
}

/// Constructs an immutable [`WakeOrigin`] for `ev` using a resolved [`StoreProfile`], clamping
/// non-primary attachments to [`StoreProfile::Shared`] and clamping provenance downward against
/// `payload["provenance"]` and `payload["items"][*]["provenance"]`.
pub fn build_wake_origin_for_profile(
    ev: &StoreEvent,
    ctx: WakeOriginContext<'_>,
    urgent: bool,
) -> WakeOrigin {
    let alias = opt_trimmed(ctx.store_alias).unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
    let recipient_principal = canonical_caller_principal(ctx.recipient_principal)
        .unwrap_or_else(|_| ctx.recipient_principal.trim().to_string());
    let initiating_principal = resolve_initiating_principal(ev);
    let profile = if ctx.primary { ctx.profile } else { StoreProfile::Shared };
    let provenance = classify_wake_provenance(&initiating_principal, profile, &ev.payload);
    let channel = opt_trimmed(ev.payload.get("channel").and_then(Value::as_str));
    let thread_id = opt_trimmed(ev.payload.get("thread_id").and_then(Value::as_str));
    WakeOrigin {
        store_alias: alias,
        store_uid: ctx.store_uid.to_string(),
        seq: ev.seq,
        recipient_principal,
        initiating_principal,
        provenance,
        channel,
        thread_id,
        partition_key: None,
        origin_remote: ctx.origin_remote,
        origin_profile: profile.as_str().to_string(),
        urgent,
        primary: ctx.primary,
    }
}

/// Constructs an immutable [`WakeOrigin`] for `ev` watched on `store_alias`.
pub fn build_wake_origin(
    ev: &StoreEvent,
    store_alias: Option<&str>,
    store_uid: &str,
    recipient_principal: &str,
    primary: bool,
    origin_remote: bool,
    urgent: bool,
) -> WakeOrigin {
    let profile =
        if primary && !origin_remote { StoreProfile::Personal } else { StoreProfile::Shared };
    build_wake_origin_for_profile(
        ev,
        WakeOriginContext {
            store_alias,
            store_uid,
            recipient_principal,
            primary,
            origin_remote,
            profile,
        },
        urgent,
    )
}

// ── Bounded `<system-reminder>` mid-turn preview formatting ───────────────────────────────────

/// Truncates `raw` (trimmed) to at most `max_chars` Unicode scalar values on a UTF-8 char
/// boundary, appending a single `'…'` when truncated. Returns `(text, was_truncated)`.
pub fn truncate_preview_chars(raw: &str, max_chars: usize) -> (String, bool) {
    let trimmed = raw.trim();
    if max_chars == 0 {
        return (String::new(), !trimmed.is_empty());
    }
    if trimmed.chars().nth(max_chars).is_none() {
        return (trimmed.to_string(), false);
    }
    let mut out: String = trimmed.chars().take(max_chars - 1).collect();
    out.push('…');
    (out, true)
}

fn extract_preview_body(payload: &Value) -> String {
    if let Some(s) = payload.as_str() {
        return s.to_string();
    }
    if payload.get("is_preview").and_then(Value::as_bool) == Some(true) {
        if let Some(inner) = payload
            .get("text")
            .and_then(Value::as_str)
            .filter(|t| t.len() <= MAX_REUSED_PREVIEW_BYTES)
            .and_then(|t| t.strip_prefix(SYSTEM_REMINDER_OPEN))
            .and_then(|t| t.strip_suffix(SYSTEM_REMINDER_CLOSE))
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.get("preview").and_then(Value::as_str).map(str::to_string))
        {
            return inner;
        }
    }
    const TEXT_KEYS: &[&str] =
        &["preview", "body", "text", "summary", "message", "title", "detail", "reason"];
    for src in [Some(payload), payload.get("payload"), payload.get("event")].into_iter().flatten()
    {
        for key in TEXT_KEYS {
            if let Some(s) = src.get(*key).and_then(Value::as_str).filter(|s| !s.trim().is_empty())
            {
                return s.to_string();
            }
        }
    }
    if payload.is_null() {
        String::new()
    } else {
        payload.to_string()
    }
}

fn bounded_meta(raw: &str) -> String {
    truncate_preview_chars(raw, MAX_PREVIEW_META_CHARS).0
}

/// Formats a [`StoreEvent`] into a bounded, UTF-8-safe `<system-reminder>` JSON preview whose
/// `preview` field is at most [`MAX_PREVIEW_CHARS`] characters, escaping `</` as `<\/`.
pub fn format_system_reminder_preview(
    ev: &StoreEvent,
    store_alias: Option<&str>,
) -> (String, bool) {
    let raw_body = extract_preview_body(&ev.payload);
    let (preview, body_truncated) = truncate_preview_chars(&raw_body, MAX_PREVIEW_CHARS);
    let truncated =
        body_truncated || ev.payload.get("truncated").and_then(Value::as_bool) == Some(true);
    let author = if is_store_principal(&ev.actor) {
        ev.payload
            .get("author")
            .or_else(|| ev.payload.get("actor"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&ev.actor)
    } else {
        &ev.actor
    };
    let mut obj = Map::new();
    obj.insert("type".into(), json!("STORE_EVENT"));
    obj.insert("seq".into(), json!(ev.seq));
    obj.insert("kind".into(), json!(bounded_meta(&ev.kind)));
    obj.insert("author".into(), json!(bounded_meta(author)));
    obj.insert("target".into(), json!(bounded_meta(&ev.target)));
    if let Some(alias) = opt_trimmed(store_alias) {
        obj.insert("store".into(), json!(bounded_meta(&alias)));
    }
    for key in ["channel", "thread_id", "post_id", "node_id", "parent_id", "reason", "created_at"]
    {
        if let Some(val) =
            ev.payload.get(key).and_then(Value::as_str).and_then(|s| opt_trimmed(Some(s)))
        {
            obj.insert(key.into(), json!(bounded_meta(&val)));
        }
    }
    if let Some(src_seq) = ev.payload.get("source_seq").and_then(Value::as_u64).filter(|&n| n > 0)
    {
        obj.insert("source_seq".into(), json!(src_seq));
    }
    if let Some(cnt) =
        ev.payload.get("coalesced_count").and_then(Value::as_u64).filter(|&n| n > 1)
    {
        obj.insert("coalesced_count".into(), json!(cnt));
    }
    obj.insert("preview".into(), json!(preview));
    obj.insert("truncated".into(), json!(truncated));
    obj.insert("hint".into(), json!(PREVIEW_HINT));
    let encoded = serde_json::to_string(&Value::Object(obj))
        .expect("preview JSON object serializes cleanly")
        .replace("</", "<\\/");
    (format!("{SYSTEM_REMINDER_OPEN}{encoded}{SYSTEM_REMINDER_CLOSE}"), truncated)
}

/// Builds a priority-1 mid-turn `steer` [`Event`] carrying a bounded `<system-reminder>` preview
/// (never attaching the raw `StoreEvent::payload`).
pub fn build_mid_turn_preview_event(ev: &StoreEvent, store_alias: Option<&str>) -> Event {
    let alias = opt_trimmed(store_alias);
    let (reminder, truncated) = format_system_reminder_preview(ev, alias.as_deref());
    let source = alias.as_deref().map_or_else(
        || format!("store:{}", ev.target),
        |a| format!("store:{a}:{}", ev.target),
    );
    let mut pl = json!({
        "source": source,
        "text": reminder,
        "turn": true,
        "seq": ev.seq,
        "kind": bounded_meta(&ev.kind),
        "actor": bounded_meta(&ev.actor),
        "target": bounded_meta(&ev.target),
        "is_preview": true,
        "truncated": truncated,
    });
    if let Some(ref a) = alias {
        pl["store"] = json!(a);
        pl["store_alias"] = json!(a);
    }
    Event::new(STEER_EVENT_KIND, pl).with_priority(1)
}

// ── `TagPredicate`, `StoreWatchFilter`, handle/target matching & bounded backend scan ─────────

fn norm_tag_list(xs: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for raw in xs {
        let t = raw.trim().to_ascii_lowercase();
        if !t.is_empty() && seen.insert(t.clone()) {
            out.push(t);
        }
    }
    out
}

fn push_unique_trimmed(out: &mut Vec<String>, raw: &str) {
    if let Some(s) = opt_trimmed(Some(raw)) {
        if !out.contains(&s) {
            out.push(s);
        }
    }
}

/// Tag filter supporting `all`, `any`, `none`, and case-insensitive `prefix` predicates.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TagPredicate {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub all: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub any: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub none: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

impl TagPredicate {
    pub fn is_empty(&self) -> bool {
        self.all.iter().all(|s| s.trim().is_empty())
            && self.any.iter().all(|s| s.trim().is_empty())
            && self.none.iter().all(|s| s.trim().is_empty())
            && self.prefix.as_deref().is_none_or(|p| p.trim().is_empty())
    }

    pub fn with_all(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.all = tags.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_any(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.any = tags.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_none(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.none = tags.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = opt_trimmed(Some(&prefix.into()));
        self
    }

    pub fn normalized(&self) -> Self {
        Self {
            all: norm_tag_list(&self.all),
            any: norm_tag_list(&self.any),
            none: norm_tag_list(&self.none),
            prefix: opt_trimmed(self.prefix.as_deref()).map(|p| p.to_ascii_lowercase()),
        }
    }

    pub fn matches(&self, tags: &[String]) -> bool {
        let norm = self.normalized();
        if norm.is_empty() {
            return true;
        }
        let have: BTreeSet<String> = norm_tag_list(tags).into_iter().collect();
        if norm.all.iter().any(|t| !have.contains(t)) {
            return false;
        }
        if !norm.any.is_empty() && !norm.any.iter().any(|t| have.contains(t)) {
            return false;
        }
        if norm.none.iter().any(|t| have.contains(t)) {
            return false;
        }
        if let Some(ref pfx) = norm.prefix {
            if !have.iter().any(|t| t.starts_with(pfx)) {
                return false;
            }
        }
        true
    }
}

/// Pure declarative filter over the monotonic `StoreEvent` stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreWatchFilter {
    pub targets: Vec<String>,
    pub kinds: Vec<String>,
    pub mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "TagPredicate::is_empty")]
    pub tags: TagPredicate,
    pub exclude_actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent_kinds: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub urgent_fields: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control_kinds: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_target_prefixes: Vec<String>,
}

impl StoreWatchFilter {
    pub fn with_tags(mut self, tags: TagPredicate) -> Self {
        self.tags = tags;
        self
    }

    pub fn with_urgent_kinds(mut self, kinds: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.urgent_kinds = Some(kinds.into_iter().map(Into::into).collect());
        self
    }

    pub fn with_urgent_fields(
        mut self,
        fields: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.urgent_fields = Some(fields.into_iter().map(Into::into).collect());
        self
    }

    pub fn with_control_kinds(
        mut self,
        kinds: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.control_kinds = Some(kinds.into_iter().map(Into::into).collect());
        self
    }

    pub fn with_exclude_target_prefixes(
        mut self,
        prefixes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.exclude_target_prefixes = prefixes.into_iter().map(Into::into).collect();
        self
    }

    pub fn is_control_event(&self, ev: &StoreEvent) -> bool {
        self.control_kinds.as_ref().is_some_and(|kinds| {
            kinds.iter().any(|k| {
                let k = k.trim();
                !k.is_empty() && ev.kind.eq_ignore_ascii_case(k)
            })
        })
    }

    pub fn is_urgent_event(&self, ev: &StoreEvent) -> bool {
        let k = ev.kind.trim().to_ascii_lowercase();
        if self
            .urgent_kinds
            .as_ref()
            .is_some_and(|ks| matches_urgent_kind(&k, ks.iter().map(String::as_str)))
        {
            return true;
        }
        self.urgent_fields
            .as_ref()
            .is_some_and(|fs| fs.iter().any(|f| ev.payload[f.as_str()].as_bool() == Some(true)))
    }

    /// Resolves the exact non-wildcard subscription [`Handle`] set for `self.targets`, returning
    /// `None` when empty or when `"*"` is present.
    pub fn subscribed_handles(&self) -> Option<Vec<Handle>> {
        let (wild, hs, _) = compiled_targets(&self.targets);
        (!wild && !hs.is_empty()).then_some(hs)
    }
}

fn push_event_handle(raw: &str, out: &mut BTreeSet<Handle>, wild: &mut bool) {
    match raw.trim() {
        "*" => *wild = true,
        "" => {}
        t => {
            out.insert(Handle::parse(t).unwrap_or_else(|_| Handle::Agent(t.into())));
        }
    }
}

/// Collects all [`Handle`]s touched by `ev`, honoring `isolated_edge_kinds` (which restrict
/// `edge.put`/`edge.deleted` delivery strictly to `node:<src>`).
pub fn collect_event_handles_isolated(
    ev: &StoreEvent,
    isolated_edge_kinds: &[String],
    out: &mut BTreeSet<Handle>,
    wild: &mut bool,
) {
    let p = &ev.payload;
    let is_isolated_edge = matches!(
        StoreEventKind::parse(&ev.kind),
        Some(StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted)
    ) && p["kind"]
        .as_str()
        .is_some_and(|k| isolated_edge_kinds.iter().any(|ik| ik == k));
    if is_isolated_edge {
        if let Some(src) = p["src"].as_str() {
            push_event_handle(&format!("node:{src}"), out, wild);
        }
        return;
    }
    match StoreEventKind::parse(&ev.kind) {
        Some(
            StoreEventKind::TablePut | StoreEventKind::TablePatch | StoreEventKind::TableDeleted,
        ) => {
            push_event_handle(&format!("node:{}", ev.target), out, wild);
        }
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            push_event_handle(&ev.target, out, wild);
            if let Some(id) = p["id"].as_str() {
                push_event_handle(&format!("node:{id}"), out, wild);
            }
        }
        _ => push_event_handle(&ev.target, out, wild),
    }
    for k in ["src", "dst", "principal"] {
        if let Some(s) = p[k].as_str() {
            push_event_handle(s, out, wild);
        }
    }
    if let Some(id) = p["node_id"].as_str() {
        push_event_handle(&format!("node:{id}"), out, wild);
    }
    for s in p["handles"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        push_event_handle(s, out, wild);
    }
}

/// Returns `true` when `ev` matches any handle in `handles` (or targets wildcard `"*"`).
pub fn event_matches_handles(ev: &StoreEvent, handles: &[Handle]) -> bool {
    event_matches_handles_isolated(ev, handles, &[])
}

/// Returns `true` when `ev` matches any handle in `handles`, honoring `isolated_edge_kinds`.
pub fn event_matches_handles_isolated(
    ev: &StoreEvent,
    handles: &[Handle],
    isolated_edge_kinds: &[String],
) -> bool {
    let (mut touched, mut wild) = (BTreeSet::new(), false);
    collect_event_handles_isolated(ev, isolated_edge_kinds, &mut touched, &mut wild);
    wild || handles.iter().any(|h| touched.contains(h))
}

fn targets_principal(target: &str, principal: &str) -> bool {
    let (t, p) = (target.trim(), principal.trim());
    !p.is_empty()
        && (t == p
            || t.strip_prefix("agent:") == Some(p)
            || p.strip_prefix("agent:") == Some(t))
}

/// Returns `true` when lowercase event kind `kind_lower` equals or ends with `.<pattern>` for any
/// non-empty pattern in `patterns`.
pub fn matches_urgent_kind<'a>(kind_lower: &str, mut patterns: impl Iterator<Item = &'a str>) -> bool {
    patterns.any(|raw| {
        let u = raw.trim().to_ascii_lowercase();
        !u.is_empty() && (kind_lower == u || kind_lower.ends_with(&format!(".{u}")))
    })
}

/// Returns `true` when urgent event `ev` targets wildcard `"*"`, `principal` directly (with or
/// without `"agent:"` prefix), or `ev.payload["principal"] == principal`.
pub fn urgent_targets_principal(ev: &StoreEvent, principal: &str) -> bool {
    let (p, t) = (principal.trim(), ev.target.trim());
    !p.is_empty()
        && (t == "*"
            || targets_principal(t, p)
            || opt_trimmed(ev.payload["principal"].as_str())
                .is_some_and(|pp| targets_principal(&pp, p)))
}

/// Extracts deduplicated candidate node IDs referenced by `ev.target` and `ev.payload`.
pub fn event_node_ids(ev: &StoreEvent) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let mut push = |raw: Option<&str>| {
        if let Some(id) = opt_trimmed(raw) {
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
    };
    if let Some(nid) = ev.target.trim().strip_prefix("node:") {
        push(Some(nid));
    } else if ev.kind.starts_with("node.") {
        push(Some(ev.target.trim()));
    }
    push(ev.payload["id"].as_str());
    push(ev.payload["node_id"].as_str());
    push(ev.payload["message_id"].as_str());
    out
}

/// Extracts normalized, deduplicated lowercase inline tags from `ev.payload["tags" | "added"]`.
pub fn event_inline_tags(ev: &StoreEvent) -> Vec<String> {
    let mut out = Vec::new();
    for key in ["tags", "added"] {
        if let Some(arr) = ev.payload[key].as_array() {
            for item in arr {
                if let Some(t) = opt_trimmed(item.as_str()) {
                    out.push(t.to_ascii_lowercase());
                }
            }
        }
    }
    norm_tag_list(&out)
}

fn compiled_targets(targets: &[String]) -> (bool, Vec<Handle>, Vec<String>) {
    let (mut wild, mut hs, mut bare) = (false, Vec::new(), Vec::new());
    for t in targets.iter().filter_map(|s| opt_trimmed(Some(s))) {
        if t == "*" {
            wild = true;
        } else if let Ok(h) = Handle::parse(&t) {
            extend_unique(&mut hs, [h]);
            if let Some(v) = t.strip_prefix("agent:").or_else(|| t.strip_prefix("role:")) {
                push_unique_trimmed(&mut bare, v);
            }
        } else {
            push_unique_trimmed(&mut bare, &t);
            extend_unique(&mut hs, [Handle::Agent(t.clone()), Handle::Role(t)]);
        }
    }
    (wild, hs, bare)
}

fn is_self_node_put(ev: &StoreEvent, principal: &str) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        && targets_principal(&ev.actor, principal)
        && targets_principal(&ev.target, principal)
}

fn event_touches_store_profile(target: &str) -> bool {
    target == STORE_META_NODE_ID
        || target.strip_prefix("node:") == Some(STORE_META_NODE_ID)
        || target.starts_with("store_members:")
}

/// Result of a bounded event-stream scan over a [`StoreBackend`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BackendWatchScan {
    pub events: Vec<StoreEvent>,
    pub cursor: u64,
    pub profile_dirty: bool,
}

/// Scans `backend` events after `since` (optionally bounded by `until_inclusive`) matching
/// `filter` or `is_control` for `caller`.
pub fn scan_watch_events_backend(
    backend: &dyn StoreBackend,
    caller: &Caller,
    filter: &StoreWatchFilter,
    tag_lookup: Option<&BackendNodeTagLookup>,
    since: u64,
    until_inclusive: Option<u64>,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<BackendWatchScan, String> {
    if filter.targets.is_empty()
        && filter.kinds.is_empty()
        && filter.mentions.is_empty()
        && filter.tags.is_empty()
    {
        let max_seq = match until_inclusive {
            Some(limit_seq) => limit_seq.max(since),
            None => backend.head_seq()?.max(since),
        };
        return Ok(BackendWatchScan { events: vec![], cursor: max_seq, profile_dirty: false });
    }
    let (p, (all_t, hs, bare)) = (&*caller.principal, compiled_targets(&filter.targets));
    let tr = |xs: &[String]| xs.iter().filter_map(|s| opt_trimmed(Some(s))).collect::<Vec<_>>();
    let (fk, fm) = (tr(&filter.kinds), tr(&filter.mentions));
    let isolated = backend.isolated_edge_kinds();
    let mut out = Vec::new();
    let mut cur = since;
    let mut profile_dirty = false;
    loop {
        let batch_limit = match until_inclusive {
            Some(limit_seq) => {
                if cur >= limit_seq {
                    break;
                }
                usize::try_from(limit_seq - cur).unwrap_or(5000).min(5000)
            }
            None => 5000,
        };
        let page_start = cur;
        let page = backend.query_events_page(&EventsPageQuery {
            since_seq: cur,
            max_seq: until_inclusive,
            limit: Some(batch_limit),
            ..Default::default()
        })?;
        let mut reached_limit = false;
        for ev in page.events {
            if until_inclusive.is_some_and(|limit_seq| ev.seq > limit_seq) {
                reached_limit = true;
                break;
            }
            if ev.seq > cur.saturating_add(1) {
                profile_dirty = true;
            }
            cur = ev.seq;
            let tgt = ev.target.trim();
            if event_touches_store_profile(tgt) {
                profile_dirty = true;
            }
            if filter
                .exclude_target_prefixes
                .iter()
                .any(|px| !px.is_empty() && tgt.starts_with(px.as_str()))
            {
                continue;
            }
            if is_control(&ev) && targets_principal(&ev.target, p) {
                out.push(ev);
                continue;
            }
            if filter
                .exclude_actor
                .as_deref()
                .is_some_and(|ex| targets_principal(&ev.actor, ex))
            {
                continue;
            }
            let tm = filter.targets.is_empty()
                || all_t
                || event_matches_handles_isolated(&ev, &hs, &isolated)
                || opt_trimmed(ev.payload["target"].as_str())
                    .is_some_and(|t| bare.iter().any(|b| b == &t))
                || targets_principal(&ev.target, p);
            if !tm {
                continue;
            }
            let km = fk.is_empty()
                || fk.iter().any(|k| ev.kind.to_ascii_lowercase().starts_with(k));
            let m = fm.is_empty() || {
                let s = format!("{} {}", ev.payload, ev.kind);
                fm.iter().any(|m| s.contains(m))
            };
            if !(km && m) {
                continue;
            }
            if !filter.tags.is_empty() {
                let mut ev_tags = event_inline_tags(&ev);
                let node_ids = event_node_ids(&ev);
                match tag_lookup {
                    Some(lookup) => {
                        for nid in &node_ids {
                            ev_tags.extend(lookup(backend, nid)?);
                        }
                    }
                    None => {
                        for nid in &node_ids {
                            if let Some(node) = backend.node_get(nid)? {
                                ev_tags.extend(node.tags);
                            }
                        }
                    }
                }
                if !filter.tags.matches(&ev_tags) {
                    continue;
                }
            }
            out.push(ev);
        }
        if !reached_limit {
            if let Some(next_seq) = page.next_seq {
                let adv = until_inclusive.map_or(next_seq, |lim| next_seq.min(lim));
                if adv > cur {
                    cur = adv;
                    profile_dirty = true;
                }
            }
        }
        if reached_limit || !page.has_more {
            break;
        }
        if cur <= page_start {
            return Err("events_page returned has_more=true without advancing cursor".into());
        }
    }
    Ok(BackendWatchScan { events: out, cursor: cur, profile_dirty })
}

/// Scans `backend` events after `since` matching `filter` for `caller`.
pub fn watch_since_backend(
    backend: &dyn StoreBackend,
    caller: &Caller,
    filter: &StoreWatchFilter,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    watch_since_with_tags_backend(backend, caller, filter, None, since)
}

/// Scans `backend` events after `since` matching `filter` for `caller` with optional `tag_lookup`.
pub fn watch_since_with_tags_backend(
    backend: &dyn StoreBackend,
    caller: &Caller,
    filter: &StoreWatchFilter,
    tag_lookup: Option<&BackendNodeTagLookup>,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    let scan = scan_watch_events_backend(backend, caller, filter, tag_lookup, since, None, |ev| {
        filter.is_control_event(ev)
    })?;
    Ok((scan.events, scan.cursor))
}

/// Returns `true` if any non-self-`node.put` event on `backend` in `(since, until_inclusive]`
/// matches `filter` or `is_control` for `caller`.
pub fn has_matching_event_between_backend(
    backend: &dyn StoreBackend,
    caller: &Caller,
    filter: &StoreWatchFilter,
    since: u64,
    until_inclusive: u64,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<bool, String> {
    if until_inclusive <= since {
        return Ok(false);
    }
    let scan = scan_watch_events_backend(
        backend,
        caller,
        filter,
        None,
        since,
        Some(until_inclusive),
        is_control,
    )?;
    Ok(scan.events.iter().any(|ev| !is_self_node_put(ev, &caller.principal)))
}

// ── In-memory filtered push pubsub hub (`PublishHub`, zero I/O) ───────────────────────────────

/// Push-wakeup predicate used by [`PublishHub::notify_events`]: suppresses filtered commits
/// before waking watchers in O(1) using inline `payload.tags` (keeping legacy `node.deleted`
/// events without inline `tags` conservative when `include_tags` is set).
fn may_wake_on_event(
    filter: &WatchFilter,
    ev: &StoreEvent,
    isolated_edge_kinds: &[String],
) -> bool {
    if matches!(StoreEventKind::parse(&ev.kind), Some(StoreEventKind::NodeDeleted))
        && ev.payload.get("tags").is_none()
        && !filter.include_tags.is_empty()
    {
        return filter.matches_prefixes_isolated(ev, isolated_edge_kinds);
    }
    filter.matches_event_with_context(ev, &[], isolated_edge_kinds)
}

struct SubSlot {
    handles: Vec<Handle>,
    all: bool,
    filter: Option<WatchFilter>,
    tx: mpsc::Sender<StoreNotification>,
}

#[derive(Default)]
struct PublishHubInner {
    subs: Vec<SubSlot>,
    isolated_edge_kinds: BTreeSet<String>,
    closed: bool,
}

/// Handle- and [`WatchFilter`]-filtered in-memory push pubsub fanout hub shared by Store backends.
#[derive(Default)]
pub struct PublishHub {
    inner: Mutex<PublishHubInner>,
}

impl PublishHub {
    pub fn subscribe(&self, handles: &[Handle], all: bool) -> StoreSubscription {
        self.subscribe_filtered(handles, all, None)
    }

    pub fn subscribe_filtered(
        &self,
        handles: &[Handle],
        all: bool,
        filter: Option<WatchFilter>,
    ) -> StoreSubscription {
        let mut hs = Vec::new();
        if !all {
            extend_unique(&mut hs, handles.iter().cloned());
        }
        let filter = filter.filter(|f| !f.is_empty());
        let (tx, rx) = mpsc::channel(1024);
        let mut inner = lock_or_recover(&self.inner);
        if !inner.closed {
            inner.subs.push(SubSlot {
                handles: hs,
                all,
                filter,
                tx,
            });
        }
        StoreSubscription::from_receiver(rx)
    }

    pub fn close(&self) {
        let mut inner = lock_or_recover(&self.inner);
        inner.closed = true;
        inner.subs.clear();
    }

    pub fn has_subscribers(&self) -> bool {
        let mut inner = lock_or_recover(&self.inner);
        inner.subs.retain(|x| !x.tx.is_closed());
        !inner.subs.is_empty()
    }

    pub fn notify(&self, head_seq: u64, touched: &BTreeSet<Handle>, wild: bool) {
        let mut inner = lock_or_recover(&self.inner);
        inner.subs.retain(|s| !s.tx.is_closed());
        for s in inner.subs.iter() {
            let m: Vec<_> = if s.all {
                touched.iter().cloned().collect()
            } else if wild {
                s.handles.clone()
            } else if touched.is_empty() {
                continue;
            } else {
                s.handles
                    .iter()
                    .filter(|h| touched.contains(*h))
                    .cloned()
                    .collect()
            };
            if s.all || !m.is_empty() {
                let _ = s.tx.try_send(StoreNotification {
                    head_seq,
                    matched_handles: m,
                });
            }
        }
    }

    pub fn isolate_edge_kind(&self, kind: &str) {
        let k = kind.trim();
        if !k.is_empty() {
            lock_or_recover(&self.inner)
                .isolated_edge_kinds
                .insert(k.to_string());
        }
    }

    pub fn isolated_edge_kinds(&self) -> Vec<String> {
        lock_or_recover(&self.inner)
            .isolated_edge_kinds
            .iter()
            .cloned()
            .collect()
    }

    pub fn notify_events(&self, head_seq: u64, events: &[StoreEvent]) {
        if events.is_empty() {
            return;
        }
        let isolated = self.isolated_edge_kinds();
        let per_event: Vec<(BTreeSet<Handle>, bool)> = events
            .iter()
            .map(|ev| {
                let (mut t, mut w) = (BTreeSet::new(), false);
                collect_event_handles_isolated(ev, &isolated, &mut t, &mut w);
                (t, w)
            })
            .collect();
        let mut all_touched = BTreeSet::new();
        let mut any_wild = false;
        for (t, w) in &per_event {
            all_touched.extend(t.iter().cloned());
            any_wild |= *w;
        }
        let mut inner = lock_or_recover(&self.inner);
        inner.subs.retain(|s| !s.tx.is_closed());
        for s in inner.subs.iter() {
            let Some(ref f) = s.filter else {
                let m: Vec<_> = if s.all {
                    all_touched.iter().cloned().collect()
                } else if any_wild {
                    s.handles.clone()
                } else if all_touched.is_empty() {
                    continue;
                } else {
                    s.handles
                        .iter()
                        .filter(|h| all_touched.contains(*h))
                        .cloned()
                        .collect()
                };
                if s.all || !m.is_empty() {
                    let _ = s.tx.try_send(StoreNotification {
                        head_seq,
                        matched_handles: m,
                    });
                }
                continue;
            };
            let mut f_touched = BTreeSet::new();
            let mut f_wild = false;
            let mut any_match = false;
            for (ev, (t, w)) in events.iter().zip(per_event.iter()) {
                if !may_wake_on_event(f, ev, &isolated) {
                    continue;
                }
                any_match = true;
                f_touched.extend(t.iter().cloned());
                f_wild |= *w;
            }
            if !any_match {
                continue;
            }
            let m: Vec<_> = if s.all {
                f_touched.iter().cloned().collect()
            } else if f_wild {
                s.handles.clone()
            } else if f_touched.is_empty() {
                continue;
            } else {
                s.handles
                    .iter()
                    .filter(|h| f_touched.contains(*h))
                    .cloned()
                    .collect()
            };
            if s.all || !m.is_empty() {
                let _ = s.tx.try_send(StoreNotification {
                    head_seq,
                    matched_handles: m,
                });
            }
        }
    }
}

pub fn notify_events(hub: &PublishHub, head_seq: u64, events: &[StoreEvent]) {
    hub.notify_events(head_seq, events);
}

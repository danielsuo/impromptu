//! Store event-stream watcher ([`StoreWatcher`]), filter matching, and [`StoreWatcherHooks`].

use crate::adapter::{
    caller_for_store_ctx, trusted_principal, trusted_store_entry, TRUSTED_STORES,
};
use crate::backend::{extend_unique, opt_trimmed, Caller, Handle, StoreEvent, StoreEventKind};
use crate::store::Store;
use impromptu_core::{Context, Event, EventQueue, Func, Input, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeSet,
    fmt,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

pub(crate) fn push_u(out: &mut Vec<String>, raw: &str) {
    extend_unique(out, opt_trimmed(Some(raw)));
}

pub trait StoreWatcherHooks: Send + Sync {
    fn cursor_get(&self, store: &Store, principal: &str) -> Result<Option<u64>, String>;
    fn cursor_set(&self, store: &Store, principal: &str, seq: u64) -> Result<(), String>;
    /// Advances the watch cursor to `seq`, passing the sequence numbers of any turn-triggering
    /// events (`payload.turn == true`) emitted in the same batch (empty for quiet-gap checkpoints,
    /// shutdown flushes, and non-turn/control/urgent-only batches).
    ///
    /// Defaults to calling [`Self::cursor_set`] immediately; turn-driven hooks may override this
    /// to defer persisting past `emitted_turn_seqs` until their turns finish.
    fn cursor_advance(
        &self,
        store: &Store,
        principal: &str,
        seq: u64,
        _emitted_turn_seqs: &[u64],
    ) -> Result<(), String> {
        self.cursor_set(store, principal, seq)
    }
    fn on_heartbeat(&self, store: &Store, principal: &str, interval_ms: i64);
}

pub const DEFAULT_STORE_EVENT_KIND: &str = "store.event";
/// Event kind matching the turn driver's mid-turn steer primitive (`TURN_STEER_EVENT`).
pub const STEER_EVENT_KIND: &str = "steer";
/// Maximum Unicode scalar values retained in a mid-turn `<system-reminder>` preview body.
pub const MAX_PREVIEW_CHARS: usize = 150;
const MAX_PREVIEW_META_CHARS: usize = 128;
const MAX_REUSED_PREVIEW_BYTES: usize = 2048;
const SYSTEM_REMINDER_OPEN: &str = "<system-reminder>\n";
const SYSTEM_REMINDER_CLOSE: &str = "\n</system-reminder>";
const PREVIEW_HINT: &str = "Read the full event or node from the store if truncated.";

pub type UrgentEventPredicate = Arc<dyn Fn(&StoreEvent, &str) -> bool + Send + Sync>;
pub type ControlEventPredicate = Arc<dyn Fn(&StoreEvent) -> bool + Send + Sync>;
pub type TurnActivePredicate = Arc<dyn Fn() -> bool + Send + Sync>;
/// Table-agnostic callback resolving canonical node tags for a `node_id`.
pub type NodeTagLookup = Arc<dyn Fn(&Store, &str) -> Result<Vec<String>, String> + Send + Sync>;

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
    // Unwrap an already-formatted preview's inner `preview` text to avoid double-wrapping
    // `<system-reminder>` tags while still emitting this event's authentic `seq` and `actor`.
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
    for src in [Some(payload), payload.get("payload"), payload.get("event")].into_iter().flatten() {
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
/// `preview` field is at most [`MAX_PREVIEW_CHARS`] characters. Escapes `</` as `<\/` (valid RFC
/// 8259 JSON) so untrusted payloads cannot break out of the `<system-reminder>` wrapper.
pub fn format_system_reminder_preview(
    ev: &StoreEvent,
    store_alias: Option<&str>,
) -> (String, bool) {
    let raw_body = extract_preview_body(&ev.payload);
    let (preview, body_truncated) = truncate_preview_chars(&raw_body, MAX_PREVIEW_CHARS);
    let truncated =
        body_truncated || ev.payload.get("truncated").and_then(Value::as_bool) == Some(true);
    let author = if crate::backend::is_store_principal(&ev.actor) {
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
    for key in ["channel", "thread_id", "post_id", "node_id", "parent_id", "reason", "created_at"] {
        if let Some(val) = ev.payload.get(key).and_then(Value::as_str).and_then(|s| opt_trimmed(Some(s))) {
            obj.insert(key.into(), json!(bounded_meta(&val)));
        }
    }
    if let Some(src_seq) = ev.payload.get("source_seq").and_then(Value::as_u64).filter(|&n| n > 0) {
        obj.insert("source_seq".into(), json!(src_seq));
    }
    if let Some(cnt) = ev.payload.get("coalesced_count").and_then(Value::as_u64).filter(|&n| n > 1) {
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

#[derive(Clone, Default)]
struct WatcherTurnTracker(Arc<Mutex<BTreeSet<String>>>);

impl WatcherTurnTracker {
    fn set_active(&self, key: &str, active: bool) {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if active {
            guard.insert(key.to_string());
        } else {
            guard.remove(key);
        }
    }

    fn is_active(&self, key: &str) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).contains(key)
    }
}

fn ensure_turn_tracker(ctx: &mut Context) -> WatcherTurnTracker {
    if let Some(existing) = ctx.extensions.get::<WatcherTurnTracker>() {
        return (*existing).clone();
    }
    let tracker = WatcherTurnTracker::default();
    ctx.extensions.insert(tracker.clone());
    let tr = tracker.clone();
    ctx.func(impromptu_core::annotate_contract(
        Func::on(
            "store_watcher.turn_tracker",
            ["turn.start", "turn.parked", "turn.resumed", "turn.done"],
            move |inp: Input, _| {
                let key = inp
                    .ctx
                    .as_ref()
                    .and_then(|c| {
                        let t = impromptu_turn::ContextTurnExt::trusted(c.as_ref());
                        opt_trimmed(t.get("spawn_id").and_then(Value::as_str))
                    })
                    .unwrap_or_default();
                let active = matches!(inp.event.kind.as_str(), "turn.start" | "turn.resumed");
                tr.set_active(&key, active);
                async { Ok(Output::default()) }
            },
        ),
        "Track active (non-parked) turn state per agent so StoreWatcher delivers mid-turn events as bounded steer previews.",
        &[],
        &[],
        &[],
        &[],
    ));
    tracker
}

/// Declarative tag predicate evaluated on canonicalized node tags (`all`, `any`, `none`, `prefix`).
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
}

fn def_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct StoreWatcherConfig {
    pub caller: Caller,
    pub filter: StoreWatchFilter,
    pub since_seq: Option<u64>,
    #[serde(default = "def_true")]
    pub turn: bool,
    #[serde(skip)]
    pub hooks: Option<Arc<dyn StoreWatcherHooks>>,
}

impl Default for StoreWatcherConfig {
    fn default() -> Self {
        Self {
            caller: Caller::default(),
            filter: StoreWatchFilter::default(),
            since_seq: None,
            turn: true,
            hooks: None,
        }
    }
}

impl fmt::Debug for StoreWatcherConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoreWatcherConfig")
            .field("caller", &self.caller)
            .field("filter", &self.filter)
            .field("since_seq", &self.since_seq)
            .field("turn", &self.turn)
            .field("hooks", &self.hooks.as_ref().map(|_| ".."))
            .finish()
    }
}

pub(crate) fn watcher_enabled_fields(
    w: bool,
    t: &[String],
    k: &[String],
    m: &[String],
    tags: &TagPredicate,
) -> bool {
    w || !t.is_empty() || !k.is_empty() || !m.is_empty() || !tags.is_empty()
}

pub(crate) fn effective_targets_for(
    principal: Option<&str>,
    role: Option<&str>,
    enabled: bool,
    watch_targets: &[String],
) -> Vec<String> {
    let (mut out, role_t) = (Vec::new(), opt_trimmed(role));
    let p = opt_trimmed(principal);
    if p.is_some() || role_t.is_some() || enabled {
        push_u(&mut out, &p.unwrap_or_else(|| "agent".into()));
    }
    if let Some(r) = role_t.as_deref() {
        push_u(&mut out, r);
    }
    for t in watch_targets {
        push_u(&mut out, t);
    }
    out
}

pub(crate) fn build_watcher_config(att: &crate::adapter::StoreAttachment) -> StoreWatcherConfig {
    let caller = att.caller();
    let scoped = att.watch_targets.is_empty()
        && (!att.watch_kinds.is_empty()
            || !att.watch_mentions.is_empty()
            || !att.watch_tags.is_empty());
    let filter = StoreWatchFilter {
        targets: if scoped {
            vec![]
        } else {
            att.effective_watch_targets()
        },
        kinds: att.watch_kinds.clone(),
        mentions: att.watch_mentions.clone(),
        tags: att.watch_tags.clone(),
        exclude_actor: att.exclude_self.then(|| caller.principal.clone()),
        ..Default::default()
    };
    StoreWatcherConfig {
        caller,
        filter,
        since_seq: att.since_seq,
        turn: att.turn.unwrap_or(true),
        hooks: None,
    }
}

fn compiled_targets(targets: &[String]) -> (bool, Vec<Handle>, Vec<String>) {
    let (mut wild, mut hs, mut bare) = (false, Vec::new(), Vec::new());
    for t in targets.iter().filter_map(|s| opt_trimmed(Some(s))) {
        if t == "*" {
            wild = true;
        } else if let Ok(h) = Handle::parse(&t) {
            extend_unique(&mut hs, [h]);
            if let Some(v) = t.strip_prefix("agent:").or_else(|| t.strip_prefix("role:")) {
                push_u(&mut bare, v);
            }
        } else {
            push_u(&mut bare, &t);
            extend_unique(&mut hs, [Handle::Agent(t.clone()), Handle::Role(t)]);
        }
    }
    (wild, hs, bare)
}

pub(crate) fn targets_principal(target: &str, principal: &str) -> bool {
    let (t, p) = (target.trim(), principal.trim());
    !p.is_empty()
        && (t == p
            || t.strip_prefix("agent:") == Some(p)
            || p.strip_prefix("agent:") == Some(t))
}

pub fn matches_urgent_kind<'a>(kind_lower: &str, mut patterns: impl Iterator<Item = &'a str>) -> bool {
    patterns.any(|raw| {
        let u = raw.trim().to_ascii_lowercase();
        !u.is_empty() && (kind_lower == u || kind_lower.ends_with(&format!(".{u}")))
    })
}

pub fn urgent_targets_principal(ev: &StoreEvent, principal: &str) -> bool {
    let (p, t) = (principal.trim(), ev.target.trim());
    !p.is_empty()
        && (t == "*"
            || targets_principal(t, p)
            || opt_trimmed(ev.payload["principal"].as_str())
                .is_some_and(|pp| targets_principal(&pp, p)))
}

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

pub fn watch_since(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    watch_since_with_tags(st, caller, f, None, since)
}

pub fn watch_since_with_tags(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    tag_lookup: Option<&NodeTagLookup>,
    since: u64,
) -> Result<(Vec<StoreEvent>, u64), String> {
    watch_since_with_control(st, caller, f, tag_lookup, since, |ev| {
        f.is_control_event(ev)
    })
}

fn is_self_node_put(ev: &StoreEvent, principal: &str) -> bool {
    ev.kind == StoreEventKind::NodePut.as_str()
        && targets_principal(&ev.actor, principal)
        && targets_principal(&ev.target, principal)
}

#[derive(Clone, Copy)]
struct WatchBounds {
    since: u64,
    until_inclusive: Option<u64>,
}

/// Returns `true` if any non-self-`node.put` Store event in `(since, until_inclusive]` matches `f`
/// or `is_control` for `caller`, stopping as soon as `until_inclusive` is passed.
pub fn has_matching_event_between(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    since: u64,
    until_inclusive: u64,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<bool, String> {
    if until_inclusive <= since {
        return Ok(false);
    }
    let (evs, _) = watch_since_with_control_bounded(
        st,
        caller,
        f,
        None,
        WatchBounds { since, until_inclusive: Some(until_inclusive) },
        is_control,
    )?;
    Ok(evs.iter().any(|ev| !is_self_node_put(ev, &caller.principal)))
}

fn watch_since_with_control(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    tag_lookup: Option<&NodeTagLookup>,
    since: u64,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<(Vec<StoreEvent>, u64), String> {
    watch_since_with_control_bounded(
        st,
        caller,
        f,
        tag_lookup,
        WatchBounds { since, until_inclusive: None },
        is_control,
    )
}

fn watch_since_with_control_bounded(
    st: &Store,
    caller: &Caller,
    f: &StoreWatchFilter,
    tag_lookup: Option<&NodeTagLookup>,
    bounds: WatchBounds,
    is_control: impl Fn(&StoreEvent) -> bool,
) -> Result<(Vec<StoreEvent>, u64), String> {
    let WatchBounds { since, until_inclusive } = bounds;
    if f.targets.is_empty() && f.kinds.is_empty() && f.mentions.is_empty() && f.tags.is_empty() {
        let max_seq = match until_inclusive {
            Some(limit_seq) => limit_seq.max(since),
            None => st.head_seq()?.max(since),
        };
        return Ok((vec![], max_seq));
    }
    let (p, (all_t, hs, bare)) = (&*caller.principal, compiled_targets(&f.targets));
    let tr = |xs: &[String]| {
        xs.iter()
            .filter_map(|s| opt_trimmed(Some(s)))
            .collect::<Vec<_>>()
    };
    let (fk, fm) = (tr(&f.kinds), tr(&f.mentions));
    let mut out = Vec::new();
    let mut cur = since;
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
        let b = st.events_since(cur, Some(batch_limit))?;
        let n = b.len();
        let mut reached_limit = false;
        for ev in b {
            if until_inclusive.is_some_and(|limit_seq| ev.seq > limit_seq) {
                reached_limit = true;
                break;
            }
            cur = ev.seq;
            let tgt = ev.target.trim();
            if f.exclude_target_prefixes
                .iter()
                .any(|px| !px.is_empty() && tgt.starts_with(px.as_str()))
            {
                continue;
            }
            if is_control(&ev) && targets_principal(&ev.target, p) {
                out.push(ev);
                continue;
            }
            if f.exclude_actor
                .as_deref()
                .is_some_and(|ex| targets_principal(&ev.actor, ex))
            {
                continue;
            }
            let tm = f.targets.is_empty()
                || all_t
                || st.event_matches_handles(&ev, &hs)
                || opt_trimmed(ev.payload["target"].as_str())
                    .is_some_and(|t| bare.iter().any(|b| b == &t))
                || targets_principal(&ev.target, p);
            if !tm {
                continue;
            }
            let km = fk.is_empty()
                || fk
                    .iter()
                    .any(|k| ev.kind.to_ascii_lowercase().starts_with(k));
            let m = fm.is_empty() || {
                let s = format!("{} {}", ev.payload, ev.kind);
                fm.iter().any(|m| s.contains(m))
            };
            if !(km && m) {
                continue;
            }
            if !f.tags.is_empty() {
                let mut ev_tags = event_inline_tags(&ev);
                let node_ids = event_node_ids(&ev);
                match tag_lookup {
                    Some(lookup) => {
                        for nid in &node_ids {
                            ev_tags.extend(lookup(st, nid)?);
                        }
                    }
                    None => {
                        for nid in &node_ids {
                            if let Some(node) = st.node_get(nid)? {
                                ev_tags.extend(node.tags);
                            }
                        }
                    }
                }
                if !f.tags.matches(&ev_tags) {
                    continue;
                }
            }
            out.push(ev);
        }
        if reached_limit || n < batch_limit {
            break;
        }
    }
    Ok((out, cur))
}

struct EventDispatchOpts<'a> {
    urgent: bool,
    is_control: bool,
    turn: bool,
    mid_turn: bool,
    event_kind: &'a str,
    store_alias: Option<&'a str>,
}

fn event_to_imp(ev: &StoreEvent, opts: EventDispatchOpts<'_>) -> (Event, bool) {
    let EventDispatchOpts { urgent, is_control, turn, mid_turn, event_kind, store_alias } = opts;
    let alias = opt_trimmed(store_alias);
    if urgent && !is_control {
        let d = ev
            .payload
            .as_str()
            .map_or_else(|| ev.payload.to_string(), str::to_string);
        let pid = format!("{}:{}", ev.kind, ev.target);
        let r =
            opt_trimmed(ev.payload["reason"].as_str()).unwrap_or_else(|| format!("store:{pid}"));
        let mut pl = json!({ "reason": r, "detail": d, "author": ev.actor, "seq": ev.seq, "post_id": pid, "kind": ev.kind, "target": ev.target, "payload": ev.payload });
        if let Some(ref a) = alias {
            pl["store"] = json!(a);
            pl["store_alias"] = json!(a);
            pl["source"] = json!(format!("store:{a}:{}", ev.target));
        }
        return (Event::new("interrupt", pl), true);
    }
    if mid_turn && turn && !is_control {
        return (build_mid_turn_preview_event(ev, alias.as_deref()), true);
    }
    let d = ev
        .payload
        .as_str()
        .map_or_else(|| ev.payload.to_string(), str::to_string);
    let text = match alias {
        Some(ref a) => format!(
            "[store:{a} seq={} kind={} by {} target={}] {d}",
            ev.seq, ev.kind, ev.actor, ev.target
        ),
        None => format!(
            "[store seq={} kind={} by {} target={}] {d}",
            ev.seq, ev.kind, ev.actor, ev.target
        ),
    };
    let source = alias.as_deref().map_or_else(
        || format!("store:{}", ev.target),
        |a| format!("store:{a}:{}", ev.target),
    );
    let mut pl = json!({ "source": source, "text": text, "turn": turn && !is_control, "seq": ev.seq, "kind": ev.kind, "actor": ev.actor, "target": ev.target, "payload": ev.payload });
    if let Some(ref a) = alias {
        pl["store"] = json!(a);
        pl["store_alias"] = json!(a);
    }
    (Event::new(event_kind, pl), false)
}

#[derive(Clone)]
pub struct StoreWatcher {
    pub store: Store,
    pub cfg: StoreWatcherConfig,
    pub heartbeat_interval: Duration,
    pub store_alias: Option<String>,
    event_kind: String,
    urgent_predicate: Option<UrgentEventPredicate>,
    control_predicate: Option<ControlEventPredicate>,
    turn_active: Option<TurnActivePredicate>,
    tag_lookup: Option<NodeTagLookup>,
}

type CatchUpTick = (Vec<(Event, bool)>, Option<u64>, Option<u64>, bool);

impl StoreWatcher {
    pub fn new(store: Store, cfg: StoreWatcherConfig) -> Self {
        Self {
            store,
            cfg,
            heartbeat_interval: Duration::from_secs(30),
            store_alias: None,
            event_kind: DEFAULT_STORE_EVENT_KIND.into(),
            urgent_predicate: None,
            control_predicate: None,
            turn_active: None,
            tag_lookup: None,
        }
    }
    pub fn with_tags(mut self, tags: TagPredicate) -> Self {
        self.cfg.filter.tags = tags;
        self
    }
    pub fn with_tag_lookup(mut self, lookup: NodeTagLookup) -> Self {
        self.tag_lookup = Some(lookup);
        self
    }
    pub fn with_turn(mut self, turn: bool) -> Self {
        self.cfg.turn = turn;
        self
    }
    pub fn with_event_kind(mut self, kind: impl Into<String>) -> Self {
        if let Some(k) = opt_trimmed(Some(&kind.into())) {
            self.event_kind = k;
        }
        self
    }
    pub fn with_urgent_predicate(
        mut self,
        pred: impl Fn(&StoreEvent, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.urgent_predicate = Some(Arc::new(pred));
        self
    }
    pub fn with_control_predicate(
        mut self,
        pred: impl Fn(&StoreEvent) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.control_predicate = Some(Arc::new(pred));
        self
    }
    pub fn with_alias(mut self, alias: impl Into<String>) -> Self {
        self.store_alias = opt_trimmed(Some(&alias.into()));
        self
    }
    pub fn with_turn_active(self, flag: Arc<AtomicBool>) -> Self {
        self.with_turn_active_predicate(move || flag.load(Ordering::Acquire))
    }
    pub fn with_turn_active_predicate(
        mut self,
        pred: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.turn_active = Some(Arc::new(pred));
        self
    }
    fn is_turn_active(&self) -> bool {
        self.turn_active.as_ref().is_some_and(|f| f())
    }
    pub fn subscription_handles(&self) -> Option<Vec<Handle>> {
        if !self.cfg.filter.tags.is_empty() {
            return None;
        }
        let (wild, hs, _) = compiled_targets(&self.cfg.filter.targets);
        (!wild && !hs.is_empty()).then_some(hs)
    }
    pub async fn run(self, sink: EventQueue, stop: CancellationToken) {
        let sr = self
            .subscription_handles()
            .map_or_else(|| self.store.subscribe_all(), |h| self.store.subscribe(&h));
        let Ok(mut sub) = sr.map_err(|e| eprintln!("[store-watcher] subscribe: {e}")) else {
            return;
        };
        let boot = self.store.head_seq().unwrap_or(0);
        let mut cur: Option<u64> = self.cfg.since_seq;
        let mut persisted_cur: Option<u64> = None;
        let ms = self.heartbeat_interval.as_millis().max(1) as i64;
        let mut hb = tokio::time::interval(self.heartbeat_interval);
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        hb.tick().await;
        let mut last_hb = tokio::time::Instant::now();
        let mut worker = WatcherBlockingWorker::new();
        loop {
            let w = self.clone();
            if let Some((evs, uc, up, disconnected)) =
                worker.run(&stop, move || w.catch_up_tick(cur, persisted_cur, boot)).await
            {
                cur = uc;
                persisted_cur = up;
                for (ev, u) in evs {
                    if stop.is_cancelled() {
                        self.flush_cursor_on_shutdown(cur, persisted_cur).await;
                        return;
                    }
                    sink.push(if u { ev.with_priority(1) } else { ev });
                }
                if disconnected {
                    if !stop.is_cancelled() && self.store_alias.is_none() {
                        sink.push(
                            Event::new(
                                "shutdown",
                                serde_json::json!({ "reason": "store_disconnected" }),
                            )
                            .with_priority(1),
                        );
                    }
                    return;
                }
            } else if stop.is_cancelled() {
                self.flush_cursor_on_shutdown(cur, persisted_cur).await;
                return;
            }
            if last_hb.elapsed() >= self.heartbeat_interval {
                last_hb = tokio::time::Instant::now();
                hb.reset();
                if let Some(hooks) = &self.cfg.hooks {
                    let (h, s, p) =
                        (Arc::clone(hooks), self.store.clone(), self.cfg.caller.principal.clone());
                    let _ = worker.run(&stop, move || h.on_heartbeat(&s, &p, ms)).await;
                }
            }
            if std::iter::from_fn(|| sub.try_recv()).any(|n| cur.is_none_or(|c| n.head_seq > c)) {
                continue;
            }
            tokio::select! {
                biased; _ = stop.cancelled() => {
                    self.flush_cursor_on_shutdown(cur, persisted_cur).await;
                    return;
                }
                _ = hb.tick() => {
                    last_hb = tokio::time::Instant::now();
                    if let Some(hooks) = &self.cfg.hooks {
                        let (h, s, p) = (Arc::clone(hooks), self.store.clone(), self.cfg.caller.principal.clone());
                        let _ = worker.run(&stop, move || h.on_heartbeat(&s, &p, ms)).await;
                    }
                }
                n = sub.recv() => if n.is_none() {
                    if !stop.is_cancelled() && self.store_alias.is_none() {
                        sink.push(
                            Event::new(
                                "shutdown",
                                serde_json::json!({ "reason": "store_disconnected" }),
                            )
                            .with_priority(1),
                        );
                    }
                    return;
                }
            }
        }
    }
    pub fn register_source(&self, ctx: &mut Context) {
        let tracker =
            (self.cfg.turn && self.turn_active.is_none()).then(|| ensure_turn_tracker(ctx));
        let base = self.clone();
        ctx.source_with_ctx(move |ac, sink, stop| {
            let trusted = impromptu_turn::ContextTurnExt::trusted(ac);
            let t = trusted.as_ref();
            let mut w = base.clone();
            let sid = opt_trimmed(t.get("spawn_id").and_then(Value::as_str));
            if let Some(ref tr) = tracker {
                let tr = tr.clone();
                let key = sid.clone().unwrap_or_default();
                w.turn_active = Some(Arc::new(move || tr.is_active(&key)));
            }
            let store_entry = trusted_store_entry(t, base.store_alias.as_deref());
            let has_multi = t
                .get(TRUSTED_STORES)
                .and_then(Value::as_object)
                .is_some_and(|m| !m.is_empty());
            let has_t = if let Some(entry) = store_entry {
                opt_trimmed(entry.get("principal").and_then(Value::as_str)).is_some()
            } else if has_multi {
                false
            } else {
                trusted_principal(t).is_some()
            };
            w.cfg.caller = caller_for_store_ctx(
                t,
                base.store_alias.as_deref(),
                sid.as_deref(),
                &base.cfg.caller,
            );
            if has_t || sid.is_some() {
                let (p, wf) = (w.cfg.caller.principal.clone(), &mut w.cfg.filter);
                wf.exclude_actor = wf.exclude_actor.as_ref().map(|_| p.clone());
                let r = if !has_t {
                    None
                } else if let Some(entry) = store_entry {
                    opt_trimmed(entry.get("role").and_then(Value::as_str))
                } else {
                    opt_trimmed(t.get("role").and_then(Value::as_str))
                };
                if !wf.targets.is_empty() && !wf.targets.iter().any(|x| x == "*") {
                    let widened = if !has_t {
                        effective_targets_for(Some(&p), r.as_deref(), true, &wf.targets)
                    } else {
                        let mut xs = wf.targets.clone();
                        for (pfx, raw) in [("agent", Some(p.as_str())), ("role", r.as_deref())] {
                            if let Some(v) = opt_trimmed(raw) {
                                if Handle::parse(&v).is_ok() {
                                    push_u(&mut xs, &v);
                                } else {
                                    push_u(&mut xs, &format!("{pfx}:{v}"));
                                }
                            }
                        }
                        xs
                    };
                    wf.targets = widened;
                }
                if !has_t && !wf.mentions.is_empty() {
                    let mention = p.strip_prefix("agent:").unwrap_or(&p);
                    wf.mentions = vec![format!("@{mention}")];
                }
            }
            async move { w.run(sink, stop).await }
        });
    }
    fn resolve_is_control(&self, ev: &StoreEvent) -> bool {
        self.control_predicate
            .as_ref()
            .map_or_else(|| self.cfg.filter.is_control_event(ev), |f| f(ev))
    }
    fn is_disconnected_err(err: &str) -> bool {
        err.contains("rpc writer closed")
            || err.contains("store rpc driver closed")
            || err.contains("store rpc driver dropped")
            || err.contains("rpc peer closed")
    }
    async fn flush_cursor_on_shutdown(&self, cur: Option<u64>, persisted_cur: Option<u64>) {
        let Some(h) = &self.cfg.hooks else {
            return;
        };
        let p = self.cfg.caller.principal.clone();
        let cur_seq = cur.unwrap_or_else(|| {
            self.cfg
                .since_seq
                .or_else(|| h.cursor_get(&self.store, &p).ok().flatten())
                .unwrap_or(0)
        });
        let persisted = persisted_cur.unwrap_or(cur_seq);
        let h = Arc::clone(h);
        let w = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let safe_seq = match watch_since_with_control(
                &w.store,
                &w.cfg.caller,
                &w.cfg.filter,
                w.tag_lookup.as_ref(),
                cur_seq,
                |ev| w.resolve_is_control(ev),
            ) {
                Ok((evs, next)) => {
                    let first_match = evs.iter().find(|ev| !is_self_node_put(ev, &p));
                    match first_match {
                        Some(ev) => ev.seq.saturating_sub(1).max(cur_seq),
                        None => next.max(cur_seq),
                    }
                }
                Err(_) => cur_seq,
            };
            if safe_seq.saturating_sub(persisted) >= 64 {
                let latest = h.cursor_get(&w.store, &p).ok().flatten().unwrap_or(0);
                if safe_seq > latest {
                    let _ = h.cursor_advance(&w.store, &p, safe_seq, &[]);
                }
            }
        })
        .await;
    }

    fn catch_up_tick(
        &self,
        cursor: Option<u64>,
        persisted_opt: Option<u64>,
        boot: u64,
    ) -> CatchUpTick {
        let p = &self.cfg.caller.principal;
        let mut persisted = persisted_opt;
        let mut cur = cursor.unwrap_or_else(|| {
            let loaded = self
                .cfg
                .since_seq
                .or_else(|| {
                    self.cfg
                        .hooks
                        .as_ref()
                        .and_then(|h| h.cursor_get(&self.store, p).ok().flatten())
                })
                .unwrap_or(0);
            persisted.get_or_insert(loaded);
            loaded
        });
        let (mut evs, next) = match watch_since_with_control(
            &self.store,
            &self.cfg.caller,
            &self.cfg.filter,
            self.tag_lookup.as_ref(),
            cur,
            |ev| self.resolve_is_control(ev),
        ) {
            Ok(ok) => ok,
            Err(e) => {
                eprintln!("[store-watcher] catch_up: {e}");
                return (vec![], Some(cur), persisted, Self::is_disconnected_err(&e));
            }
        };
        // Only consult the persisted cursor after scanning finds matching events (or right before
        // a 5k quiet-gap checkpoint) so idle poll ticks perform zero extra DB/RPC reads.
        if cursor.is_some()
            && self.cfg.since_seq.is_none()
            && (!evs.is_empty() || next.saturating_sub(persisted.unwrap_or(cur)) >= 5_000)
        {
            if let Some(ext) = self
                .cfg
                .hooks
                .as_ref()
                .and_then(|h| h.cursor_get(&self.store, p).ok().flatten())
            {
                if ext > cur {
                    evs.retain(|ev| ev.seq > ext);
                    cur = ext;
                    persisted = Some(persisted.unwrap_or(0).max(ext));
                }
            }
        }
        let has_external_match = evs.iter().any(|ev| !is_self_node_put(ev, p));
        let unmatched_gap = next.saturating_sub(persisted.unwrap_or(cur));
        let mid_turn = self.is_turn_active();
        let out: Vec<(Event, bool)> = evs
            .into_iter()
            .filter_map(|ev| {
                let is_control = self.resolve_is_control(&ev);
                let (u, urgent_targeted) = if is_control || !self.cfg.turn {
                    (false, true)
                } else if let Some(pred) = &self.urgent_predicate {
                    let hit = pred(&ev, p);
                    (hit, hit)
                } else {
                    let hit = self.cfg.filter.is_urgent_event(&ev);
                    let ok = !hit || urgent_targets_principal(&ev, p);
                    (hit, ok)
                };
                let skip = (u && !urgent_targeted) || (ev.seq <= boot && (is_control || u));
                (!skip).then(|| {
                    event_to_imp(
                        &ev,
                        EventDispatchOpts {
                            urgent: u,
                            is_control,
                            turn: self.cfg.turn,
                            mid_turn,
                            event_kind: &self.event_kind,
                            store_alias: self.store_alias.as_deref(),
                        },
                    )
                })
            })
            .collect();
        if (has_external_match && next > cur) || unmatched_gap >= 5_000 {
            if let Some(h) = &self.cfg.hooks {
                let emitted_turn_seqs: Vec<u64> = out
                    .iter()
                    .filter(|(e, _)| e.payload.get("turn").and_then(Value::as_bool) == Some(true))
                    .filter_map(|(e, _)| e.payload.get("seq")?.as_u64())
                    .collect();
                if h.cursor_advance(&self.store, p, next, &emitted_turn_seqs).is_ok() {
                    persisted = Some(next);
                }
            }
        }
        (out, Some(next.max(cur)), persisted, false)
    }
}

type BlockingJob = Box<dyn FnOnce() + Send>;
type WorkerSpawner =
    Box<dyn Fn(std::sync::mpsc::Receiver<BlockingJob>) -> std::io::Result<()> + Send>;

struct WatcherBlockingWorker {
    tx: Option<std::sync::mpsc::SyncSender<BlockingJob>>,
    spawner: WorkerSpawner,
}

impl WatcherBlockingWorker {
    fn new() -> Self {
        Self::with_spawner(Box::new(|rx| {
            std::thread::Builder::new()
                .name("store-watcher-io".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .map(|_| ())
        }))
    }

    fn with_spawner(spawner: WorkerSpawner) -> Self {
        Self { tx: None, spawner }
    }

    async fn run<T: Send + 'static>(
        &mut self,
        stop: &CancellationToken,
        f: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        if self.tx.is_none() {
            let (tx, rx) = std::sync::mpsc::sync_channel::<BlockingJob>(8);
            match (self.spawner)(rx) {
                Ok(()) => self.tx = Some(tx),
                Err(err) => {
                    eprintln!(
                        "[store-watcher] worker thread unavailable ({err}); running blocking op inline"
                    );
                    return (!stop.is_cancelled()).then(f);
                }
            }
        }
        let (res_tx, res_rx) = tokio::sync::oneshot::channel::<T>();
        let job: BlockingJob = Box::new(move || {
            let _ = res_tx.send(f());
        });
        if let Some(tx) = self.tx.as_ref() {
            if let Err(std::sync::mpsc::SendError(unsent)) = tx.send(job) {
                self.tx = None;
                if stop.is_cancelled() {
                    return None;
                }
                unsent();
                return res_rx.await.ok();
            }
        }
        tokio::select! {
            biased;
            _ = stop.cancelled() => None,
            res = res_rx => {
                if res.is_err() {
                    self.tx = None;
                }
                res.ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test(flavor = "current_thread")]
    async fn blocking_worker_reuses_single_thread_and_survives_eagain() {
        let stop = CancellationToken::new();
        let spawn_count = Arc::new(AtomicUsize::new(0));
        let sc = Arc::clone(&spawn_count);
        let mut worker = WatcherBlockingWorker::with_spawner(Box::new(move |rx| {
            sc.fetch_add(1, Ordering::SeqCst);
            std::thread::Builder::new()
                .name("test-watcher-io".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        job();
                    }
                })
                .map(|_| ())
        }));
        let mut seen_threads = HashSet::new();
        for _ in 0..10 {
            let tid = worker
                .run(&stop, || std::thread::current().id())
                .await
                .unwrap();
            seen_threads.insert(tid);
        }
        assert_eq!(spawn_count.load(Ordering::SeqCst), 1);
        assert_eq!(seen_threads.len(), 1);
        assert_ne!(
            seen_threads.into_iter().next().unwrap(),
            std::thread::current().id()
        );

        // Simulated EAGAIN (os error 11) must fall back without panicking.
        let mut eagain_worker = WatcherBlockingWorker::with_spawner(Box::new(|_rx| {
            Err(std::io::Error::from_raw_os_error(11))
        }));
        let ran = eagain_worker.run(&stop, || 42usize).await;
        assert_eq!(ran, Some(42));
    }

    #[test]
    fn watch_since_streams_batches_across_5000_event_boundary() {
        use crate::backend::CommitOp;
        use serde_json::json;

        let st = crate::in_memory_store();
        let caller = Caller::new("tester");
        // Emit 5105 events in batches so we cross the 5000-row batch boundary.
        let mut ops = Vec::with_capacity(5105);
        for i in 0..5105 {
            let target = if i == 10 || i == 5090 { "agent:w1" } else { "agent:other" };
            ops.push(CommitOp::EmitEvent {
                kind: "msg".into(),
                actor: "tester".into(),
                target: target.into(),
                payload: json!({ "idx": i }),
            });
        }
        st.commit(&[], &ops).unwrap();

        let head = st.head_seq().unwrap();
        assert!(head >= 5105);

        // Empty filter returns head_seq() directly without returning events.
        let (empty_evs, empty_seq) =
            watch_since_with_control(&st, &caller, &StoreWatchFilter::default(), None, 0, |_| false)
                .unwrap();
        assert!(empty_evs.is_empty());
        assert_eq!(empty_seq, head);

        // Filtered scan streams across batches and returns only the 2 matching events.
        let filter = StoreWatchFilter {
            targets: vec!["agent:w1".into()],
            ..Default::default()
        };
        let (matched, next_seq) =
            watch_since_with_control(&st, &caller, &filter, None, 0, |_| false).unwrap();
        assert_eq!(matched.len(), 2);
        assert_eq!(matched[0].payload["idx"], json!(10));
        assert_eq!(matched[1].payload["idx"], json!(5090));
        assert_eq!(next_seq, head);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn heartbeat_fires_during_continuous_event_bursts() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct TestHbHooks(Arc<AtomicUsize>);
        impl StoreWatcherHooks for TestHbHooks {
            fn cursor_get(&self, _store: &Store, _principal: &str) -> Result<Option<u64>, String> {
                Ok(None)
            }
            fn cursor_set(&self, _store: &Store, _principal: &str, _seq: u64) -> Result<(), String> {
                Ok(())
            }
            fn on_heartbeat(&self, _store: &Store, _principal: &str, _interval_ms: i64) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let st = crate::in_memory_store();
        let beats = Arc::new(AtomicUsize::new(0));
        let mut watcher = StoreWatcher::new(
            st.clone(),
            StoreWatcherConfig {
                caller: Caller::new("lead"),
                hooks: Some(Arc::new(TestHbHooks(Arc::clone(&beats)))),
                ..StoreWatcherConfig::default()
            },
        );
        watcher.heartbeat_interval = Duration::from_millis(25);

        let queue = EventQueue::default();
        let stop = CancellationToken::new();

        let emitter_st = st.clone();
        let emitter_stop = stop.clone();
        let emitter = tokio::spawn(async move {
            let mut idx = 0u64;
            while !emitter_stop.is_cancelled() {
                idx += 1;
                let _ = emitter_st.emit_event(
                    &Caller::new("worker-x"),
                    "burst",
                    "board:general",
                    Some(serde_json::json!({ "idx": idx })),
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });

        let stop_watch = stop.clone();
        let watcher_task = tokio::spawn(async move {
            watcher.run(queue, stop_watch).await;
        });

        tokio::time::sleep(Duration::from_millis(160)).await;
        stop.cancel();
        let _ = emitter.await;
        let _ = watcher_task.await;
        assert!(
            beats.load(Ordering::SeqCst) >= 3,
            "expected >= 3 heartbeats during continuous event stream, got {}",
            beats.load(Ordering::SeqCst)
        );
    }
}

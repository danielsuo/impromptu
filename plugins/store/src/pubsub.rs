//! Handle- and [`WatchFilter`]-filtered push pubsub fanout (`PublishHub`, `StoreSubscription`).

use crate::backend::{extend_unique, Handle, StoreEvent, StoreEventKind};
use impromptu_core::lock_or_recover;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Mutex;
use tokio::sync::mpsc;

pub const MAX_WATCH_FILTER_ENTRIES: usize = 64;
pub const MAX_WATCH_FILTER_ENTRY_LEN: usize = 128;

/// Typed server-side prefix and tag include/exclude filter for `store/watch`, [`PublishHub`],
/// and `/api/events` SSE subscriptions.
///
/// - Empty `include_*` imposes no positive restriction on that axis; non-empty `include_*`
///   matches when any listed prefix/tag matches (OR within each list, AND across axes).
/// - Non-empty `exclude_*` drops any event matching any listed prefix/tag (exclude always wins).
/// - Tag patterns ending with `:` act as tag-namespace prefix filters (e.g. `"waiting:"`);
///   other tag patterns match exact lowercase tag names (e.g. `"task"`, `"status:done"`).
#[derive(
    Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(default)]
pub struct WatchFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_prefixes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_tags: Vec<String>,
}

fn normalize_filter_list(
    field: &str,
    items: &[String],
    is_tag: bool,
) -> Result<Vec<String>, String> {
    if items.len() > MAX_WATCH_FILTER_ENTRIES {
        return Err(format!(
            "watch filter '{field}' has {} entries (max {MAX_WATCH_FILTER_ENTRIES})",
            items.len()
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for raw in items {
        if raw.chars().any(char::is_control) {
            return Err(format!("watch filter '{field}' entry contains control character"));
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(format!("watch filter '{field}' entry must not be empty"));
        }
        if trimmed.len() > MAX_WATCH_FILTER_ENTRY_LEN {
            return Err(format!(
                "watch filter '{field}' entry exceeds {MAX_WATCH_FILTER_ENTRY_LEN} bytes"
            ));
        }
        if is_tag && trimmed.chars().any(|c| c.is_whitespace() || c == ',') {
            return Err(format!(
                "watch filter '{field}' tag '{trimmed}' contains whitespace or ','"
            ));
        }
        out.push(if is_tag { trimmed.to_ascii_lowercase() } else { trimmed.to_string() });
    }
    out.sort();
    out.dedup();
    Ok(out)
}

fn tag_matches_pattern(raw_tag: &str, pat: &str) -> bool {
    let tag = raw_tag.trim();
    let pat = pat.trim();
    if tag.is_empty() || pat.is_empty() {
        return false;
    }
    if pat.ends_with(':') {
        tag.len() >= pat.len() && tag.as_bytes()[..pat.len()].eq_ignore_ascii_case(pat.as_bytes())
    } else {
        tag.eq_ignore_ascii_case(pat)
    }
}

fn visit_event_prefix_subjects<'a>(
    ev: &'a StoreEvent,
    isolated_edge_kinds: &[String],
    mut f: impl FnMut(&'a str) -> bool,
) -> bool {
    let check = |s: &'a str, f: &mut dyn FnMut(&'a str) -> bool| -> bool {
        let t = s.trim();
        if t.is_empty() {
            return false;
        }
        if f(t) {
            return true;
        }
        t.strip_prefix("node:").filter(|b| !b.is_empty()).is_some_and(f)
    };
    let p = &ev.payload;
    match StoreEventKind::parse(&ev.kind) {
        Some(StoreEventKind::EdgePut | StoreEventKind::EdgeDeleted) => {
            let isolated = p["kind"]
                .as_str()
                .is_some_and(|k| isolated_edge_kinds.iter().any(|ik| ik == k));
            if let Some(src) = p["src"].as_str() {
                if check(src, &mut f) {
                    return true;
                }
            }
            if !isolated {
                if let Some(dst) = p["dst"].as_str() {
                    if check(dst, &mut f) {
                        return true;
                    }
                }
            }
            false
        }
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            check(&ev.target, &mut f)
                || p["id"].as_str().is_some_and(|id| check(id, &mut f))
        }
        Some(
            StoreEventKind::TablePut | StoreEventKind::TablePatch | StoreEventKind::TableDeleted,
        ) => {
            check(&ev.target, &mut f)
                || p["table"].as_str().is_some_and(|tb| check(tb, &mut f))
        }
        _ => {
            check(&ev.target, &mut f)
                || p["id"].as_str().is_some_and(|id| check(id, &mut f))
                || p["node_id"].as_str().is_some_and(|id| check(id, &mut f))
        }
    }
}

fn visit_event_tags<'a>(
    ev: &'a StoreEvent,
    extra_tags: &'a [String],
    mut f: impl FnMut(&'a str) -> bool,
) -> bool {
    let p = &ev.payload;
    for key in ["tags", "delta"] {
        if let Some(arr) = p.get(key).and_then(|v| v.as_array()) {
            for tag in arr.iter().filter_map(|v| v.as_str()) {
                if f(tag) {
                    return true;
                }
            }
        }
    }
    extra_tags.iter().any(|t| f(t.as_str()))
}

impl WatchFilter {
    pub fn with_include_prefixes(
        mut self,
        prefixes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.include_prefixes = prefixes.into_iter().map(Into::into).collect();
        self
    }
    pub fn with_exclude_prefixes(
        mut self,
        prefixes: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.exclude_prefixes = prefixes.into_iter().map(Into::into).collect();
        self
    }
    pub fn with_include_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.include_tags = tags.into_iter().map(Into::into).collect();
        self
    }
    pub fn with_exclude_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.exclude_tags = tags.into_iter().map(Into::into).collect();
        self
    }
    pub fn is_empty(&self) -> bool {
        self.include_prefixes.is_empty()
            && self.exclude_prefixes.is_empty()
            && self.include_tags.is_empty()
            && self.exclude_tags.is_empty()
    }
    pub fn has_tag_rules(&self) -> bool {
        !self.include_tags.is_empty() || !self.exclude_tags.is_empty()
    }
    /// Validates and canonicalizes all four lists fail-closed (sorted, deduplicated, trimmed,
    /// tags lowercased).
    pub fn normalized(&self) -> Result<Self, String> {
        Ok(Self {
            include_prefixes: normalize_filter_list(
                "include_prefixes",
                &self.include_prefixes,
                false,
            )?,
            exclude_prefixes: normalize_filter_list(
                "exclude_prefixes",
                &self.exclude_prefixes,
                false,
            )?,
            include_tags: normalize_filter_list("include_tags", &self.include_tags, true)?,
            exclude_tags: normalize_filter_list("exclude_tags", &self.exclude_tags, true)?,
        })
    }
    pub fn matches_prefixes_isolated(
        &self,
        ev: &StoreEvent,
        isolated_edge_kinds: &[String],
    ) -> bool {
        if !self.exclude_prefixes.is_empty()
            && visit_event_prefix_subjects(ev, isolated_edge_kinds, |cand| {
                self.exclude_prefixes.iter().any(|p| {
                    let p = p.trim();
                    !p.is_empty() && cand.starts_with(p)
                })
            })
        {
            return false;
        }
        if !self.include_prefixes.is_empty()
            && !visit_event_prefix_subjects(ev, isolated_edge_kinds, |cand| {
                self.include_prefixes.iter().any(|p| {
                    let p = p.trim();
                    !p.is_empty() && cand.starts_with(p)
                })
            })
        {
            return false;
        }
        true
    }
    pub fn matches_event(&self, ev: &StoreEvent) -> bool {
        self.matches_event_with_context(ev, &[], &[])
    }
    pub fn matches_event_with_context(
        &self,
        ev: &StoreEvent,
        extra_tags: &[String],
        isolated_edge_kinds: &[String],
    ) -> bool {
        if !self.matches_prefixes_isolated(ev, isolated_edge_kinds) {
            return false;
        }
        if !self.exclude_tags.is_empty()
            && visit_event_tags(ev, extra_tags, |tag| {
                self.exclude_tags.iter().any(|pat| tag_matches_pattern(tag, pat))
            })
        {
            return false;
        }
        if !self.include_tags.is_empty()
            && !visit_event_tags(ev, extra_tags, |tag| {
                self.include_tags.iter().any(|pat| tag_matches_pattern(tag, pat))
            })
        {
            return false;
        }
        true
    }
    pub fn matches_event_with_backend(
        &self,
        backend: &dyn crate::backend::StoreBackend,
        ev: &StoreEvent,
        isolated_edge_kinds: &[String],
    ) -> bool {
        if !self.matches_prefixes_isolated(ev, isolated_edge_kinds) {
            return false;
        }
        if !self.has_tag_rules() {
            return true;
        }
        if ev.kind == StoreEventKind::NodeDeleted.as_str() && ev.payload.get("tags").is_none() {
            let id = ev
                .payload
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(ev.target.as_str());
            let clean = id.strip_prefix("node:").unwrap_or(id);
            let extra = backend.deleted_node_tags(clean).unwrap_or_default();
            return self.matches_event_with_context(ev, &extra, isolated_edge_kinds);
        }
        self.matches_event_with_context(ev, &[], isolated_edge_kinds)
    }
    /// Push-wakeup predicate used by [`PublishHub::notify_events`]: suppresses filtered commits
    /// before waking watchers in O(1) using inline `payload.tags` (keeping legacy `node.deleted`
    /// events without inline `tags` conservative when `include_tags` is set).
    fn may_wake_on_event(&self, ev: &StoreEvent, isolated_edge_kinds: &[String]) -> bool {
        if matches!(StoreEventKind::parse(&ev.kind), Some(StoreEventKind::NodeDeleted))
            && ev.payload.get("tags").is_none()
            && !self.include_tags.is_empty()
        {
            return self.matches_prefixes_isolated(ev, isolated_edge_kinds);
        }
        self.matches_event_with_context(ev, &[], isolated_edge_kinds)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreNotification {
    pub head_seq: u64,
    pub matched_handles: Vec<Handle>,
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

#[derive(Default)]
pub struct PublishHub {
    inner: Mutex<PublishHubInner>,
}

pub struct StoreSubscription {
    rx: mpsc::Receiver<StoreNotification>,
}
impl StoreSubscription {
    pub async fn recv(&mut self) -> Option<StoreNotification> {
        self.rx.recv().await
    }
    pub fn try_recv(&mut self) -> Option<StoreNotification> {
        self.rx.try_recv().ok()
    }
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
        StoreSubscription { rx }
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
            lock_or_recover(&self.inner).isolated_edge_kinds.insert(k.to_string());
        }
    }
    pub fn isolated_edge_kinds(&self) -> Vec<String> {
        lock_or_recover(&self.inner).isolated_edge_kinds.iter().cloned().collect()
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
                collect_event_handles(ev, &isolated, &mut t, &mut w);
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
                    s.handles.iter().filter(|h| all_touched.contains(*h)).cloned().collect()
                };
                if s.all || !m.is_empty() {
                    let _ = s.tx.try_send(StoreNotification { head_seq, matched_handles: m });
                }
                continue;
            };
            let mut f_touched = BTreeSet::new();
            let mut f_wild = false;
            let mut any_match = false;
            for (ev, (t, w)) in events.iter().zip(per_event.iter()) {
                if !f.may_wake_on_event(ev, &isolated) {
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
                s.handles.iter().filter(|h| f_touched.contains(*h)).cloned().collect()
            };
            if s.all || !m.is_empty() {
                let _ = s.tx.try_send(StoreNotification { head_seq, matched_handles: m });
            }
        }
    }
}
pub fn notify_events(hub: &PublishHub, head_seq: u64, events: &[StoreEvent]) {
    hub.notify_events(head_seq, events);
}
fn push_h(raw: &str, out: &mut BTreeSet<Handle>, wild: &mut bool) {
    match raw.trim() {
        "*" => *wild = true,
        "" => {}
        t => {
            out.insert(Handle::parse(t).unwrap_or_else(|_| Handle::Agent(t.into())));
        }
    }
}
fn collect_event_handles(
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
            push_h(&format!("node:{src}"), out, wild);
        }
        return;
    }
    match StoreEventKind::parse(&ev.kind) {
        Some(
            StoreEventKind::TablePut | StoreEventKind::TablePatch | StoreEventKind::TableDeleted,
        ) => {
            push_h(&format!("node:{}", ev.target), out, wild);
        }
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeDeleted
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            push_h(&ev.target, out, wild);
            if let Some(id) = p["id"].as_str() {
                push_h(&format!("node:{id}"), out, wild);
            }
        }
        _ => push_h(&ev.target, out, wild),
    }
    for k in ["src", "dst", "principal"] {
        if let Some(s) = p[k].as_str() {
            push_h(s, out, wild);
        }
    }
    if let Some(id) = p["node_id"].as_str() {
        push_h(&format!("node:{id}"), out, wild);
    }
    for s in p["handles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
    {
        push_h(s, out, wild);
    }
}
pub fn event_matches_handles(ev: &StoreEvent, handles: &[Handle]) -> bool {
    event_matches_handles_isolated(ev, handles, &[])
}
pub fn event_matches_handles_isolated(
    ev: &StoreEvent,
    handles: &[Handle],
    isolated_edge_kinds: &[String],
) -> bool {
    let (mut touched, mut wild) = (BTreeSet::new(), false);
    collect_event_handles(ev, isolated_edge_kinds, &mut touched, &mut wild);
    wild || handles.iter().any(|h| touched.contains(h))
}

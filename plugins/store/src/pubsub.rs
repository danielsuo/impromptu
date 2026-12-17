//! Handle-filtered push pubsub fanout (`PublishHub`, `StoreSubscription`).

use crate::backend::{extend_unique, Handle, StoreEvent, StoreEventKind};
use impromptu_core::lock_or_recover;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Mutex;
use tokio::sync::mpsc;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreNotification {
    pub head_seq: u64,
    pub matched_handles: Vec<Handle>,
}
struct SubSlot {
    handles: Vec<Handle>,
    all: bool,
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
        let mut hs = Vec::new();
        if !all {
            extend_unique(&mut hs, handles.iter().cloned());
        }
        let (tx, rx) = mpsc::channel(1024);
        let mut inner = lock_or_recover(&self.inner);
        if !inner.closed {
            inner.subs.push(SubSlot {
                handles: hs,
                all,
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
        let (mut touched, mut wild) = (BTreeSet::new(), false);
        events
            .iter()
            .for_each(|ev| collect_event_handles(ev, &isolated, &mut touched, &mut wild));
        self.notify(head_seq, &touched, wild);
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

//! Standalone priority `EventQueue` and glob matcher for `ui/tmux`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub kind: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub payload: Value,
}

impl Event {
    pub fn new(kind: impl Into<String>, payload: Value) -> Self {
        Self {
            kind: kind.into(),
            priority: 0,
            seq: 0,
            payload,
        }
    }

    pub fn with_priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }
}

pub fn event_matches(pattern: &str, kind: &str) -> bool {
    pattern == "*"
        || pattern == kind
        || pattern
            .strip_suffix(".*")
            .is_some_and(|p| kind == p || (kind.starts_with(p) && kind[p.len()..].starts_with('.')))
}

#[derive(Debug, Default)]
pub struct EventQueue {
    next_seq: u64,
    items: BTreeMap<(Reverse<i32>, u64), Event>,
}

impl EventQueue {
    pub fn push(&mut self, mut event: Event) -> u64 {
        self.next_seq += 1;
        let seq = self.next_seq;
        event.seq = seq;
        self.items.insert((Reverse(event.priority), seq), event);
        seq
    }

    pub fn try_pop(&mut self) -> Option<Event> {
        self.items.pop_first().map(|(_, ev)| ev)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

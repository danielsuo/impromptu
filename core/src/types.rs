//! Pure event-kernel data types (`Event`, `Input`, `Output`) for `impromptu_core`.

use crate::{is_zero_i32, Context, Extensions};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub kind: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub meta: Value,
}

impl Event {
    pub fn new(kind: impl Into<String>, payload: Value) -> Self { Self { kind: kind.into(), payload, priority: 0, meta: Value::Null } }
    pub fn with_priority(mut self, priority: i32) -> Self { self.priority = priority; self }
    pub fn with_meta(mut self, meta: Value) -> Self { self.meta = meta; self }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Input {
    pub name: String,
    pub event: Event,
    pub seq: u64,
    #[serde(skip)]
    pub ctx: Option<Arc<Context>>,
    #[serde(skip)]
    pub cancel: CancellationToken,
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Input({}:{}, seq={})", self.name, self.event.kind, self.seq)
    }
}

impl Input {
    pub fn new(name: impl Into<String>, event: Event, seq: u64) -> Self {
        Self { name: name.into(), event, seq, ctx: None, cancel: CancellationToken::new() }
    }
    pub fn with_ctx(mut self, ctx: Arc<Context>) -> Self {
        self.cancel = ctx.cancel.clone();
        self.ctx = Some(ctx);
        self
    }
    pub fn ctx(&self) -> Option<&Context> { self.ctx.as_deref() }
    pub fn kind(&self) -> &str { &self.event.kind }
    pub fn payload(&self) -> &Value { &self.event.payload }
    pub fn parse<T: DeserializeOwned>(&self) -> Result<T, String> {
        serde_json::from_value(self.event.payload.clone())
            .map_err(|e| format!("invalid {}: {e}", self.event.kind))
    }
}

/// [`crate::Func`] output; `state_patch` (`Some` upsert, `None` delete) commits before `emit`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub value: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit: Vec<Event>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub state_patch: BTreeMap<String, Option<Value>>,
    #[serde(skip)]
    pub extensions: Extensions,
}

impl PartialEq for Output {
    fn eq(&self, o: &Self) -> bool {
        (&self.value, &self.emit, &self.state_patch) == (&o.value, &o.emit, &o.state_patch)
            && self.extensions.is_empty()
            && o.extensions.is_empty()
    }
}

impl Output {
    pub fn text(text: impl Into<String>) -> Self { Self { value: Value::String(text.into()), ..Self::default() } }
    pub fn as_text(&self) -> Option<&str> { self.value.as_str() }
    pub fn into_text(self) -> Option<String> {
        match self.value {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn with_emit(mut self, event: Event) -> Self {
        self.emit.push(event);
        self
    }
    pub fn with_state_put(mut self, key: impl Into<String>, value: Value) -> Self {
        self.state_patch.insert(key.into(), Some(value));
        self
    }
    pub fn with_state_delete(mut self, key: impl Into<String>) -> Self {
        self.state_patch.insert(key.into(), None);
        self
    }
    pub fn with_ext<T: Send + Sync + 'static>(mut self, val: T) -> Self {
        self.extensions.insert(val);
        self
    }
}

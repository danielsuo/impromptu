//! Pure, Store-free [`InboxQueue`] contract for single-agent `agent/loop` dispatch
//! (distinct from kernel [`crate::EventQueue`]).

use crate::types::AgentId;
use crate::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InboxItemKind {
    Message,
    Command,
    WakeSignal,
    Timer,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxItem {
    pub id: String,
    pub scope_id: String,
    pub target_agent: AgentId,
    pub sender_principal: String,
    pub kind: InboxItemKind,
    pub seq: u64,
    pub created_at_ms: i64,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum InboxDisposition {
    Ack,
    Requeue,
    Reject { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InboxError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

impl InboxError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), retryable: false }
    }
}

impl fmt::Display for InboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for InboxError {}

/// Store-free ordered inbox abstraction consumed by `packages/agent`'s `agent/loop`.
pub trait InboxQueue: Send + Sync {
    /// Canonical subscription topic (e.g. `inbox:<ns>:<agent_id>`).
    fn topic(&self) -> &str;
    /// Append a new item and return its assigned monotonic sequence number.
    fn enqueue(&self, item: InboxItem) -> RefFut<'_, Result<u64, InboxError>>;
    /// Claim the next unclaimed item with `seq > after_seq` for `owner`.
    fn claim_next<'a>(
        &'a self,
        owner: &'a AgentId,
        after_seq: u64,
    ) -> RefFut<'a, Result<Option<InboxItem>, InboxError>>;
    /// Resolve a claimed item (`Ack`, `Requeue`, or `Reject`).
    fn resolve<'a>(
        &'a self,
        item_id: &'a str,
        disposition: InboxDisposition,
    ) -> RefFut<'a, Result<(), InboxError>>;
    /// Count currently queued (unclaimed) items.
    fn pending_count(&self) -> RefFut<'_, Result<usize, InboxError>>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock_or_recover;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct StubInboxQueue {
        topic: String,
        inner: Mutex<(u64, VecDeque<InboxItem>, Vec<InboxItem>)>,
    }

    impl StubInboxQueue {
        fn new(topic: impl Into<String>) -> Self {
            Self { topic: topic.into(), inner: Mutex::new((0, VecDeque::new(), Vec::new())) }
        }
    }

    impl InboxQueue for StubInboxQueue {
        fn topic(&self) -> &str { &self.topic }
        fn enqueue(&self, mut item: InboxItem) -> RefFut<'_, Result<u64, InboxError>> {
            Box::pin(async move {
                let mut g = lock_or_recover(&self.inner);
                g.0 += 1;
                item.seq = g.0;
                let seq = item.seq;
                g.1.push_back(item);
                Ok(seq)
            })
        }
        fn claim_next<'a>(
            &'a self,
            owner: &'a AgentId,
            after_seq: u64,
        ) -> RefFut<'a, Result<Option<InboxItem>, InboxError>> {
            Box::pin(async move {
                let mut g = lock_or_recover(&self.inner);
                let idx = g.1.iter().position(|i| i.target_agent == *owner && i.seq > after_seq);
                let item = idx.and_then(|pos| g.1.remove(pos));
                if let Some(ref it) = item {
                    g.2.push(it.clone());
                }
                Ok(item)
            })
        }
        fn resolve<'a>(
            &'a self,
            item_id: &'a str,
            disposition: InboxDisposition,
        ) -> RefFut<'a, Result<(), InboxError>> {
            Box::pin(async move {
                let mut g = lock_or_recover(&self.inner);
                let pos = g
                    .2
                    .iter()
                    .position(|i| i.id == item_id)
                    .ok_or_else(|| InboxError::new("E_NOT_CLAIMED", item_id))?;
                let item = g.2.remove(pos);
                if matches!(disposition, InboxDisposition::Requeue) {
                    g.1.push_front(item);
                }
                Ok(())
            })
        }
        fn pending_count(&self) -> RefFut<'_, Result<usize, InboxError>> {
            Box::pin(async move { Ok(lock_or_recover(&self.inner).1.len()) })
        }
    }

    #[tokio::test]
    async fn inbox_queue_claim_requeue_ack_roundtrip() {
        let aid = AgentId::new("worker1").unwrap();
        let q: &dyn InboxQueue = &StubInboxQueue::new(aid.inbox_topic("swarm").unwrap());
        assert_eq!(q.topic(), "inbox:swarm:worker1");
        let seq = q
            .enqueue(InboxItem {
                id: "qinput:1".into(),
                scope_id: "s1".into(),
                target_agent: aid.clone(),
                sender_principal: "human:alice".into(),
                kind: InboxItemKind::Message,
                seq: 0,
                created_at_ms: 100,
                payload: json!({"text": "hello"}),
            })
            .await
            .unwrap();
        assert_eq!(seq, 1);
        assert_eq!(q.pending_count().await.unwrap(), 1);
        let claimed = q.claim_next(&aid, 0).await.unwrap().unwrap();
        assert_eq!(claimed.id, "qinput:1");
        q.resolve("qinput:1", InboxDisposition::Requeue).await.unwrap();
        assert_eq!(q.pending_count().await.unwrap(), 1);
        let reclaimed = q.claim_next(&aid, 0).await.unwrap().unwrap();
        q.resolve(&reclaimed.id, InboxDisposition::Ack).await.unwrap();
        assert_eq!(q.pending_count().await.unwrap(), 0);
    }
}

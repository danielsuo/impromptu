//! Store-scope `ActorLiveness` plugin: expires stale `agent` Actor heartbeats after TTL.

use super::{
    ACTOR_LIVENESS_NAME, DEFAULT_ACTOR_TTL_MS, EVENT_TRACE_ACTOR_OFFLINE, TAG_STATUS_STARTING,
};
use crate::actors::{TAG_ACTOR, TAG_AGENT, TAG_HUMAN, TAG_OFFLINE};
use crate::path_locks::EVENT_CRON_TICK;
use crate::process::now_epoch_ms;
use crate::store_util::{has_tag, parse_after_event, read_edges, read_node, read_nodes};
use impromptu_core::{Context, Event, Func, Input, Output, Plugin, StateFn};
use impromptu_store::{
    CommitOp, Handle, Node, Precondition, StoreAfterCommit, EVENT_STORE_COMMIT_AFTER,
    STORE_PRINCIPAL,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

fn default_true() -> bool {
    true
}
fn default_ttl_ms() -> i64 {
    DEFAULT_ACTOR_TTL_MS
}

/// Store-scoped agent heartbeat TTL sweeper (`name() == "actor_liveness"`).
///
/// Marks stale `agent` Actors `offline` and releases orphaned `working_on` edges; never expires
/// `human` Actors regardless of age or missing heartbeats.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActorLiveness {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_ttl_ms")]
    pub ttl_ms: i64,
}

impl Default for ActorLiveness {
    fn default() -> Self {
        Self { enabled: true, ttl_ms: DEFAULT_ACTOR_TTL_MS }
    }
}

impl ActorLiveness {
    pub fn with_ttl_ms(ttl_ms: i64) -> Self {
        Self { enabled: true, ttl_ms }
    }
}

impl Plugin for ActorLiveness {
    fn name(&self) -> &str {
        ACTOR_LIVENESS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                ACTOR_LIVENESS_NAME,
                [EVENT_STORE_COMMIT_AFTER, EVENT_CRON_TICK],
                move |inp: Input, state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let Some(sf) = state else {
                            return Ok(Output::default());
                        };
                        match inp.event.kind.as_str() {
                            EVENT_CRON_TICK => {
                                let now_ms = inp
                                    .event
                                    .payload
                                    .get("now_ms")
                                    .and_then(Value::as_i64)
                                    .unwrap_or_else(now_epoch_ms);
                                cfg.sweep_stale(now_ms, &sf).await
                            }
                            EVENT_STORE_COMMIT_AFTER => {
                                cfg.on_after(&inp.event.payload, &sf).await
                            }
                            _ => Ok(Output::default()),
                        }
                    }
                },
            ),
            "Mark stale agent Actor nodes offline after heartbeat TTL and release orphaned working_on edges (never expiring human actors).",
            &[EVENT_TRACE_ACTOR_OFFLINE],
            &["node:*", "nodes?*", "edges?*"],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

impl ActorLiveness {
    async fn on_after(&self, payload: &Value, sf: &StateFn) -> Result<Output, String> {
        if self.ttl_ms <= 0 {
            return Ok(Output::default());
        }
        let Some(ev) = parse_after_event(payload) else {
            return Ok(Output::default());
        };
        if !ev.target.starts_with("agent:") || !matches!(ev.kind.as_str(), "node.put" | "node.tags_added") {
            return Ok(Output::default());
        }
        let Some(node) = read_node(sf, &ev.target).await? else {
            return Ok(Output::default());
        };
        let now_ms = if ev.created_at > 0 { ev.created_at } else { now_epoch_ms() };
        let mut out = Output::default();
        if let Some(apply) = self.expire_if_stale(&node, now_ms, sf).await? {
            out = out.with_emit(apply.into_event());
        }
        Ok(out)
    }

    async fn sweep_stale(&self, now_ms: i64, sf: &StateFn) -> Result<Output, String> {
        if self.ttl_ms <= 0 {
            return Ok(Output::default());
        }
        let agents = read_nodes(sf, "nodes?tags=actor,agent").await?;
        let mut out = Output::default();
        for node in agents {
            if let Some(apply) = self.expire_if_stale(&node, now_ms, sf).await? {
                out = out.with_emit(apply.into_event());
            }
        }
        Ok(out)
    }

    async fn expire_if_stale(
        &self,
        node: &Node,
        now_ms: i64,
        sf: &StateFn,
    ) -> Result<Option<StoreAfterCommit>, String> {
        if node.deleted
            || node.id.starts_with("human:")
            || has_tag(&node.tags, TAG_HUMAN)
            || !has_tag(&node.tags, TAG_ACTOR)
            || !has_tag(&node.tags, TAG_AGENT)
            || has_tag(&node.tags, TAG_OFFLINE)
        {
            return Ok(None);
        }
        let Some(hb_ms) = node
            .body
            .get("heartbeat_ms")
            .and_then(Value::as_i64)
            .or_else(|| node.body.pointer("/meta/heartbeat_ms").and_then(Value::as_i64))
            .filter(|ts| *ts > 0)
        else {
            return Ok(None);
        };
        let age_ms = now_ms.saturating_sub(hb_ms);
        if age_ms <= self.ttl_ms {
            return Ok(None);
        }
        // Keep verified live detached `proc://` pool children and prefix forks online across
        // transient Store/supervisor restart heartbeat gaps (identity-checked via `/proc` environ
        // so recycled PIDs never suppress expiry).
        if let Some(pid) = node
            .body
            .pointer("/meta/pid")
            .and_then(Value::as_u64)
            .and_then(|p| u32::try_from(p).ok())
        {
            let pool_trace = node
                .body
                .pointer("/meta/pool_trace_id")
                .or_else(|| node.body.pointer("/meta/trace_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if pool_trace.is_some_and(|tid| {
                crate::role_pool::is_live_detached_pool_child_pid(pid, Some(tid))
            }) {
                return Ok(None);
            }
            let bare = crate::actors::strip_agent_prefix(&node.id);
            let fork_of = crate::role_fork::fork_parent_of_tags(&node.tags).or_else(|| {
                node.body
                    .pointer("/meta/fork_of")
                    .and_then(Value::as_str)
                    .map(|s| crate::actors::strip_agent_prefix(s).to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
            });
            if let Some(ref trunk) = fork_of {
                if crate::role_fork::is_live_detached_fork_pid(pid, Some(bare), Some(trunk)) {
                    return Ok(None);
                }
            }
        }

        let work_edges = read_edges(sf, &format!("edges?src={}&kind=working_on", node.id)).await?;
        let mut released_tasks = Vec::new();
        let tag_actor = if node.id.starts_with("agent:") {
            node.id.clone()
        } else {
            STORE_PRINCIPAL.to_string()
        };
        let mut ops = vec![CommitOp::AddTags {
            id: node.id.clone(),
            tags: vec![TAG_OFFLINE.into()],
            actor: tag_actor,
        }];
        if has_tag(&node.tags, TAG_STATUS_STARTING) {
            ops.push(CommitOp::RemoveTags {
                id: node.id.clone(),
                tags: vec![TAG_STATUS_STARTING.into()],
                actor: STORE_PRINCIPAL.into(),
            });
        }
        for e in work_edges {
            let Ok(dst) = Handle::parse(&e.dst) else {
                continue;
            };
            released_tasks.push(e.dst);
            ops.push(CommitOp::DeleteEdge {
                src: e.src,
                dst,
                kind: Some(e.kind),
                actor: STORE_PRINCIPAL.into(),
            });
        }
        let ev_payload = json!({
            "actor_id": node.id,
            "heartbeat_ms": hb_ms,
            "age_ms": age_ms,
            "ttl_ms": self.ttl_ms,
            "released_tasks": released_tasks,
        });
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TRACE_ACTOR_OFFLINE.into(),
            target: node.id.clone(),
            payload: ev_payload.clone(),
            actor: STORE_PRINCIPAL.into(),
        });
        Ok(Some(StoreAfterCommit {
            preconditions: vec![Precondition::NodeVersion {
                id: node.id.clone(),
                expected: node.version,
            }],
            ops,
            on_ok_emit: vec![Event::new(EVENT_TRACE_ACTOR_OFFLINE, ev_payload)],
        }))
    }
}

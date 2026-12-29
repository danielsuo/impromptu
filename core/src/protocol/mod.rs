//! Pure two-method `Protocol` (`bind`, `on`) trait and wire types (zero I/O, zero `state`/`agent` imports).

use crate::tool::ToolSpec;
use crate::types::AgentId;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MAX_PROTOCOL_TARGET_BYTES: usize = 8 * 1024;
pub const MAX_PROTOCOL_BODY_BYTES: usize = 16 * 1024;

/// Returned by `Protocol::bind()` when an agent process joins a protocol.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Protocol-local identity minted and registered by `bind()` (no colon).
    pub agent_id: AgentId,
    /// Plain Markdown (`PROTOCOL.md`) pinned into epoch-frozen `system[1]`.
    pub pinned_instructions: String,
    /// Exact typed move tools this agent may call.
    pub tools: Vec<ToolSpec>,
}

/// Fabric event delivered to `Protocol::on(&event)` (distinct from `crate::types::Event`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub topic: String,
    pub kind: String,
    pub seq: u64,
    pub sender: Option<String>,
    pub payload: Value,
}

/// Pure, Store-free actions returned by `Protocol::on(&event)` and executed by `imp`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    /// Publish a targeted wake/directive to `inbox:<ns>:<to>`.
    Send { to: AgentId, kind: String, payload: Value },
    /// Publish a topic event (e.g., `<ns>.*` or shared `channel:<id>`).
    Emit { topic: String, kind: String, payload: Value },
    /// Request spawning a child agent/scope under the structured nursery.
    Spawn { scope_id: String, spec: Value },
    /// Request cascading cancellation of a child agent/scope.
    Cancel { target: String, reason: String },
    /// Schedule a durable timer event at `at_ms` (UTC epoch ms).
    Schedule { timer_id: String, at_ms: i64, topic: String, payload: Value },
}

/// Complete, Store-free two-method protocol contract (`namespace` comes from `package.toml`).
pub trait Protocol: Send + Sync {
    /// Register the joining agent, mint its protocol-scoped `AgentId`, and return its binding.
    fn bind(&self) -> Binding;
    /// React to a fabric event and return follow-up actions (`vec![]` for no-op).
    fn on(&self, event: &Event) -> Vec<Action>;
}

/// Linear global budget (`i64 >= 0` for additive fields) enforced across a scope tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScopeBudget {
    pub tokens: i64,
    pub cost_micros: i64,
    pub steps: i64,
    pub agents: i64,
    pub global_repairs: i64,
    pub deadline_ms: i64,
    pub max_depth: i64,
}

impl ScopeBudget {
    pub fn validate(&self) -> Result<(), String> {
        for (name, val) in [
            ("tokens", self.tokens),
            ("cost_micros", self.cost_micros),
            ("steps", self.steps),
            ("agents", self.agents),
            ("global_repairs", self.global_repairs),
            ("deadline_ms", self.deadline_ms),
            ("max_depth", self.max_depth),
        ] {
            if val < 0 {
                return Err(format!("ScopeBudget.{name} must be non-negative (got {val})"));
            }
        }
        Ok(())
    }

    /// Conserves linear additive budgets (`1 + child.agents` for spawning child) and tightens
    /// `deadline_ms` and `max_depth` monotonically.
    pub fn try_split(&self, child: &Self) -> Result<Self, String> {
        self.validate()?;
        child.validate()?;
        if self.max_depth < 1 {
            return Err("parent max_depth < 1 cannot spawn child scope".into());
        }
        if child.max_depth > self.max_depth - 1 {
            return Err("child max_depth exceeds parent max_depth - 1".into());
        }
        if child.deadline_ms > self.deadline_ms {
            return Err("child deadline_ms exceeds parent deadline_ms".into());
        }
        let child_agents_cost = child
            .agents
            .checked_add(1)
            .ok_or_else(|| "child agents budget overflow".to_string())?;
        Ok(Self {
            tokens: self.tokens.checked_sub(child.tokens).filter(|&v| v >= 0)
                .ok_or_else(|| "insufficient tokens budget for split".to_string())?,
            cost_micros: self.cost_micros.checked_sub(child.cost_micros).filter(|&v| v >= 0)
                .ok_or_else(|| "insufficient cost_micros budget for split".to_string())?,
            steps: self.steps.checked_sub(child.steps).filter(|&v| v >= 0)
                .ok_or_else(|| "insufficient steps budget for split".to_string())?,
            agents: self.agents.checked_sub(child_agents_cost).filter(|&v| v >= 0)
                .ok_or_else(|| "insufficient agents budget for split".to_string())?,
            global_repairs: self.global_repairs.checked_sub(child.global_repairs).filter(|&v| v >= 0)
                .ok_or_else(|| "insufficient global_repairs budget for split".to_string())?,
            deadline_ms: self.deadline_ms,
            max_depth: self.max_depth,
        })
    }

    pub fn try_debit(&self, tokens: i64, cost_micros: i64, steps: i64, repairs: i64) -> Result<Self, String> {
        self.validate()?;
        if tokens < 0 || cost_micros < 0 || steps < 0 || repairs < 0 {
            return Err("debit deltas must be non-negative".into());
        }
        Ok(Self {
            tokens: self.tokens.checked_sub(tokens).filter(|&v| v >= 0)
                .ok_or_else(|| "tokens budget exhausted".to_string())?,
            cost_micros: self.cost_micros.checked_sub(cost_micros).filter(|&v| v >= 0)
                .ok_or_else(|| "cost_micros budget exhausted".to_string())?,
            steps: self.steps.checked_sub(steps).filter(|&v| v >= 0)
                .ok_or_else(|| "steps budget exhausted".to_string())?,
            agents: self.agents,
            global_repairs: self.global_repairs.checked_sub(repairs).filter(|&v| v >= 0)
                .ok_or_else(|| "global_repairs budget exhausted".to_string())?,
            deadline_ms: self.deadline_ms,
            max_depth: self.max_depth,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EffectClass {
    Pure,
    Sandboxed,
    Compensable,
    OneWay,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum VisibilityMode {
    Open,
    BlindedUntil {
        barrier_state: String,
        anonymize_on_project: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    SyncTurn,
    AsyncStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReplayMode {
    JournalReplay,
    StatelessSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationalProfile {
    pub delivery: DeliveryMode,
    pub replay: ReplayMode,
    pub strip_thoughts_at_boundary: bool,
}

/// Exact-equality match for `inbox:<ns>:<agent_id>` / `channel:<id>`, and delimiter-bounded
/// `<ns>.` prefix match for `<ns>.*` coordinator subscriptions (`INV-AC-16`).
pub fn topic_matches_subscription(subscription: &str, event_topic: &str) -> bool {
    if let Some(ns) = subscription.strip_suffix(".*") {
        !ns.is_empty()
            && event_topic.starts_with(ns)
            && event_topic.as_bytes().get(ns.len()) == Some(&b'.')
    } else {
        subscription == event_topic
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::DoorClass;
    use crate::types::{IfcLabel, TrustClass};
    use schemars::schema_for;
    use serde_json::json;

    struct EchoProtocol;

    impl Protocol for EchoProtocol {
        fn bind(&self) -> Binding {
            Binding {
                agent_id: AgentId::new("worker1").unwrap(),
                pinned_instructions: "Follow swarm protocol.".into(),
                tools: vec![ToolSpec::new("move_claim", "Claim work", json!({"type": "object"}))
                    .with_door(DoorClass::TwoWay)],
            }
        }

        fn on(&self, event: &Event) -> Vec<Action> {
            if event.kind == "ping" {
                vec![Action::Send {
                    to: AgentId::new("worker2").unwrap(),
                    kind: "pong".into(),
                    payload: event.payload.clone(),
                }]
            } else {
                vec![]
            }
        }
    }

    #[test]
    fn protocol_bind_on_and_wire_types_roundtrip() {
        let p = EchoProtocol;
        let b = p.bind();
        assert_eq!(b.agent_id.inbox_topic("swarm").unwrap(), "inbox:swarm:worker1");
        assert_eq!(b.tools[0].door, DoorClass::TwoWay);

        let ev = Event {
            topic: "inbox:swarm:worker1".into(),
            kind: "ping".into(),
            seq: 7,
            sender: Some("swarm:lead".into()),
            payload: json!({"n": 1}),
        };
        let actions = p.on(&ev);
        assert_eq!(actions.len(), 1);
        let raw_act = serde_json::to_value(&actions[0]).unwrap();
        assert_eq!(raw_act["action"], json!("send"));
        assert_eq!(serde_json::from_value::<Action>(raw_act).unwrap(), actions[0]);

        // Ensure `Action` covers all 5 canonical `specs/agentic-calculus.md` variants and `deny_unknown_fields`.
        for act in [
            Action::Emit { topic: "swarm.tick".into(), kind: "tick".into(), payload: json!({}) },
            Action::Spawn { scope_id: "s1".into(), spec: json!({"role": "worker"}) },
            Action::Cancel { target: "s1".into(), reason: "done".into() },
            Action::Schedule { timer_id: "t1".into(), at_ms: 1000, topic: "swarm.t".into(), payload: json!({}) },
        ] {
            let v = serde_json::to_value(&act).unwrap();
            assert_eq!(serde_json::from_value::<Action>(v).unwrap(), act);
        }
        assert!(serde_json::from_value::<Event>(json!({
            "topic": "a", "kind": "k", "seq": 1, "sender": null, "payload": {}, "extra": 1
        })).is_err());

        let vis = VisibilityMode::BlindedUntil {
            barrier_state: "commit_done".into(),
            anonymize_on_project: true,
        };
        let prof = OperationalProfile {
            delivery: DeliveryMode::AsyncStore,
            replay: ReplayMode::JournalReplay,
            strip_thoughts_at_boundary: true,
        };
        assert_eq!(serde_json::from_value::<VisibilityMode>(serde_json::to_value(&vis).unwrap()).unwrap(), vis);
        assert_eq!(serde_json::from_value::<OperationalProfile>(serde_json::to_value(&prof).unwrap()).unwrap(), prof);
        assert_eq!(serde_json::to_value(EffectClass::Compensable).unwrap(), json!("compensable"));
        assert!(serde_json::to_value(schema_for!(Binding)).unwrap().get("properties").is_some());
        // Reference `IfcLabel` / `TrustClass` compatibility check from `crate::types`.
        let lbl = IfcLabel::workspace_wide(TrustClass::InternalTool);
        assert!(!lbl.trust_class.is_tainted());
    }

    #[test]
    fn scope_budget_split_debit_and_topic_isolation() {
        let parent = ScopeBudget {
            tokens: 1000,
            cost_micros: 500,
            steps: 20,
            agents: 3,
            global_repairs: 2,
            deadline_ms: 10_000,
            max_depth: 2,
        };
        let child = ScopeBudget {
            tokens: 400,
            cost_micros: 200,
            steps: 5,
            agents: 1,
            global_repairs: 1,
            deadline_ms: 9_000,
            max_depth: 1,
        };
        let rem = parent.try_split(&child).unwrap();
        assert_eq!(rem.tokens, 600);
        assert_eq!(rem.agents, 1); // 3 - (1 self + 1 child.agents)
        assert!(parent.try_split(&ScopeBudget { max_depth: 2, ..child }).is_err());
        assert!(parent.try_split(&ScopeBudget { deadline_ms: 10_001, ..child }).is_err());
        assert!(rem.try_debit(601, 0, 0, 0).is_err());
        assert_eq!(rem.try_debit(100, 50, 2, 1).unwrap().tokens, 500);

        assert!(topic_matches_subscription("inbox:swarm:worker1", "inbox:swarm:worker1"));
        assert!(!topic_matches_subscription("inbox:swarm:worker1", "inbox:swarm:worker10"));
        assert!(topic_matches_subscription("swarm.*", "swarm.move"));
        assert!(!topic_matches_subscription("swarm.*", "swarm2.move"));
    }
}


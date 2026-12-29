//! Pure single-agent (`trait Agent`) and trigger-driven, lineage-preserving (`trait Compactor`)
//! contracts (`specs/packages.md` §2.3.2, `INV-PKG-05`, `T-PKG-04`).

use super::model::ReasoningEffort;
use super::wire::{ContentBlock, TurnCompletionStatus};
use crate::types::AgentId;
use crate::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRunRequest {
    pub run_id: String,
    pub agent_id: AgentId,
    pub scope_id: String,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<ContentBlock>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_steps: Option<u32>,
    #[serde(default)]
    pub meta: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRunOutcome {
    pub run_id: String,
    pub status: TurnCompletionStatus,
    pub output_text: String,
    #[serde(default)]
    pub steps: u32,
    #[serde(default)]
    pub meta: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub retryable: bool,
}

impl AgentError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), retryable: false }
    }
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for AgentError {}

/// Single-agent execution contract shared by default `packages/agent` and adapters wrapping
/// external `contract:agent_runtime@1` packages.
pub trait Agent: Send + Sync {
    /// Stable runtime identifier (e.g., `"imp.agent"`, `"claude"`, `"codex"`, `"acp"`).
    fn id(&self) -> &str;
    /// Run one bounded agent invocation within an active scope/session.
    fn run(&self, req: AgentRunRequest) -> RefFut<'_, Result<AgentRunOutcome, AgentError>>;
    /// Request cooperative cancellation of an in-flight invocation.
    fn cancel<'a>(&'a self, run_id: &'a str) -> RefFut<'a, Result<(), AgentError>>;
}

/// Lifecycle hooks on which a `Compactor` may elect to fire.
/// The host emits these events; the algorithm decides whether to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
pub enum CompactionTrigger {
    #[serde(rename = "tool.done")]
    ToolDone,
    #[serde(rename = "turn.done")]
    TurnDone,
    #[serde(rename = "high_water")]
    HighWater,
    #[serde(rename = "scope.closed")]
    ScopeClosed,
    #[serde(rename = "idle.tick")]
    IdleTick,
}

impl CompactionTrigger {
    pub const ALL: &'static [Self] = &[
        Self::ToolDone,
        Self::TurnDone,
        Self::HighWater,
        Self::ScopeClosed,
        Self::IdleTick,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ToolDone => "tool.done",
            Self::TurnDone => "turn.done",
            Self::HighWater => "high_water",
            Self::ScopeClosed => "scope.closed",
            Self::IdleTick => "idle.tick",
        }
    }
}

/// Lightweight, zero-I/O snapshot passed to `Compactor::should_run`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionProbe {
    pub trigger: CompactionTrigger,
    pub scope_id: String,
    pub item_count: usize,
    pub est_tokens: u64,
    pub total_bytes: u64,
    pub budget: CompactionBudget,
    /// Present on `tool.done` (bytes of the just-completed tool result).
    pub last_tool_output_bytes: Option<u64>,
    /// Present on `idle.tick` (elapsed idle milliseconds since last activity).
    pub idle_ms: Option<u64>,
    /// Monotonic count of prior compactions in this scope/epoch.
    pub prior_compactions: u32,
    /// True when the caller is already inside a compaction pass (prevents recursion).
    pub in_compaction: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CompactionDecision {
    Skip,
    /// Run synchronously before the next model step or scope exit.
    RunBlocking,
    /// Run asynchronously out-of-band (e.g., pre-write a summary node to Store).
    RunBackground,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionBudget {
    pub max_output_tokens: u64,
    pub max_output_bytes: u64,
    pub min_kept_tail_items: usize,
    pub max_derived_from: usize,
    pub max_wall_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpanItem {
    pub id: String,
    pub kind: String,
    pub est_tokens: u64,
    pub bytes: u64,
    /// Optional atomic grouping key (e.g., ToolCall/ToolResult pair ID);
    /// the host rejects cuts that split items sharing a `pair_group`.
    pub pair_group: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeSpan {
    pub scope_id: String,
    pub epoch: u64,
    pub items: Vec<SpanItem>,
}

/// Byte-identical, immutable slots that a `Compactor` may inspect for context
/// (or budget accounting) but MUST NEVER rewrite, drop, or fold into `compressed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PinnedSlots {
    pub reserved_tokens: u64,
    pub reserved_bytes: u64,
    /// Opaque SHA-256 digests of pinned slots (e.g., tools, system[0], system[1]).
    pub slot_digests: Vec<(String, String)>,
    /// Item IDs inside `span` that MUST remain verbatim in `kept_tail` or pinned output.
    pub pinned_item_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionOutput {
    /// Replacement summary item(s); serialized bytes MUST be <= `budget.max_output_bytes`.
    pub compressed: Vec<SpanItem>,
    /// Contiguous suffix of `span.items` IDs preserved verbatim (no split `pair_group`).
    pub kept_tail: Vec<String>,
    /// Non-empty lineage back-pointers covering dropped/folded `span.items` IDs.
    pub derived_from: Vec<String>,
    /// Count of folded source IDs omitted when `derived_from` hit `max_derived_from`.
    pub sources_elided: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactionError {
    pub code: String,
    pub message: String,
}

impl CompactionError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

impl fmt::Display for CompactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for CompactionError {}

/// Generic, trigger-driven, lineage-preserving compaction contract (`contract:compactor@1`).
pub trait Compactor: Send + Sync {
    fn id(&self) -> &str;
    /// Non-empty static set of hooks this algorithm subscribes to.
    fn triggers(&self) -> &[CompactionTrigger];
    /// Pure, fast, deterministic predicate (no I/O, no LLM call).
    /// MUST return `Skip` when `probe.in_compaction == true`.
    fn should_run(&self, probe: &CompactionProbe) -> CompactionDecision;
    /// Produce a budgeted, lineage-preserving projection of `span`.
    fn compact(
        &self,
        span: NodeSpan,
        pinned: PinnedSlots,
        budget: CompactionBudget,
    ) -> RefFut<'_, Result<CompactionOutput, CompactionError>>;
}

/// Host-enforced postcondition verification for [`Compactor`] outputs (`INV-PKG-05`, `T-PKG-04`).
pub fn validate_compaction_output(
    span: &NodeSpan,
    pinned: &PinnedSlots,
    budget: &CompactionBudget,
    out: &CompactionOutput,
) -> Result<(), CompactionError> {
    if out.kept_tail.len() > span.items.len() {
        return Err(CompactionError::new("E_COMPACT_TAIL", "kept_tail exceeds span length"));
    }
    let split_idx = span.items.len() - out.kept_tail.len();
    let (folded, kept) = span.items.split_at(split_idx);
    for (item, id) in kept.iter().zip(out.kept_tail.iter()) {
        if item.id != *id {
            return Err(CompactionError::new(
                "E_COMPACT_TAIL",
                "kept_tail must be an exact contiguous suffix of span.items",
            ));
        }
    }
    if out.kept_tail.len() < budget.min_kept_tail_items.min(span.items.len()) {
        return Err(CompactionError::new(
            "E_COMPACT_TAIL",
            "kept_tail violates min_kept_tail_items",
        ));
    }

    let kept_ids: BTreeSet<&str> = kept.iter().map(|i| i.id.as_str()).collect();
    for pin_id in &pinned.pinned_item_ids {
        if span.items.iter().any(|i| i.id == *pin_id) && !kept_ids.contains(pin_id.as_str()) {
            return Err(CompactionError::new(
                "E_COMPACT_PINNED_DROPPED",
                format!("pinned item '{pin_id}' was folded or dropped"),
            ));
        }
    }

    let folded_groups: BTreeSet<&str> =
        folded.iter().filter_map(|i| i.pair_group.as_deref()).collect();
    for item in kept {
        if let Some(ref pg) = item.pair_group {
            if folded_groups.contains(pg.as_str()) {
                return Err(CompactionError::new(
                    "E_COMPACT_PAIR_SPLIT",
                    format!("pair_group '{pg}' split across compaction cut"),
                ));
            }
        }
    }

    let compressed_bytes = serde_json::to_vec(&out.compressed)
        .map(|v| v.len() as u64)
        .unwrap_or(u64::MAX);
    if compressed_bytes > budget.max_output_bytes {
        return Err(CompactionError::new(
            "E_COMPACT_BUDGET",
            format!("compressed bytes {compressed_bytes} > max_output_bytes {}", budget.max_output_bytes),
        ));
    }
    let compressed_tokens: u64 =
        out.compressed.iter().fold(0u64, |acc, it| acc.saturating_add(it.est_tokens));
    if compressed_tokens > budget.max_output_tokens {
        return Err(CompactionError::new(
            "E_COMPACT_BUDGET",
            format!("compressed tokens {compressed_tokens} > max_output_tokens {}", budget.max_output_tokens),
        ));
    }

    if out.derived_from.len() > budget.max_derived_from {
        return Err(CompactionError::new(
            "E_COMPACT_LINEAGE",
            "derived_from exceeds max_derived_from",
        ));
    }
    let folded_ids: BTreeSet<&str> = folded.iter().map(|i| i.id.as_str()).collect();
    let mut seen_derived = BTreeSet::new();
    for d in &out.derived_from {
        if !folded_ids.contains(d.as_str()) {
            return Err(CompactionError::new(
                "E_COMPACT_LINEAGE",
                format!("derived_from '{d}' does not belong to folded prefix"),
            ));
        }
        if !seen_derived.insert(d.as_str()) {
            return Err(CompactionError::new(
                "E_COMPACT_LINEAGE",
                format!("duplicate derived_from '{d}'"),
            ));
        }
    }
    if !folded.is_empty() && budget.max_derived_from > 0 && out.derived_from.is_empty() {
        return Err(CompactionError::new(
            "E_COMPACT_LINEAGE",
            "derived_from must be non-empty when items are folded",
        ));
    }
    let accounted = (out.derived_from.len() as u64).saturating_add(out.sources_elided);
    if accounted != folded.len() as u64 {
        return Err(CompactionError::new(
            "E_COMPACT_LINEAGE",
            format!("lineage mismatch: derived_from + sources_elided = {accounted} != {}", folded.len()),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct StubAgent;

    impl Agent for StubAgent {
        fn id(&self) -> &str { "stub.agent" }
        fn run(&self, req: AgentRunRequest) -> RefFut<'_, Result<AgentRunOutcome, AgentError>> {
            Box::pin(async move {
                Ok(AgentRunOutcome {
                    run_id: req.run_id,
                    status: TurnCompletionStatus::Completed,
                    output_text: format!("echo:{}", req.prompt),
                    steps: 1,
                    meta: Value::Null,
                })
            })
        }
        fn cancel<'a>(&'a self, _run_id: &'a str) -> RefFut<'a, Result<(), AgentError>> {
            Box::pin(async { Ok(()) })
        }
    }

    struct StubCompactor;

    impl Compactor for StubCompactor {
        fn id(&self) -> &str { "stub.compactor" }
        fn triggers(&self) -> &[CompactionTrigger] { CompactionTrigger::ALL }
        fn should_run(&self, probe: &CompactionProbe) -> CompactionDecision {
            if probe.in_compaction {
                return CompactionDecision::Skip;
            }
            if probe.est_tokens > probe.budget.max_output_tokens {
                CompactionDecision::RunBlocking
            } else {
                CompactionDecision::Skip
            }
        }
        fn compact(
            &self,
            span: NodeSpan,
            _pinned: PinnedSlots,
            budget: CompactionBudget,
        ) -> RefFut<'_, Result<CompactionOutput, CompactionError>> {
            Box::pin(async move {
                let keep = budget.min_kept_tail_items.min(span.items.len());
                let split = span.items.len() - keep;
                let derived: Vec<String> =
                    span.items[..split].iter().take(budget.max_derived_from).map(|i| i.id.clone()).collect();
                let elided = (split as u64).saturating_sub(derived.len() as u64);
                Ok(CompactionOutput {
                    compressed: vec![SpanItem {
                        id: "sum:1".into(),
                        kind: "summary".into(),
                        est_tokens: 10,
                        bytes: 32,
                        pair_group: None,
                        payload: json!({"text": "ok"}),
                    }],
                    kept_tail: span.items[split..].iter().map(|i| i.id.clone()).collect(),
                    derived_from: derived,
                    sources_elided: elided,
                })
            })
        }
    }

    fn item(id: &str, pair_group: Option<&str>) -> SpanItem {
        SpanItem {
            id: id.into(),
            kind: "msg".into(),
            est_tokens: 20,
            bytes: 64,
            pair_group: pair_group.map(str::to_string),
            payload: json!({"id": id}),
        }
    }

    #[tokio::test]
    async fn agent_and_compactor_contracts_and_t_pkg_04_oracles() {
        let agent = StubAgent;
        let out = agent
            .run(AgentRunRequest {
                run_id: "r1".into(),
                agent_id: AgentId::new("worker1").unwrap(),
                scope_id: "scope:1".into(),
                prompt: "hi".into(),
                attachments: vec![],
                model: None,
                effort: Some(ReasoningEffort::Low),
                max_steps: Some(4),
                meta: Value::Null,
            })
            .await
            .unwrap();
        assert_eq!(out.output_text, "echo:hi");
        agent.cancel("r1").await.unwrap();

        let comp = StubCompactor;
        let budget = CompactionBudget {
            max_output_tokens: 100,
            max_output_bytes: 512,
            min_kept_tail_items: 1,
            max_derived_from: 32,
            max_wall_ms: 500,
        };
        let mut probe = CompactionProbe {
            trigger: CompactionTrigger::HighWater,
            scope_id: "s1".into(),
            item_count: 3,
            est_tokens: 200,
            total_bytes: 500,
            budget,
            last_tool_output_bytes: None,
            idle_ms: None,
            prior_compactions: 0,
            in_compaction: true,
        };
        assert_eq!(comp.should_run(&probe), CompactionDecision::Skip);
        probe.in_compaction = false;
        assert_eq!(comp.should_run(&probe), CompactionDecision::RunBlocking);

        let span = NodeSpan {
            scope_id: "s1".into(),
            epoch: 1,
            items: vec![item("n1", None), item("n2", Some("p1")), item("n3", Some("p1"))],
        };
        let pinned = PinnedSlots {
            reserved_tokens: 10,
            reserved_bytes: 10,
            slot_digests: vec![("system[1]".into(), "deadbeef".into())],
            pinned_item_ids: vec!["n3".into()],
        };
        let good = CompactionOutput {
            compressed: vec![item("sum", None)],
            kept_tail: vec!["n2".into(), "n3".into()],
            derived_from: vec!["n1".into()],
            sources_elided: 0,
        };
        assert!(validate_compaction_output(&span, &pinned, &budget, &good).is_ok());

        // T-PKG-04 (b) budget overflow
        let mut bad_budget = good.clone();
        bad_budget.compressed[0].est_tokens = 999;
        assert_eq!(
            validate_compaction_output(&span, &pinned, &budget, &bad_budget).unwrap_err().code,
            "E_COMPACT_BUDGET"
        );
        // T-PKG-04 (c)/(d) split pair_group or dropped pin
        let split_pair = CompactionOutput {
            compressed: vec![item("sum", None)],
            kept_tail: vec!["n3".into()],
            derived_from: vec!["n1".into(), "n2".into()],
            sources_elided: 0,
        };
        assert_eq!(
            validate_compaction_output(&span, &pinned, &budget, &split_pair).unwrap_err().code,
            "E_COMPACT_PAIR_SPLIT"
        );
        // T-PKG-04 (e) duplicate/forged derived_from
        let mut bad_lineage = good.clone();
        bad_lineage.derived_from = vec!["n2".into()];
        assert_eq!(
            validate_compaction_output(&span, &pinned, &budget, &bad_lineage).unwrap_err().code,
            "E_COMPACT_LINEAGE"
        );
        // T-PKG-04: all 5 triggers, pinned drop, sources_elided accounting, wire_schema_bundle & QuotaScope alias
        let seen_triggers: Vec<Value> = comp.triggers().iter().map(|t| json!(t)).collect();
        assert_eq!(seen_triggers, vec![json!("tool.done"), json!("turn.done"), json!("high_water"), json!("scope.closed"), json!("idle.tick")]);
        let dropped_pin = CompactionOutput {
            compressed: vec![item("sum", None)],
            kept_tail: vec![],
            derived_from: vec!["n1".into(), "n2".into(), "n3".into()],
            sources_elided: 0,
        };
        assert_eq!(validate_compaction_output(&span, &pinned, &CompactionBudget { min_kept_tail_items: 0, ..budget }, &dropped_pin).unwrap_err().code, "E_COMPACT_PINNED_DROPPED");

        let mut bad_elided = good.clone();
        bad_elided.sources_elided = 2;
        assert_eq!(validate_compaction_output(&span, &pinned, &budget, &bad_elided).unwrap_err().code, "E_COMPACT_LINEAGE");

        let wire_bundle = super::super::wire::wire_schema_bundle();
        assert_eq!(wire_bundle["contract"], "agent_runtime");
        assert_eq!(
            serde_json::from_value::<super::super::models_wire::QuotaScope>(json!("personal")).unwrap(),
            super::super::models_wire::QuotaScope::PersonalUnlimited
        );
        assert!(super::super::wire::AgentUsageEvent::compute_id("k1").starts_with("uev-"));
    }
}

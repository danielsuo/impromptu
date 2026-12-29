//! `impromptu_insights` (`packages/insights`): proactive friction & dream-observation diagnostics,
//! silent background [`Lightbulb`] `idea` policy, and structured `SKILL.md` hinted-vs-read
//! telemetry + [`SkillPruneAudit`] policy.
//!
//! Zero `rusqlite`, zero `impromptu_tape`, and zero `impromptu_turn` dependencies; `impromptu_store`
//! is gated behind the opt-in `store` feature (`default = []`).

#![forbid(unsafe_code)]

pub mod friction;
pub mod lightbulb;
mod local_io;
pub mod plugin_rpc;
pub mod skill_telemetry;
pub mod tape_io;

pub use friction::{
    diagnose_events, diagnose_friction, diagnose_friction_from_entries,
    diagnose_friction_with_source, distill_dream_observations, distill_tape_log_observations,
    format_friction_report, ContextualTip, DistilledTapeObservation, DreamDistillInput,
    DreamDistillReport, FrictionDiagnosisInput, FrictionDiagnosisReport, FrictionSignal,
    LearningSuggestion, SignalKind, SuggestionKind, TipCategory, DEFAULT_DREAM_DISTILL_LIMIT,
    DEFAULT_FRICTION_EVENT_LIMIT, DEFAULT_MAX_SUGGESTIONS, DEFAULT_MAX_TIPS,
    DEFAULT_MIN_CONFIDENCE, MAX_FRICTION_EVENT_LIMIT, MAX_SUGGESTIONS_CAP, MAX_TIPS_CAP,
    METHOD_INSIGHTS_DIAGNOSE_FRICTION, METHOD_INSIGHTS_DISTILL_DREAM,
};
pub use lightbulb::{
    idea_node_id, normalize_fingerprint, stable_idea_key, IdeaProposal, Lightbulb, LightbulbEval,
    LightbulbSignals, SignalBucket, EDGE_IDEA_DISMISSED_BY, EDGE_IDEA_PROMOTED_TO,
    EVENT_INSIGHTS_IDEA_PROPOSED, EVENT_TURN_ERROR, IDEA_STATUS_DISMISSED, IDEA_STATUS_OPEN,
    IDEA_STATUS_PROMOTED, KIND_IDEA, LIGHTBULB_EVENTS, LIGHTBULB_NAME, LIGHTBULB_PRINCIPAL,
    STATE_LIGHTBULB_SIGNALS,
};
pub use plugin_rpc::{
    build_insights_plugin, insights_contract_methods, insights_host_methods,
    insights_plugin_methods, methods, run_plugin_io, run_stdio_plugin, InsightsEnvConfig,
    InsightsPluginRuntime, INSIGHTS_CONSUMED_EVENTS, INSIGHTS_PACKAGE_TOML, INSIGHTS_PLUGIN_TOML,
    PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION,
};
pub use skill_telemetry::{
    build_skill_prune_audit, collect_skill_telemetry, collect_skill_telemetry_from_entries,
    collect_skill_telemetry_with_source, format_skill_prune_audit_report,
    format_skill_telemetry_report, run_skill_prune_audit, run_skill_prune_audit_at,
    MalformedSkillDoc, PruneAuditTrigger, SkillPruneAudit, SkillPruneAuditEval,
    SkillPruneAuditInput, SkillPruneAuditReport, SkillPruneAuditState, SkillPruneCandidate,
    SkillPruneReason, SkillReadStat, SkillReadStatus, SkillTelemetryInput, SkillTelemetryReport,
    DEFAULT_AUDIT_INTERVAL_SECS, DEFAULT_AUDIT_LOW_READ_THROUGH_PCT, DEFAULT_AUDIT_MAX_CANDIDATES,
    DEFAULT_AUDIT_MIN_HINTS_FOR_LOW_READ, DEFAULT_AUDIT_MIN_SESSIONS, EVENT_CRON_TICK,
    EVENT_INSIGHTS_SKILL_PRUNE_AUDIT, EVENT_TRACE_MODEL_GENERATION_CHANGED,
    EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST, EVENT_TRACE_SPARE_QUOTA_DISPATCH,
    METHOD_INSIGHTS_SKILL_PRUNE_AUDIT, METHOD_INSIGHTS_SKILL_TELEMETRY, SKILL_PRUNE_AUDIT_EVENTS,
    SKILL_PRUNE_AUDIT_NAME, SKILL_PRUNE_AUDIT_PRINCIPAL, SPARE_QUOTA_AUDIT_PRIORITY,
    SPARE_QUOTA_AUDIT_TAGS, STATE_SKILL_PRUNE_AUDIT,
};
pub use tape_io::{
    extract_branch, extract_skills_usage_from_state, infer_partition_root, read_tape_log,
    resolve_traces_db_path, traces_db_path_for_store, truncate_utf8_bytes, ExtractedSkillsUsage,
    InsightsPartition, SkillUsageItem, SkillUsageRecord, SkillUsageSummary, TapeHeader, TapeLog,
    TapeNode, TapeRecord, TapeRpcTraceClient, TraceEntry, TraceSource,
};

/// Returns the pure `impromptu_core::state` graph schemas (`idea`, `decision`, `promoted_to`,
/// `dismissed_by`) owned by `packages/insights` with zero `impromptu_store` dependency.
pub fn insights_graph_schemas() -> Result<
    (
        Vec<impromptu_core::state::NodeSchema>,
        Vec<impromptu_core::state::EdgeSchema>,
    ),
    String,
> {
    use impromptu_core::state::{ActorHandleKind, EdgeKind, EdgeSchema, NodeKind, NodeSchema};
    let nodes = vec![
        NodeSchema::new(NodeKind::new(KIND_IDEA)?),
        NodeSchema::new(NodeKind::new("decision")?),
    ];
    let edges = vec![
        EdgeSchema::new(
            EdgeKind::new(EDGE_IDEA_PROMOTED_TO)?,
            [
                NodeKind::new(KIND_IDEA)?,
                NodeKind::new("feedback_record")?,
                NodeKind::new("message")?,
            ],
            [NodeKind::new("decision")?, NodeKind::new("task")?],
        ),
        EdgeSchema::new(
            EdgeKind::new(EDGE_IDEA_DISMISSED_BY)?,
            [NodeKind::new(KIND_IDEA)?],
            std::iter::empty(),
        )
        .with_to_actors([ActorHandleKind::Human, ActorHandleKind::Agent]),
    ];
    Ok((nodes, edges))
}

/// Registers the `packages/insights` graph node/edge schemas (`idea`, `decision`, `promoted_to`,
/// `dismissed_by`) in `reg` (idempotent across shared node/edge declarations).
#[cfg(feature = "store")]
pub fn register_insights_graph_schemas(
    reg: &mut impromptu_store::GraphSchemaRegistry,
) -> Result<(), String> {
    let (nodes, edges) = insights_graph_schemas()?;
    for schema in nodes {
        if reg.node_schema(schema.kind.as_str()).is_none_or(|cur| cur != &schema) {
            reg.register_node(schema)?;
        }
    }
    for schema in edges {
        if reg.edge_schema(schema.kind.as_str()).is_none_or(|cur| cur != &schema) {
            reg.register_edge(schema)?;
        }
    }
    Ok(())
}

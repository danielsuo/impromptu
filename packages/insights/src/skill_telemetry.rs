//! Structured `SKILL.md` hinted-vs-read telemetry over `Tape` logs and `tape/*` traces, plus the
//! decoupled [`SkillPruneAudit`] periodic/on-demand pruning audit policy (`core::Plugin`).
//!
//! Compatible with `SpareQuota` (`trace.spare_quota_dispatch` trigger and optional CAS-deduplicated
//! `spare-quota` + `backlog` P3 `task` node creation) and model-generation upgrades
//! (`trace.model_generation_changed` or a changed `model_generation` tag).

use crate::local_io::try_load_config_section;
use crate::tape_io::{
    extract_skills_usage_from_state, is_remote_store_target, non_empty, read_tape_log,
    sha256_hex, traces_db_path_for_store, SkillUsageRecord, TapeLog, TapeRpcTraceClient,
    TraceEntry, TraceSource,
};
use impromptu_core::annotate_contract;
use impromptu_core::pkg::runtime::config_path as default_config_path;
use impromptu_core::state::epoch_now_ms;
use impromptu_core::{Context, Event, Func, Output, Plugin, StateFn};
#[cfg(feature = "store")]
use impromptu_store::{Caller, CommitError, CommitOp, Precondition, Store};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub const METHOD_INSIGHTS_SKILL_TELEMETRY: &str = "insights/skill_telemetry";
pub const METHOD_INSIGHTS_SKILL_PRUNE_AUDIT: &str = "insights/skill_prune_audit";

pub const SKILL_PRUNE_AUDIT_NAME: &str = "skill_prune_audit";
pub const SKILL_PRUNE_AUDIT_PRINCIPAL: &str = "agent:skill_prune_audit";
pub const STATE_SKILL_PRUNE_AUDIT: &str = "tape.skill_prune_audit";

pub const EVENT_INSIGHTS_SKILL_PRUNE_AUDIT: &str = "insights.skill_prune_audit";
pub const EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST: &str = "trace.skill_prune_audit_request";
pub const EVENT_TRACE_SPARE_QUOTA_DISPATCH: &str = "trace.spare_quota_dispatch";
pub const EVENT_TRACE_MODEL_GENERATION_CHANGED: &str = "trace.model_generation_changed";
pub const EVENT_CRON_TICK: &str = "cron.tick";

pub const SKILL_PRUNE_AUDIT_EVENTS: &[&str] = &[
    "turn.done",
    EVENT_TRACE_SPARE_QUOTA_DISPATCH,
    EVENT_TRACE_MODEL_GENERATION_CHANGED,
    EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST,
];

pub const SPARE_QUOTA_AUDIT_TAGS: &[&str] = &["spare-quota", "backlog", "skill-hygiene"];
pub const SPARE_QUOTA_AUDIT_PRIORITY: u8 = 3;

pub const DEFAULT_TELEMETRY_TRACE_LIMIT: usize = 5_000;
pub const MAX_TELEMETRY_TRACE_LIMIT: usize = 5_000;
pub const DEFAULT_AUDIT_INTERVAL_SECS: u64 = 7 * 24 * 60 * 60;
pub const DEFAULT_AUDIT_MIN_SESSIONS: usize = 10;
pub const DEFAULT_AUDIT_MIN_HINTS_FOR_LOW_READ: u64 = 5;
pub const DEFAULT_AUDIT_LOW_READ_THROUGH_PCT: u8 = 10;
pub const DEFAULT_AUDIT_MAX_CANDIDATES: usize = 25;

const RESERVED_TOP_LEVEL_DIRS: &[&str] = &[
    "agent",
    "agents",
    "clients",
    "core",
    "dist",
    "docs",
    "eval",
    "imp",
    "node_modules",
    "packages",
    "skills",
    "specs",
    "state",
    "target",
    "todo",
    "tools",
    "ui",
    "verifiers",
];

const SKIP_DIRS: &[&str] = &[".git", ".jj", "dist", "node_modules", "target"];

type HintDedupKey = (String, u64, String, HintMode);
type ReadDedupKey = (String, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum HintMode {
    Hinted,
    Injected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillReadStatus {
    Read,
    InjectedOnly,
    HintedOnly,
    Unused,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillTelemetryInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tape_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tape_dir: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skill_roots: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skills_manifests: Vec<String>,
    pub after_seq: i64,
    #[schemars(range(min = 0, max = 5000))]
    pub limit: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MalformedSkillDoc {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkillReadStat {
    pub skill_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub registered: bool,
    pub frontmatter_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontmatter_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_generation: Option<String>,
    pub hint_count: u64,
    pub injected_count: u64,
    pub read_count: u64,
    pub failed_read_count: u64,
    pub invocation_count: u64,
    pub hint_sessions: usize,
    pub read_sessions: usize,
    pub reads_per_session: f64,
    pub session_read_rate: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint_to_read_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<String>,
    pub status: SkillReadStatus,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillTelemetryReport {
    pub sessions_scanned: usize,
    pub empty_sessions: usize,
    pub tape_files_scanned: usize,
    pub trace_entries_scanned: usize,
    pub registered_roots: Vec<String>,
    pub registered_skill_count: usize,
    pub total_hints: u64,
    pub total_injections: u64,
    pub total_reads: u64,
    pub total_failed_reads: u64,
    pub skills: Vec<SkillReadStat>,
    pub hinted_skills: Vec<String>,
    pub read_skills: Vec<String>,
    pub hinted_never_read_skills: Vec<String>,
    pub zero_read_skills: Vec<String>,
    pub zero_read_paths: Vec<String>,
    pub unused_skills: Vec<String>,
    pub unused_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub malformed_skills: Vec<MalformedSkillDoc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PruneAuditTrigger {
    OnDemand,
    Periodic,
    SpareQuota,
    ModelGenerationUpgrade,
}

impl PruneAuditTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnDemand => "on_demand",
            Self::Periodic => "periodic",
            Self::SpareQuota => "spare_quota",
            Self::ModelGenerationUpgrade => "model_generation_upgrade",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SkillPruneReason {
    MalformedFrontmatter,
    HintedNeverRead,
    LowReadThrough,
    ZeroRead,
    ModelGenerationUpgrade,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkillPruneCandidate {
    pub skill_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub reason: SkillPruneReason,
    pub detail: String,
    pub hint_count: u64,
    pub read_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint_to_read_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_ablation_cmd: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SkillPruneAuditInput {
    pub telemetry: SkillTelemetryInput,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<PruneAuditTrigger>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_model_generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_sessions: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_hints_for_low_read: Option<u64>,
    #[schemars(range(min = 0, max = 100))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_read_through_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_candidates: Option<usize>,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkillPruneAuditReport {
    pub trigger: PruneAuditTrigger,
    pub audited_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_model_generation: Option<String>,
    pub model_generation_changed: bool,
    pub sufficient_sample: bool,
    pub min_sessions: usize,
    pub telemetry: SkillTelemetryReport,
    pub candidates: Vec<SkillPruneCandidate>,
    pub spare_quota_tags: Vec<String>,
    pub suggested_priority: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enqueued_task_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillPruneAuditState {
    pub last_audit_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_model_generation: Option<String>,
    pub audits_run: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_digest: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillPruneAuditEval {
    pub state: SkillPruneAuditState,
    pub state_changed: bool,
    pub report: Option<SkillPruneAuditReport>,
    pub emit: Vec<Event>,
}

fn default_true() -> bool {
    true
}
fn default_interval_secs() -> u64 {
    DEFAULT_AUDIT_INTERVAL_SECS
}
fn default_min_sessions() -> usize {
    DEFAULT_AUDIT_MIN_SESSIONS
}
fn default_min_hints() -> u64 {
    DEFAULT_AUDIT_MIN_HINTS_FOR_LOW_READ
}
fn default_low_read_pct() -> u8 {
    DEFAULT_AUDIT_LOW_READ_THROUGH_PCT
}
fn default_max_candidates() -> usize {
    DEFAULT_AUDIT_MAX_CANDIDATES
}

/// Decoupled periodic/on-demand `SKILL.md` pruning audit policy (`name() == "skill_prune_audit"`).
///
/// Disabling this group leaves `Tape` recording and `insights/skill_telemetry` completely intact.
/// When no `repo_root`, `skill_roots`, or `skills_manifests` are configured, routine `turn.done`
/// events are a zero-I/O no-op.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SkillPruneAudit {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_interval_secs")]
    pub interval_secs: u64,
    #[serde(default = "default_min_sessions")]
    pub min_sessions: usize,
    #[serde(default = "default_min_hints")]
    pub min_hints_for_low_read: u64,
    #[serde(default = "default_low_read_pct")]
    pub low_read_through_pct: u8,
    #[serde(default = "default_max_candidates")]
    pub max_candidates: usize,
    pub model_generation: Option<String>,
    pub repo_root: Option<String>,
    pub skill_roots: Vec<String>,
    pub skills_manifests: Vec<String>,
    pub tape_dir: Option<String>,
    pub enqueue_backlog_task: bool,
    #[serde(skip)]
    #[cfg(feature = "store")]
    pub(crate) store: Option<Store>,
    #[serde(skip)]
    pub(crate) store_path: Option<PathBuf>,
    #[serde(skip)]
    pub(crate) principal: Option<String>,
}

impl std::fmt::Debug for SkillPruneAudit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillPruneAudit")
            .field("enabled", &self.enabled)
            .field("interval_secs", &self.interval_secs)
            .field("min_sessions", &self.min_sessions)
            .field("model_generation", &self.model_generation)
            .field("repo_root", &self.repo_root)
            .field("skill_roots", &self.skill_roots)
            .field("enqueue_backlog_task", &self.enqueue_backlog_task)
            .finish()
    }
}

impl Default for SkillPruneAudit {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_secs: DEFAULT_AUDIT_INTERVAL_SECS,
            min_sessions: DEFAULT_AUDIT_MIN_SESSIONS,
            min_hints_for_low_read: DEFAULT_AUDIT_MIN_HINTS_FOR_LOW_READ,
            low_read_through_pct: DEFAULT_AUDIT_LOW_READ_THROUGH_PCT,
            max_candidates: DEFAULT_AUDIT_MAX_CANDIDATES,
            model_generation: None,
            repo_root: None,
            skill_roots: Vec::new(),
            skills_manifests: Vec::new(),
            tape_dir: None,
            enqueue_backlog_task: false,
            #[cfg(feature = "store")]
            store: None,
            store_path: None,
            principal: None,
        }
    }
}

impl SkillPruneAudit {
    fn validate(self) -> Result<Self, String> {
        if self.low_read_through_pct > 100 {
            return Err(format!(
                "invalid {SKILL_PRUNE_AUDIT_NAME} config: low_read_through_pct must be <= 100"
            ));
        }
        if self.min_hints_for_low_read == 0 {
            return Err(format!(
                "invalid {SKILL_PRUNE_AUDIT_NAME} config: min_hints_for_low_read must be >= 1"
            ));
        }
        if self.max_candidates == 0 {
            return Err(format!(
                "invalid {SKILL_PRUNE_AUDIT_NAME} config: max_candidates must be >= 1"
            ));
        }
        Ok(self)
    }

    pub fn from_config_value(val: &Value) -> Result<Self, String> {
        if val.is_null() || val.as_object().is_some_and(serde_json::Map::is_empty) {
            return Ok(Self::default());
        }
        let cfg: Self = serde_json::from_value(val.clone())
            .map_err(|e| format!("invalid {SKILL_PRUNE_AUDIT_NAME} config: {e}"))?;
        cfg.validate()
    }

    pub fn from_config_path(config_path: Option<&Path>) -> Result<Option<Self>, String> {
        let cfg = match config_path
            .map(PathBuf::from)
            .or_else(|| default_config_path(&BTreeMap::new()))
        {
            Some(p) => try_load_config_section::<Self>(&p, "plugins.skill_prune_audit")?.validate()?,
            None => Self::default(),
        };
        Ok(cfg.enabled.then_some(cfg))
    }

    #[cfg(feature = "store")]
    pub fn with_store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    #[cfg(feature = "store")]
    pub fn with_optional_store(mut self, store: Option<Store>) -> Self {
        self.store = store;
        self
    }

    pub fn with_store_path(mut self, path: Option<PathBuf>) -> Self {
        self.store_path = path;
        self
    }

    pub fn with_principal(mut self, principal: impl Into<String>) -> Self {
        let p = principal.into();
        if !p.trim().is_empty() {
            self.principal = Some(p);
        }
        self
    }

    pub fn has_configured_roots(&self) -> bool {
        self.repo_root.as_deref().and_then(non_empty).is_some()
            || self.skill_roots.iter().any(|r| non_empty(r).is_some())
            || self.skills_manifests.iter().any(|m| non_empty(m).is_some())
    }

    fn resolve_trigger(
        &self,
        kind: &str,
        payload: &Value,
        prev: &SkillPruneAuditState,
        now_ms: i64,
    ) -> Option<(PruneAuditTrigger, Option<String>, bool)> {
        let force = payload.get("force").and_then(Value::as_bool) == Some(true);
        let ev_gen = payload
            .get("model_generation")
            .or_else(|| payload.get("to_generation"))
            .and_then(Value::as_str)
            .and_then(non_empty)
            .or_else(|| self.model_generation.as_deref().and_then(non_empty))
            .map(str::to_owned);
        let gen_changed = matches!(
            (prev.last_model_generation.as_deref(), ev_gen.as_deref()),
            (Some(old), Some(new)) if old != new
        );
        let interval_ms = i64::try_from(self.interval_secs.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let due = prev.last_audit_ms == 0 || now_ms.saturating_sub(prev.last_audit_ms) >= interval_ms;
        let payload_has_roots = payload.get("repo_root").and_then(Value::as_str).and_then(non_empty).is_some()
            || payload.get("skill_roots").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
            || payload.get("skills_manifests").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
        let has_roots = self.has_configured_roots() || payload_has_roots;

        match kind {
            EVENT_TRACE_SKILL_PRUNE_AUDIT_REQUEST => {
                Some((PruneAuditTrigger::OnDemand, ev_gen, force))
            }
            EVENT_TRACE_MODEL_GENERATION_CHANGED => {
                if !has_roots && !force {
                    return None;
                }
                let explicit_upgrade = gen_changed
                    || (prev.last_model_generation.is_none() && ev_gen.is_some())
                    || force;
                explicit_upgrade.then_some((PruneAuditTrigger::ModelGenerationUpgrade, ev_gen, force))
            }
            EVENT_TRACE_SPARE_QUOTA_DISPATCH => {
                if !has_roots {
                    return None;
                }
                let targeted = payload
                    .get("audit")
                    .and_then(Value::as_str)
                    .is_some_and(|a| a == SKILL_PRUNE_AUDIT_NAME);
                if gen_changed {
                    Some((PruneAuditTrigger::ModelGenerationUpgrade, ev_gen, force))
                } else if force || targeted || due {
                    Some((PruneAuditTrigger::SpareQuota, ev_gen, force))
                } else {
                    None
                }
            }
            "turn.done" | EVENT_CRON_TICK => {
                if !has_roots {
                    return None;
                }
                if gen_changed {
                    Some((PruneAuditTrigger::ModelGenerationUpgrade, ev_gen, force))
                } else if due || force {
                    Some((PruneAuditTrigger::Periodic, ev_gen, force))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub async fn evaluate_event(
        &self,
        kind: &str,
        payload: &Value,
        prev: SkillPruneAuditState,
        dry_run: bool,
        now_ms: i64,
    ) -> SkillPruneAuditEval {
        if !self.enabled {
            return SkillPruneAuditEval { state: prev, ..Default::default() };
        }
        let Some((trigger, eff_gen, force)) = self.resolve_trigger(kind, payload, &prev, now_ms)
        else {
            return SkillPruneAuditEval { state: prev, ..Default::default() };
        };

        let mut tel_in = SkillTelemetryInput {
            store_path: payload
                .get("store_path")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .map(str::to_owned)
                .or_else(|| self.store_path.as_ref().map(|p| p.display().to_string())),
            tape_dir: payload
                .get("tape_dir")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .map(str::to_owned)
                .or_else(|| self.tape_dir.clone()),
            repo_root: payload
                .get("repo_root")
                .and_then(Value::as_str)
                .and_then(non_empty)
                .map(str::to_owned)
                .or_else(|| self.repo_root.clone()),
            skill_roots: self.skill_roots.clone(),
            skills_manifests: self.skills_manifests.clone(),
            ..Default::default()
        };
        if let Some(arr) = payload.get("skill_roots").and_then(Value::as_array) {
            tel_in.skill_roots.extend(arr.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(arr) = payload.get("skills_manifests").and_then(Value::as_array) {
            tel_in.skills_manifests.extend(arr.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        if let Some(arr) = payload.get("tape_paths").and_then(Value::as_array) {
            tel_in.tape_paths.extend(arr.iter().filter_map(Value::as_str).map(str::to_owned));
        }

        let prev_gen = payload
            .get("from_generation")
            .and_then(Value::as_str)
            .and_then(non_empty)
            .map(str::to_owned)
            .or_else(|| prev.last_model_generation.clone());
        let audit_in = SkillPruneAuditInput {
            telemetry: tel_in,
            trigger: Some(trigger),
            model_generation: eff_gen.clone(),
            previous_model_generation: prev_gen,
            min_sessions: Some(self.min_sessions),
            min_hints_for_low_read: Some(self.min_hints_for_low_read),
            low_read_through_pct: Some(self.low_read_through_pct),
            max_candidates: Some(self.max_candidates),
            force,
        };
        let Ok(Ok(report)) =
            tokio::task::spawn_blocking(move || run_skill_prune_audit_at(&audit_in, now_ms)).await
        else {
            return SkillPruneAuditEval { state: prev, ..Default::default() };
        };

        let digest = audit_candidates_digest(&report);
        #[cfg(feature = "store")]
        let mut report = report;
        #[cfg(feature = "store")]
        if self.enqueue_backlog_task && !dry_run && !report.candidates.is_empty() {
            if let Some(ref store) = self.store {
                if let Some(tid) =
                    commit_spare_quota_audit_task(store, self.principal.as_deref(), &report, &digest)
                        .await
                {
                    report.enqueued_task_id = Some(tid);
                }
            }
        }
        #[cfg(not(feature = "store"))]
        let _ = dry_run;

        let next_state = SkillPruneAuditState {
            last_audit_ms: now_ms,
            last_model_generation: eff_gen.or(prev.last_model_generation),
            audits_run: prev.audits_run.saturating_add(1),
            last_digest: Some(digest),
        };
        let mut emit = Vec::new();
        if let Ok(pl) = serde_json::to_value(&report) {
            emit.push(Event::new(EVENT_INSIGHTS_SKILL_PRUNE_AUDIT, pl));
        }
        SkillPruneAuditEval { state: next_state, state_changed: true, report: Some(report), emit }
    }
}

async fn load_audit_state(state: Option<&StateFn>) -> SkillPruneAuditState {
    let Some(sf) = state else { return SkillPruneAuditState::default() };
    match sf(STATE_SKILL_PRUNE_AUDIT.to_string()).await {
        Ok(Some(v)) if !v.is_null() => serde_json::from_value(v).unwrap_or_default(),
        _ => SkillPruneAuditState::default(),
    }
}

impl Plugin for SkillPruneAudit {
    fn name(&self) -> &str {
        SKILL_PRUNE_AUDIT_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let policy = self.clone();
        let func = annotate_contract(
            Func::on(
                "skill_prune_audit.policy",
                SKILL_PRUNE_AUDIT_EVENTS.iter().copied(),
                move |inp, state| {
                    let policy = policy.clone();
                    async move {
                        let dry_run = inp.event.meta.get("dry_run").and_then(Value::as_bool)
                            == Some(true)
                            || inp.event.payload.get("dry_run").and_then(Value::as_bool)
                                == Some(true);
                        let now_ms = inp
                            .event
                            .payload
                            .get("now_ms")
                            .and_then(Value::as_i64)
                            .unwrap_or_else(epoch_now_ms);
                        let prev = load_audit_state(state.as_ref()).await;
                        let eval = policy
                            .evaluate_event(&inp.event.kind, &inp.event.payload, prev, dry_run, now_ms)
                            .await;
                        let mut out = Output::default();
                        if eval.state_changed {
                            if let Ok(enc) = serde_json::to_value(&eval.state) {
                                out.state_patch
                                    .insert(STATE_SKILL_PRUNE_AUDIT.to_string(), Some(enc));
                            }
                        }
                        out.emit = eval.emit;
                        Ok(out)
                    }
                },
            )
            .with_priority(1_000_100),
            "Periodic and on-demand SKILL.md pruning audit compatible with SpareQuota and model-generation upgrades",
            &[EVENT_INSIGHTS_SKILL_PRUNE_AUDIT],
            &[STATE_SKILL_PRUNE_AUDIT],
            &[STATE_SKILL_PRUNE_AUDIT],
            &["turn"],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

fn audit_candidates_digest(report: &SkillPruneAuditReport) -> String {
    let mut h = Sha256::new();
    h.update(report.model_generation.as_deref().unwrap_or("").as_bytes());
    h.update(b"\n");
    for c in &report.candidates {
        h.update(c.skill_name.as_bytes());
        h.update(b"|");
        h.update(c.path.as_deref().unwrap_or("").as_bytes());
        h.update(b"|");
        h.update(format!("{:?}\n", c.reason).as_bytes());
    }
    hex::encode(h.finalize())[..16].to_string()
}

#[cfg(feature = "store")]
fn normalize_principal(raw: Option<&str>) -> String {
    let Some(t) = raw.and_then(non_empty) else {
        return SKILL_PRUNE_AUDIT_PRINCIPAL.to_string();
    };
    if t.starts_with("agent:") || t.starts_with("human:") {
        t.to_string()
    } else {
        format!("agent:{t}")
    }
}

#[cfg(feature = "store")]
async fn commit_spare_quota_audit_task(
    store: &Store,
    principal: Option<&str>,
    report: &SkillPruneAuditReport,
    digest: &str,
) -> Option<String> {
    let task_id = format!("task-skill-prune-{digest}");
    let caller = Caller::new(normalize_principal(principal));
    let mut tags = vec![
        "task".to_string(),
        "status:todo".to_string(),
        format!("priority:{SPARE_QUOTA_AUDIT_PRIORITY}"),
    ];
    tags.extend(SPARE_QUOTA_AUDIT_TAGS.iter().map(|s| (*s).to_string()));
    let names: Vec<&str> = report.candidates.iter().take(8).map(|c| c.skill_name.as_str()).collect();
    let gen_note = report
        .model_generation
        .as_deref()
        .map(|g| format!(" ({g})"))
        .unwrap_or_default();
    let body = json!({
        "title": format!("Audit & prune {} SKILL.md candidate(s){gen_note}", report.candidates.len()),
        "status": "todo",
        "priority": SPARE_QUOTA_AUDIT_PRIORITY,
        "source": SKILL_PRUNE_AUDIT_NAME,
        "trigger": report.trigger.as_str(),
        "model_generation": report.model_generation,
        "description": format!(
            "Automated skill-pruning audit ({}) flagged {} candidate(s): {}. Verify removals or tightening with `eval ablate-skills` before promoting.",
            report.trigger.as_str(),
            report.candidates.len(),
            names.join(", ")
        ),
        "candidates": report.candidates,
        "created_ms": report.audited_at_ms,
        "updated_at_ms": report.audited_at_ms,
    });
    let preconds = [Precondition::NodeVersion { id: task_id.clone(), expected: 0 }];
    let ops = [CommitOp::PutNode {
        id: Some(task_id.clone()),
        tags,
        owner: caller.principal.clone(),
        body,
    }];
    match store.commit_async_as(&caller, &preconds, &ops).await {
        Ok(_) => Some(task_id),
        Err(CommitError::PreconditionFailed(_)) | Err(_) => None,
    }
}

fn norm_slash(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    let abs = replaced.starts_with('/');
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else if !abs {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if abs {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

fn is_skill_md_path(raw: &str) -> bool {
    let n = norm_slash(raw);
    n == "SKILL.md" || n.ends_with("/SKILL.md")
}

fn skill_name_from_path(raw: &str) -> String {
    let n = norm_slash(raw);
    let mut parts = n.rsplit('/');
    let _file = parts.next();
    parts.next().filter(|s| !s.is_empty()).unwrap_or("unknown").to_string()
}

struct ParsedSkillFm {
    name: String,
    model_generation: Option<String>,
}

fn unquote_scalar(s: &str) -> Result<String, String> {
    let t = s.trim();
    if let Some(rest) = t.strip_prefix('"') {
        return rest
            .strip_suffix('"')
            .map(str::to_owned)
            .ok_or_else(|| "unclosed double-quoted frontmatter scalar".into());
    }
    if let Some(rest) = t.strip_prefix('\'') {
        return rest
            .strip_suffix('\'')
            .map(|v| v.replace("''", "'"))
            .ok_or_else(|| "unclosed single-quoted frontmatter scalar".into());
    }
    Ok(t.to_string())
}

fn parse_skill_frontmatter(raw: &str) -> Result<ParsedSkillFm, String> {
    let lines: Vec<&str> = raw.lines().collect();
    if lines.first().map(|l| l.trim_end()) != Some("---") {
        return Err("missing opening `---` YAML frontmatter delimiter".into());
    }
    let Some(end_rel) = lines[1..].iter().position(|l| l.trim_end() == "---") else {
        return Err("unclosed YAML frontmatter (missing closing `---`)".into());
    };
    let fm = &lines[1..1 + end_rel];
    let mut seen = BTreeSet::new();
    let mut name: Option<String> = None;
    let mut has_desc = false;
    let mut model_generation: Option<String> = None;
    let mut i = 0usize;
    while i < fm.len() {
        let ln = fm[i];
        let st = ln.trim();
        if st.is_empty() || st.starts_with('#') {
            i += 1;
            continue;
        }
        if ln.starts_with('\t') {
            return Err(format!("line {}: tab indentation in YAML frontmatter", i + 2));
        }
        if ln.starts_with(' ') {
            return Err(format!("line {}: unexpected indented line in YAML frontmatter", i + 2));
        }
        let Some((rk, rv)) = ln.split_once(':') else {
            return Err(format!("line {}: expected `key: value` in YAML frontmatter", i + 2));
        };
        let key = rk.trim();
        if key.is_empty() || !seen.insert(key.to_string()) {
            return Err(format!("line {}: invalid or duplicate frontmatter key `{key}`", i + 2));
        }
        let vt = rv.trim();
        let is_block = matches!(vt, ">" | ">-" | ">+" | "|" | "|-" | "|+");
        let val = if is_block || vt.is_empty() {
            let mut parts = Vec::new();
            i += 1;
            while i < fm.len() {
                let nxt = fm[i];
                if nxt.starts_with('\t') {
                    return Err(format!("line {}: tab indentation in YAML frontmatter", i + 2));
                }
                if nxt.trim().is_empty() {
                    i += 1;
                    continue;
                }
                if nxt.starts_with(' ') {
                    parts.push(nxt.trim());
                    i += 1;
                } else {
                    break;
                }
            }
            if is_block { parts.join(" ") } else { String::new() }
        } else {
            i += 1;
            unquote_scalar(vt)?
        };
        match key {
            "name" => name = non_empty(&val).map(str::to_owned),
            "description" => has_desc = non_empty(&val).is_some(),
            "model_generation" => model_generation = non_empty(&val).map(str::to_owned),
            _ => {}
        }
    }
    let name = name.ok_or("missing or empty frontmatter `name`")?;
    if !has_desc {
        return Err("missing or empty frontmatter `description`".into());
    }
    Ok(ParsedSkillFm { name, model_generation })
}

fn push_layer_skill_roots(roots: &mut Vec<PathBuf>, base: &Path, downstream: bool) {
    let s = base.join("skills");
    if s.is_dir() {
        roots.push(s);
    }
    if !downstream {
        let agent_s = base.join("agent/skills");
        if agent_s.is_dir() {
            roots.push(agent_s);
        }
    }
    let containers: &[&str] = if downstream { &["plugins"] } else { &["packages", "state"] };
    for container in containers {
        if let Ok(rd) = fs::read_dir(base.join(container)) {
            let mut names: Vec<PathBuf> =
                rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            names.sort();
            for pd in names {
                let ps = pd.join("skills");
                if ps.is_dir() {
                    roots.push(ps);
                }
            }
        }
    }
}

fn discover_repo_skill_roots(repo_root: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    push_layer_skill_roots(&mut roots, repo_root, false);
    let ui_s = repo_root.join("clients/web/skills");
    if ui_s.is_dir() {
        roots.push(ui_s);
    }
    if let Ok(rd) = fs::read_dir(repo_root) {
        let mut dirs: Vec<(String, PathBuf)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                let n = e.file_name().to_str()?.to_string();
                (p.is_dir()
                    && !n.starts_with('.')
                    && !n.starts_with("bazel-")
                    && !RESERVED_TOP_LEVEL_DIRS.contains(&n.as_str())
                    && !SKIP_DIRS.contains(&n.as_str()))
                .then_some((n, p))
            })
            .collect();
        dirs.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, d) in dirs {
            push_layer_skill_roots(&mut roots, &d, true);
        }
    }
    roots
}

fn resolve_registered_roots(input: &SkillTelemetryInput) -> Result<Vec<PathBuf>, String> {
    let mut out: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut add = |p: PathBuf| {
        let key = norm_slash(&p.to_string_lossy());
        if !key.is_empty() {
            out.entry(key).or_insert(p);
        }
    };
    if let Some(rr) = input.repo_root.as_deref().and_then(non_empty) {
        for r in discover_repo_skill_roots(Path::new(rr)) {
            add(r);
        }
    }
    for r in &input.skill_roots {
        if let Some(rs) = non_empty(r) {
            add(PathBuf::from(rs));
        }
    }
    for mf in &input.skills_manifests {
        let Some(ms) = non_empty(mf) else { continue };
        let mp = Path::new(ms);
        let raw = fs::read_to_string(mp)
            .map_err(|e| format!("read skills manifest {}: {e}", mp.display()))?;
        let val: Value = serde_json::from_str(&raw)
            .map_err(|e| format!("parse skills manifest {}: {e}", mp.display()))?;
        let arr = val
            .get("skills")
            .or_else(|| val.get("entries"))
            .or_else(|| val.get("paths"))
            .and_then(Value::as_array)
            .or_else(|| val.as_array())
            .ok_or_else(|| format!("skills manifest {} must contain a `skills` array", mp.display()))?;
        let base = mp.parent().unwrap_or_else(|| Path::new("."));
        for item in arr {
            let Some(s) = item
                .as_str()
                .or_else(|| item.get("path").and_then(Value::as_str))
                .and_then(non_empty)
            else {
                continue;
            };
            let p = PathBuf::from(s);
            add(if p.is_absolute() { p } else { base.join(p) });
        }
    }
    Ok(out.into_values().collect())
}

#[derive(Debug, Default)]
struct SkillAcc {
    skill_name: String,
    path: Option<String>,
    norm_path: Option<String>,
    canon_path: Option<String>,
    registered: bool,
    frontmatter_ok: bool,
    frontmatter_error: Option<String>,
    model_generation: Option<String>,
    hint_count: u64,
    injected_count: u64,
    read_count: u64,
    failed_read_count: u64,
    hint_sessions: BTreeSet<String>,
    read_sessions: BTreeSet<String>,
    triggers: BTreeSet<String>,
}

#[derive(Default)]
struct TelemetryAcc {
    entries: Vec<SkillAcc>,
    by_norm_path: BTreeMap<String, usize>,
    by_canon_path: BTreeMap<String, usize>,
    by_name: BTreeMap<String, Vec<usize>>,
    suffixes: Vec<(String, usize)>,
    malformed: Vec<MalformedSkillDoc>,
    seen_hints: BTreeSet<HintDedupKey>,
    seen_reads: BTreeSet<ReadDedupKey>,
    sessions: BTreeSet<String>,
    empty_sessions: usize,
}

impl TelemetryAcc {
    fn register_skill_file(&mut self, file: &Path, root: &Path, repo_root: Option<&Path>) {
        let display = norm_slash(&file.to_string_lossy());
        let canon = fs::canonicalize(file).ok().map(|p| norm_slash(&p.to_string_lossy()));
        if self.by_norm_path.contains_key(&display)
            || canon.as_ref().is_some_and(|c| self.by_canon_path.contains_key(c))
        {
            return;
        }
        let fallback_name = skill_name_from_path(&display);
        let (skill_name, fm_ok, fm_err, model_gen) = match fs::read_to_string(file) {
            Ok(raw) => match parse_skill_frontmatter(&raw) {
                Ok(fm) => (fm.name, true, None, fm.model_generation),
                Err(err) => {
                    self.malformed.push(MalformedSkillDoc { path: display.clone(), error: err.clone() });
                    (fallback_name, false, Some(err), None)
                }
            },
            Err(e) => {
                let err = format!("failed to read SKILL.md: {e}");
                self.malformed.push(MalformedSkillDoc { path: display.clone(), error: err.clone() });
                (fallback_name, false, Some(err), None)
            }
        };
        let idx = self.entries.len();
        self.by_norm_path.insert(display.clone(), idx);
        if let Some(ref c) = canon {
            self.by_canon_path.insert(c.clone(), idx);
        }
        if let Ok(rel) = file.strip_prefix(root) {
            let rsuf = norm_slash(&rel.to_string_lossy());
            if !rsuf.is_empty() {
                self.suffixes.push((rsuf, idx));
            }
        }
        if let Some(parent) = root.parent() {
            if let Ok(rel) = file.strip_prefix(parent) {
                let rsuf = norm_slash(&rel.to_string_lossy());
                if !rsuf.is_empty() {
                    self.suffixes.push((rsuf, idx));
                }
            }
        }
        if let Some(rr) = repo_root {
            if let Ok(rel) = file.strip_prefix(rr) {
                let rsuf = norm_slash(&rel.to_string_lossy());
                if !rsuf.is_empty() {
                    self.suffixes.push((rsuf, idx));
                }
            }
        }
        self.by_name.entry(skill_name.clone()).or_default().push(idx);
        self.entries.push(SkillAcc {
            skill_name,
            path: Some(display.clone()),
            norm_path: Some(display),
            canon_path: canon,
            registered: true,
            frontmatter_ok: fm_ok,
            frontmatter_error: fm_err,
            model_generation: model_gen,
            ..Default::default()
        });
    }

    fn resolve_or_insert(&mut self, name: Option<&str>, path: Option<&str>) -> usize {
        let norm = path.and_then(non_empty).map(norm_slash);
        if let Some(ref np) = norm {
            if let Some(&idx) = self.by_norm_path.get(np).or_else(|| self.by_canon_path.get(np)) {
                return idx;
            }
            // Longest unique suffix match bridges relative paths or sibling-workspace checkouts.
            let mut best_len = 0usize;
            let mut best_idxs: BTreeSet<usize> = BTreeSet::new();
            for (suf, idx) in &self.suffixes {
                if np == suf || np.ends_with(&format!("/{suf}")) {
                    if suf.len() > best_len {
                        best_len = suf.len();
                        best_idxs.clear();
                        best_idxs.insert(*idx);
                    } else if suf.len() == best_len {
                        best_idxs.insert(*idx);
                    }
                }
            }
            if let (1, Some(&idx)) = (best_idxs.len(), best_idxs.iter().next()) {
                return idx;
            }
            if !np.starts_with('/') {
                let mut rel_hits = Vec::new();
                for (i, e) in self.entries.iter().enumerate() {
                    if e.norm_path.as_deref().is_some_and(|ep| ep == np || ep.ends_with(&format!("/{np}"))) {
                        rel_hits.push(i);
                    }
                }
                if rel_hits.len() == 1 {
                    return rel_hits[0];
                }
            }
        }
        let clean_name = name
            .and_then(non_empty)
            .map(str::to_owned)
            .or_else(|| norm.as_deref().map(skill_name_from_path))
            .unwrap_or_else(|| "unknown".into());
        if let Some(idxs) = self.by_name.get(&clean_name) {
            if let Some(&idx) = idxs.first() {
                if self.entries[idx].path.is_none() {
                    if let Some(ref np) = norm {
                        self.entries[idx].path = Some(np.clone());
                        self.entries[idx].norm_path = Some(np.clone());
                        self.by_norm_path.insert(np.clone(), idx);
                    }
                }
                return idx;
            }
        }
        let idx = self.entries.len();
        if let Some(ref np) = norm {
            self.by_norm_path.insert(np.clone(), idx);
        }
        self.by_name.entry(clean_name.clone()).or_default().push(idx);
        self.entries.push(SkillAcc {
            skill_name: clean_name,
            path: norm.clone(),
            norm_path: norm,
            registered: false,
            frontmatter_ok: true,
            ..Default::default()
        });
        idx
    }

    fn key_of(&self, idx: usize) -> String {
        let e = &self.entries[idx];
        e.canon_path
            .as_deref()
            .or(e.norm_path.as_deref())
            .unwrap_or(&e.skill_name)
            .to_string()
    }

    fn record_hint(
        &mut self,
        session: &str,
        turn: u64,
        name: Option<&str>,
        path: Option<&str>,
        mode: HintMode,
        trigger: Option<&str>,
    ) {
        let idx = self.resolve_or_insert(name, path);
        let dedup = (session.to_string(), turn, self.key_of(idx), mode);
        if !self.seen_hints.insert(dedup) {
            return;
        }
        let e = &mut self.entries[idx];
        match mode {
            HintMode::Hinted => {
                e.hint_count += 1;
                e.hint_sessions.insert(session.to_string());
            }
            HintMode::Injected => {
                e.injected_count += 1;
            }
        }
        if let Some(tr) = trigger.and_then(non_empty) {
            e.triggers.insert(tr.to_string());
        }
    }

    fn record_read(&mut self, session: &str, call_id: Option<&str>, path: &str, ok: bool) {
        if !is_skill_md_path(path) {
            return;
        }
        if let Some(cid) = call_id.and_then(non_empty) {
            if !self.seen_reads.insert((session.to_string(), cid.to_string())) {
                return;
            }
        }
        let idx = self.resolve_or_insert(None, Some(path));
        let e = &mut self.entries[idx];
        if ok {
            e.read_count += 1;
            e.read_sessions.insert(session.to_string());
        } else {
            e.failed_read_count += 1;
        }
    }
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

struct ParsedHintTag {
    name: Option<String>,
    path: Option<String>,
    trigger: Option<String>,
    overlays: Vec<String>,
}

fn extract_skill_hint_tags(text: &str) -> Vec<ParsedHintTag> {
    let mut out = Vec::new();
    let mut cursor = text;
    while let Some(pos) = cursor.find("<skill_hint") {
        let after = &cursor[pos + "<skill_hint".len()..];
        if !after.starts_with(|c: char| c.is_ascii_whitespace()) {
            cursor = after;
            continue;
        }
        let Some(end) = after.find('>') else { break };
        let attrs = &after[..end];
        cursor = &after[end + 1..];
        let mut tag = ParsedHintTag { name: None, path: None, trigger: None, overlays: Vec::new() };
        let mut rest = attrs.trim_start();
        while !rest.is_empty() {
            let Some(eq) = rest.find('=') else { break };
            let key = rest[..eq].trim();
            let val_part = rest[eq + 1..].trim_start();
            let Some(q) = val_part.chars().next().filter(|c| matches!(c, '"' | '\'')) else {
                break;
            };
            let inside = &val_part[q.len_utf8()..];
            let Some(close) = inside.find(q) else { break };
            let val = xml_unescape(&inside[..close]);
            rest = inside[close + q.len_utf8()..].trim_start();
            match key {
                "name" => tag.name = non_empty(&val).map(str::to_owned),
                "path" => tag.path = non_empty(&val).map(str::to_owned),
                "trigger" => tag.trigger = non_empty(&val).map(str::to_owned),
                "overlays" => {
                    tag.overlays = val
                        .split(',')
                        .filter_map(non_empty)
                        .map(str::to_owned)
                        .collect();
                }
                _ => {}
            }
        }
        if tag.name.is_some() || tag.path.is_some() {
            out.push(tag);
        }
    }
    out
}

fn ingest_hint_text(acc: &mut TelemetryAcc, session: &str, turn: u64, text: &str) {
    for tag in extract_skill_hint_tags(text) {
        let mode = if tag.path.is_some() { HintMode::Hinted } else { HintMode::Injected };
        acc.record_hint(
            session,
            turn,
            tag.name.as_deref(),
            tag.path.as_deref(),
            mode,
            tag.trigger.as_deref(),
        );
        for ov in &tag.overlays {
            acc.record_hint(session, turn, None, Some(ov), HintMode::Hinted, tag.trigger.as_deref());
        }
    }
}

fn is_read_file_tool(raw_name: &str) -> bool {
    let bare = raw_name.trim().rsplit(':').next().unwrap_or("");
    bare == "read_file"
}

fn extract_read_file_path(payload: &Value) -> Option<String> {
    let name = payload
        .get("name")
        .or_else(|| payload.get("tool"))
        .or_else(|| payload.get("call").and_then(|c| c.get("name")))
        .and_then(Value::as_str)?;
    if !is_read_file_tool(name) {
        return None;
    }
    let raw_args = payload
        .get("args")
        .or_else(|| payload.get("arguments"))
        .or_else(|| payload.get("call").and_then(|c| c.get("args")))?;
    let parsed_owned: Option<Value> =
        raw_args.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
    let args = parsed_owned.as_ref().unwrap_or(raw_args);
    args.get("file_path")
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .map(str::to_owned)
}

fn message_text(msg: &Value) -> String {
    if let Some(s) = msg.get("content").and_then(Value::as_str) {
        return s.to_string();
    }
    let mut buf = String::new();
    for field in ["content", "parts"] {
        if let Some(arr) = msg.get(field).and_then(Value::as_array) {
            for part in arr {
                if let Some(t) = part.as_str().or_else(|| part.get("text").and_then(Value::as_str)) {
                    buf.push_str(t);
                    buf.push('\n');
                }
            }
        }
    }
    buf
}

fn mode_from_str(raw: &str) -> HintMode {
    match raw.trim() {
        "injected" => HintMode::Injected,
        _ => HintMode::Hinted,
    }
}

fn ingest_tape_log(acc: &mut TelemetryAcc, fallback_session: &str, log: &TapeLog) {
    if log.nodes.is_empty() {
        acc.empty_sessions += 1;
        return;
    }
    let session = log
        .header
        .session_id
        .as_deref()
        .and_then(non_empty)
        .or_else(|| log.header.trace_id.as_deref().and_then(non_empty))
        .unwrap_or(fallback_session)
        .to_string();
    acc.sessions.insert(session.clone());
    let mut current_turn = 0u64;
    let mut seen_user_msgs: BTreeSet<(usize, String)> = BTreeSet::new();

    for node in &log.nodes {
        let r = &node.record;
        if let Some(sk) = r.plugin_state.get("skills") {
            let ex = extract_skills_usage_from_state(sk);
            let t = current_turn.max(1);
            for it in &ex.items {
                acc.record_hint(
                    &session,
                    t,
                    Some(&it.skill_name),
                    it.path.as_deref(),
                    mode_from_str(&it.mode),
                    non_empty(&it.trigger),
                );
            }
        }
        match r.kind.as_str() {
            "callback" => {
                let ev_kind = r.input["event"].as_str().or_else(|| r.input["kind"].as_str()).unwrap_or("");
                let turn = r.input["turn"].as_u64().unwrap_or(current_turn);
                current_turn = current_turn.max(turn);
                if ev_kind == "turn.start" {
                    let t = current_turn.max(1);
                    for v in [&r.input["payload"], &r.output["patch"], &r.output] {
                        for k in ["user_input", "prompt", "text"] {
                            if let Some(s) = v.get(k).and_then(Value::as_str) {
                                ingest_hint_text(acc, &session, t, s);
                            }
                        }
                    }
                }
            }
            "turn.start" => {
                current_turn = current_turn.max(r.input["turn"].as_u64().unwrap_or(current_turn + 1));
                for k in ["user_input", "prompt", "text"] {
                    if let Some(s) = r.input.get(k).and_then(Value::as_str) {
                        ingest_hint_text(acc, &session, current_turn.max(1), s);
                    }
                }
            }
            "model" => {
                current_turn = current_turn.max(1);
                if let Some(msgs) = r.input.get("messages").and_then(Value::as_array) {
                    for (mi, msg) in msgs.iter().enumerate() {
                        let role = msg.get("role").and_then(Value::as_str).unwrap_or("");
                        if !role.eq_ignore_ascii_case("user") {
                            continue;
                        }
                        let txt = message_text(msg);
                        if !txt.contains("<skill_hint") {
                            continue;
                        }
                        let digest = sha256_hex(txt.as_bytes());
                        if seen_user_msgs.insert((mi, digest)) {
                            ingest_hint_text(acc, &session, current_turn, &txt);
                        }
                    }
                }
            }
            "tool" | "tool.call" => {
                if let Some(fp) = extract_read_file_path(&r.input) {
                    let failed = r.output.get("output").and_then(|o| o.get("Err")).is_some()
                        || r.output.get("Err").is_some()
                        || r.output.get("ok").and_then(Value::as_bool) == Some(false)
                        || r.output.get("is_error").and_then(Value::as_bool) == Some(true);
                    let cid = r.input.get("id").and_then(Value::as_str);
                    acc.record_read(&session, cid, &fp, !failed);
                }
            }
            "skills.usage" | "skill_usage" => {
                let t = r.input["turn"].as_u64().unwrap_or_else(|| current_turn.max(1));
                if let Some(arr) = r.input.get("skills").or_else(|| r.input.get("items")).and_then(Value::as_array) {
                    for it in arr {
                        acc.record_hint(
                            &session,
                            t,
                            it.get("name").or_else(|| it.get("skill_name")).and_then(Value::as_str),
                            it.get("path").and_then(Value::as_str),
                            mode_from_str(it.get("mode").and_then(Value::as_str).unwrap_or("hinted")),
                            it.get("trigger").and_then(Value::as_str),
                        );
                    }
                }
            }
            "turn.done" => {
                if let Some(t) = r.input["turn"].as_u64() {
                    current_turn = current_turn.max(t);
                }
            }
            _ => {}
        }
    }
}

fn ingest_trace_db_rows(
    acc: &mut TelemetryAcc,
    entries: &[TraceEntry],
    usage_rows: &[SkillUsageRecord],
) {
    let mut failed_calls: BTreeSet<(String, String)> = BTreeSet::new();
    for ev in entries {
        if ev.kind == "tool.done" {
            let failed = ev.payload.get("ok").and_then(Value::as_bool) == Some(false)
                || ev.payload.get("is_error").and_then(Value::as_bool) == Some(true)
                || ev.payload.get("error").and_then(Value::as_str).and_then(non_empty).is_some();
            if failed {
                if let Some(id) = ev.payload.get("id").and_then(Value::as_str).and_then(non_empty) {
                    failed_calls.insert((ev.agent_id.clone(), id.to_string()));
                }
            }
        }
    }
    for u in usage_rows {
        acc.sessions.insert(u.agent_id.clone());
        acc.record_hint(
            &u.agent_id,
            u.turn.max(1),
            Some(&u.skill_name),
            u.path.as_deref(),
            mode_from_str(&u.mode),
            non_empty(&u.trigger),
        );
    }
    for ev in entries {
        acc.sessions.insert(ev.agent_id.clone());
        match ev.kind.as_str() {
            "turn.start" => {
                for k in ["user_input", "prompt", "text"] {
                    if let Some(s) = ev.payload.get(k).and_then(Value::as_str) {
                        ingest_hint_text(acc, &ev.agent_id, ev.turn.max(1), s);
                    }
                }
            }
            "skills.usage" => {
                if let Some(arr) = ev.payload.get("skills").and_then(Value::as_array) {
                    for it in arr {
                        acc.record_hint(
                            &ev.agent_id,
                            ev.turn.max(1),
                            it.get("name").and_then(Value::as_str),
                            it.get("path").and_then(Value::as_str),
                            mode_from_str(it.get("mode").and_then(Value::as_str).unwrap_or("hinted")),
                            it.get("trigger").and_then(Value::as_str),
                        );
                    }
                }
            }
            "tool.call" => {
                if let Some(fp) = extract_read_file_path(&ev.payload) {
                    let cid = ev.payload.get("id").and_then(Value::as_str).and_then(non_empty);
                    let ok = cid.is_none_or(|id| {
                        !failed_calls.contains(&(ev.agent_id.clone(), id.to_string()))
                    });
                    acc.record_read(&ev.agent_id, cid, &fp, ok);
                }
            }
            _ => {}
        }
    }
}

fn collect_tape_files(input: &SkillTelemetryInput) -> Vec<PathBuf> {
    let mut files = BTreeSet::new();
    for tp in &input.tape_paths {
        if let Some(s) = non_empty(tp) {
            files.insert(PathBuf::from(s));
        }
    }
    if let Some(td) = input.tape_dir.as_deref().and_then(non_empty) {
        let dir = Path::new(td);
        if dir.is_dir() {
            for entry in WalkDir::new(dir).follow_links(false).into_iter().flatten() {
                if entry.file_type().is_file()
                    && entry.path().extension().is_some_and(|e| e == "jsonl")
                {
                    files.insert(entry.into_path());
                }
            }
        }
    }
    files.into_iter().collect()
}

/// Computes structured hinted-vs-read `SKILL.md` telemetry from an optional [`TraceSource`],
/// pre-loaded `(session_label, TapeLog)` pairs, and registered skill roots.
pub fn collect_skill_telemetry_with_source(
    source: Option<&dyn TraceSource>,
    tapes: &[(String, TapeLog)],
    input: &SkillTelemetryInput,
) -> Result<SkillTelemetryReport, String> {
    let limit = if input.limit == 0 {
        DEFAULT_TELEMETRY_TRACE_LIMIT
    } else {
        input.limit.clamp(1, MAX_TELEMETRY_TRACE_LIMIT)
    };
    let agent = input.agent_id.as_deref().and_then(non_empty);
    let trace_data = match source {
        Some(d) => {
            let entries = d.skill_telemetry_traces(input.after_seq, agent, limit)?;
            let (usage, _) = d.skill_usage(agent, limit)?;
            Some((entries, usage))
        }
        None => None,
    };
    collect_skill_telemetry_from_entries(trace_data, tapes, input)
}

/// Computes structured hinted-vs-read `SKILL.md` telemetry from optional pre-fetched
/// `(skill_telemetry_traces, skill_usage)` rows, pre-loaded tapes, and registered skill roots.
pub fn collect_skill_telemetry_from_entries(
    trace_data: Option<(Vec<TraceEntry>, Vec<SkillUsageRecord>)>,
    tapes: &[(String, TapeLog)],
    input: &SkillTelemetryInput,
) -> Result<SkillTelemetryReport, String> {
    let repo_root_path = input.repo_root.as_deref().and_then(non_empty).map(Path::new);
    let roots = resolve_registered_roots(input)?;
    let mut acc = TelemetryAcc::default();
    let mut registered_roots = Vec::with_capacity(roots.len());
    for root in &roots {
        registered_roots.push(norm_slash(&root.to_string_lossy()));
        if !root.is_dir() {
            continue;
        }
        let mut found = Vec::new();
        for entry in WalkDir::new(root)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| {
                e.depth() == 0
                    || !e.file_type().is_dir()
                    || e.file_name()
                        .to_str()
                        .is_none_or(|n| !SKIP_DIRS.contains(&n))
            })
            .flatten()
        {
            if entry.file_name() == "SKILL.md" && entry.path().is_file() {
                found.push(entry.into_path());
            }
        }
        found.sort();
        for f in found {
            acc.register_skill_file(&f, root, repo_root_path);
        }
    }

    let limit = if input.limit == 0 {
        DEFAULT_TELEMETRY_TRACE_LIMIT
    } else {
        input.limit.clamp(1, MAX_TELEMETRY_TRACE_LIMIT)
    };
    let mut trace_entries_scanned = 0usize;
    if let Some((entries, mut usage)) = trace_data {
        let truncated = entries.len() >= limit;
        if input.after_seq > 0 || truncated {
            let min_ts = entries.iter().map(|e| e.created_at).min();
            let max_ts = (input.after_seq > 0 && truncated)
                .then(|| entries.iter().map(|e| e.created_at).max())
                .flatten();
            usage.retain(|u| {
                min_ts.is_some_and(|lo| u.created_at >= lo)
                    && max_ts.is_none_or(|hi| u.created_at <= hi)
            });
        }
        trace_entries_scanned = entries.len();
        ingest_trace_db_rows(&mut acc, &entries, &usage);
    }

    for (label, log) in tapes {
        ingest_tape_log(&mut acc, label, log);
    }

    let sessions_scanned = acc.sessions.len();
    let denom = sessions_scanned as f64;
    let mut total_hints = 0u64;
    let mut total_injections = 0u64;
    let mut total_reads = 0u64;
    let mut total_failed_reads = 0u64;
    let mut registered_skill_count = 0usize;
    let mut hinted_skills = BTreeSet::new();
    let mut read_skills = BTreeSet::new();
    let mut hinted_never_read = BTreeSet::new();
    let mut zero_read_skills = BTreeSet::new();
    let mut zero_read_paths = BTreeSet::new();
    let mut unused_skills = BTreeSet::new();
    let mut unused_paths = BTreeSet::new();

    let mut skills: Vec<SkillReadStat> = acc
        .entries
        .into_iter()
        .map(|e| {
            total_hints += e.hint_count;
            total_injections += e.injected_count;
            total_reads += e.read_count;
            total_failed_reads += e.failed_read_count;
            if e.registered {
                registered_skill_count += 1;
            }
            if e.hint_count > 0 {
                hinted_skills.insert(e.skill_name.clone());
            }
            if e.read_count > 0 {
                read_skills.insert(e.skill_name.clone());
            } else {
                if e.hint_count > 0 {
                    hinted_never_read.insert(e.skill_name.clone());
                }
                if e.registered {
                    zero_read_skills.insert(e.skill_name.clone());
                    if let Some(ref p) = e.path {
                        zero_read_paths.insert(p.clone());
                    }
                    if e.hint_count == 0 && e.injected_count == 0 {
                        unused_skills.insert(e.skill_name.clone());
                        if let Some(ref p) = e.path {
                            unused_paths.insert(p.clone());
                        }
                    }
                }
            }
            let status = if e.read_count > 0 {
                SkillReadStatus::Read
            } else if e.injected_count > 0 {
                SkillReadStatus::InjectedOnly
            } else if e.hint_count > 0 {
                SkillReadStatus::HintedOnly
            } else {
                SkillReadStatus::Unused
            };
            let hint_to_read_rate = (!e.hint_sessions.is_empty()).then(|| {
                let both = e.hint_sessions.intersection(&e.read_sessions).count();
                both as f64 / e.hint_sessions.len() as f64
            });
            SkillReadStat {
                skill_name: e.skill_name,
                path: e.path,
                registered: e.registered,
                frontmatter_ok: e.frontmatter_ok,
                frontmatter_error: e.frontmatter_error,
                model_generation: e.model_generation,
                hint_count: e.hint_count,
                injected_count: e.injected_count,
                read_count: e.read_count,
                failed_read_count: e.failed_read_count,
                invocation_count: e.hint_count + e.injected_count + e.read_count,
                hint_sessions: e.hint_sessions.len(),
                read_sessions: e.read_sessions.len(),
                reads_per_session: if sessions_scanned > 0 { e.read_count as f64 / denom } else { 0.0 },
                session_read_rate: if sessions_scanned > 0 {
                    e.read_sessions.len() as f64 / denom
                } else {
                    0.0
                },
                hint_to_read_rate,
                triggers: e.triggers.into_iter().collect(),
                status,
            }
        })
        .collect();

    skills.sort_by(|a, b| {
        b.read_count
            .cmp(&a.read_count)
            .then_with(|| b.hint_count.cmp(&a.hint_count))
            .then_with(|| a.skill_name.cmp(&b.skill_name))
            .then_with(|| a.path.cmp(&b.path))
    });
    acc.malformed.sort_by(|a, b| a.path.cmp(&b.path));

    Ok(SkillTelemetryReport {
        sessions_scanned,
        empty_sessions: acc.empty_sessions,
        tape_files_scanned: tapes.len(),
        trace_entries_scanned,
        registered_roots,
        registered_skill_count,
        total_hints,
        total_injections,
        total_reads,
        total_failed_reads,
        skills,
        hinted_skills: hinted_skills.into_iter().collect(),
        read_skills: read_skills.into_iter().collect(),
        hinted_never_read_skills: hinted_never_read.into_iter().collect(),
        zero_read_skills: zero_read_skills.into_iter().collect(),
        zero_read_paths: zero_read_paths.into_iter().collect(),
        unused_skills: unused_skills.into_iter().collect(),
        unused_paths: unused_paths.into_iter().collect(),
        malformed_skills: acc.malformed,
    })
}

/// Loads `tape_paths` / `tape_dir` and an optional `tape/*` RPC trace client and returns
/// [`SkillTelemetryReport`].
pub fn collect_skill_telemetry(input: &SkillTelemetryInput) -> Result<SkillTelemetryReport, String> {
    let client = match input.store_path.as_deref().and_then(non_empty) {
        Some(sp) => {
            let p = Path::new(sp);
            let db_path =
                if !is_remote_store_target(sp) && p.file_name().is_some_and(|n| n == "traces.db") {
                    p.to_path_buf()
                } else {
                    traces_db_path_for_store(p)
                };
            TapeRpcTraceClient::for_traces_db(db_path)
        }
        None => None,
    };
    let tapes = load_input_tapes(input)?;
    let source = client.as_ref().map(|c| c as &dyn TraceSource);
    collect_skill_telemetry_with_source(source, &tapes, input)
}

pub(crate) fn load_input_tapes(input: &SkillTelemetryInput) -> Result<Vec<(String, TapeLog)>, String> {
    let files = collect_tape_files(input);
    let mut out = Vec::with_capacity(files.len());
    for fp in files {
        let log = read_tape_log(&fp)?;
        out.push((norm_slash(&fp.to_string_lossy()), log));
    }
    Ok(out)
}

/// Evaluates pruning/re-ablation candidates from a [`SkillTelemetryReport`].
pub fn build_skill_prune_audit(
    telemetry: SkillTelemetryReport,
    input: &SkillPruneAuditInput,
    now_ms: i64,
) -> SkillPruneAuditReport {
    let trigger = input.trigger.unwrap_or(PruneAuditTrigger::OnDemand);
    let min_sessions = input.min_sessions.unwrap_or(DEFAULT_AUDIT_MIN_SESSIONS);
    let min_hints = input.min_hints_for_low_read.unwrap_or(DEFAULT_AUDIT_MIN_HINTS_FOR_LOW_READ).max(1);
    let low_pct = input.low_read_through_pct.unwrap_or(DEFAULT_AUDIT_LOW_READ_THROUGH_PCT).min(100);
    let low_ratio = f64::from(low_pct) / 100.0;
    let max_candidates = input.max_candidates.unwrap_or(DEFAULT_AUDIT_MAX_CANDIDATES).max(1);
    let model_gen = input.model_generation.as_deref().and_then(non_empty).map(str::to_owned);
    let prev_gen = input.previous_model_generation.as_deref().and_then(non_empty).map(str::to_owned);
    let gen_changed = trigger == PruneAuditTrigger::ModelGenerationUpgrade
        || matches!((prev_gen.as_deref(), model_gen.as_deref()), (Some(a), Some(b)) if a != b);
    let sufficient_sample = input.force || telemetry.sessions_scanned >= min_sessions;
    let repo_prefix = input
        .telemetry
        .repo_root
        .as_deref()
        .and_then(non_empty)
        .map(norm_slash);

    let mut candidates = Vec::new();
    for s in &telemetry.skills {
        if !s.registered {
            continue;
        }
        let ablate_cmd = s.path.as_deref().map(|p| {
            let rel = repo_prefix
                .as_deref()
                .and_then(|rp| p.strip_prefix(&format!("{rp}/")))
                .unwrap_or(p);
            let target = rel.strip_suffix("/SKILL.md").unwrap_or(rel);
            format!("eval ablate-skills --remove {target}")
        });
        let pick = if !s.frontmatter_ok {
            Some((
                SkillPruneReason::MalformedFrontmatter,
                s.frontmatter_error.clone().unwrap_or_else(|| "invalid YAML frontmatter".into()),
            ))
        } else if sufficient_sample && s.hint_count >= min_hints && s.read_count == 0 {
            Some((
                SkillPruneReason::HintedNeverRead,
                format!(
                    "hinted {} time(s) across {} session(s) with 0 explicit read_file opens",
                    s.hint_count, s.hint_sessions
                ),
            ))
        } else if sufficient_sample
            && s.hint_count >= min_hints
            && s.hint_to_read_rate.is_some_and(|r| r < low_ratio)
        {
            Some((
                SkillPruneReason::LowReadThrough,
                format!(
                    "hint-to-read rate {:.1}% below {}% threshold ({} hints, {} reads)",
                    s.hint_to_read_rate.unwrap_or(0.0) * 100.0,
                    low_pct,
                    s.hint_count,
                    s.read_count
                ),
            ))
        } else if sufficient_sample && s.read_count == 0 && s.injected_count == 0 {
            Some((
                SkillPruneReason::ZeroRead,
                format!("0 explicit reads across {} recorded session(s)", telemetry.sessions_scanned),
            ))
        } else if gen_changed
            && model_gen
                .as_deref()
                .is_none_or(|mg| s.model_generation.as_deref() != Some(mg))
        {
            let target = model_gen.as_deref().unwrap_or("new generation");
            let from = s.model_generation.as_deref().unwrap_or("unpinned");
            Some((
                SkillPruneReason::ModelGenerationUpgrade,
                format!("re-ablate skill (pinned={from}) for model generation `{target}`"),
            ))
        } else {
            None
        };
        if let Some((reason, detail)) = pick {
            candidates.push(SkillPruneCandidate {
                skill_name: s.skill_name.clone(),
                path: s.path.clone(),
                reason,
                detail,
                hint_count: s.hint_count,
                read_count: s.read_count,
                hint_to_read_rate: s.hint_to_read_rate,
                suggested_ablation_cmd: ablate_cmd,
            });
        }
    }
    candidates.sort_by(|a, b| {
        a.reason
            .cmp(&b.reason)
            .then_with(|| b.hint_count.cmp(&a.hint_count))
            .then_with(|| a.skill_name.cmp(&b.skill_name))
    });
    candidates.truncate(max_candidates);

    SkillPruneAuditReport {
        trigger,
        audited_at_ms: now_ms,
        model_generation: model_gen,
        previous_model_generation: prev_gen,
        model_generation_changed: gen_changed,
        sufficient_sample,
        min_sessions,
        telemetry,
        candidates,
        spare_quota_tags: SPARE_QUOTA_AUDIT_TAGS.iter().map(|s| (*s).to_string()).collect(),
        suggested_priority: SPARE_QUOTA_AUDIT_PRIORITY,
        enqueued_task_id: None,
    }
}

pub fn run_skill_prune_audit_at(
    input: &SkillPruneAuditInput,
    now_ms: i64,
) -> Result<SkillPruneAuditReport, String> {
    let tel = collect_skill_telemetry(&input.telemetry)?;
    Ok(build_skill_prune_audit(tel, input, now_ms))
}

pub fn run_skill_prune_audit(input: &SkillPruneAuditInput) -> Result<SkillPruneAuditReport, String> {
    run_skill_prune_audit_at(input, epoch_now_ms())
}

pub fn format_skill_telemetry_report(r: &SkillTelemetryReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Skill telemetry: {} session(s) ({} empty), {} registered skill(s), {} hints, {} injected, {} reads ({} failed), {} zero-read, {} unused",
        r.sessions_scanned,
        r.empty_sessions,
        r.registered_skill_count,
        r.total_hints,
        r.total_injections,
        r.total_reads,
        r.total_failed_reads,
        r.zero_read_skills.len(),
        r.unused_skills.len(),
    );
    for s in &r.skills {
        let rate = s
            .hint_to_read_rate
            .map_or_else(|| "-".into(), |v| format!("{:.0}%", v * 100.0));
        let _ = writeln!(
            out,
            "  - {} [{:?}] hints={} injected={} reads={} read_sessions={} hint->read={rate}{}",
            s.skill_name,
            s.status,
            s.hint_count,
            s.injected_count,
            s.read_count,
            s.read_sessions,
            if s.frontmatter_ok { "" } else { " (MALFORMED FRONTMATTER)" }
        );
    }
    out
}

pub fn format_skill_prune_audit_report(r: &SkillPruneAuditReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Skill prune audit [{}]: {} candidate(s) (sessions={}/{}, sufficient_sample={}, gen_changed={})",
        r.trigger.as_str(),
        r.candidates.len(),
        r.telemetry.sessions_scanned,
        r.min_sessions,
        r.sufficient_sample,
        r.model_generation_changed,
    );
    for c in &r.candidates {
        let _ = writeln!(out, "  - {} [{:?}]: {}", c.skill_name, c.reason, c.detail);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_repo_skill_roots_scans_oss_packages_and_downstream_plugins() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("skills/alpha")).unwrap();
        fs::create_dir_all(root.join("clients/web/skills/beta")).unwrap();
        fs::create_dir_all(root.join("packages/flywheel/skills/flywheel")).unwrap();
        fs::create_dir_all(root.join("state/store/skills/store")).unwrap();
        // `packages/skills` is the Rust package crate, never a downstream layer skill root.
        fs::create_dir_all(root.join("packages/skills/src")).unwrap();
        fs::create_dir_all(root.join("vendor/skills/gamma")).unwrap();
        fs::create_dir_all(root.join("vendor/plugins/ext/skills/delta")).unwrap();

        let rels: Vec<String> = discover_repo_skill_roots(root)
            .into_iter()
            .map(|p| p.strip_prefix(root).unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            rels,
            vec![
                "skills",
                "packages/flywheel/skills",
                "state/store/skills",
                "clients/web/skills",
                "vendor/skills",
                "vendor/plugins/ext/skills",
            ]
        );
    }
}

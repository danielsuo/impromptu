//! `Automation` and `AutomationRun` `TypedNode` / `EdgeSchema` definitions, validation, tag/ID helpers,
//! and typed tool/RPC request & response structs (`specs/automations.md` §§3, 5.1).

use super::callable::{
    narrow_allowed_tools, validate_timeout_s, validate_tool_set, BudgetUsage, CallError,
    CallResult, CallStatus, CallTraceEntry, Callable, WhenDecision, WhenVerdict,
    DEFAULT_CALL_DEPTH, DEFAULT_CALL_TIMEOUT_S, MAX_CALL_DEPTH, MAX_CALL_ID_LEN,
};
use super::{
    AutomationError, AUTOMATION_ID_PREFIX, AUTOMATION_KIND, AUTOMATION_ONE_SHOT_TAG,
    AUTOMATION_RUN_EDGE_KIND, AUTOMATION_RUN_ID_PREFIX, AUTOMATION_RUN_KIND,
    DEFAULT_MAX_CONSECUTIVE_FAILURES, DEFAULT_MAX_FIRES_PER_HOUR, MAX_AUTOMATION_TITLE_CHARS,
    MAX_CONVERSATION_HINT_CHARS,
};
use crate::epoch_now_ms;
use crate::schedule::{parse_iana_tz, CronExpr};
use crate::trigger::normalize_tenant_id;
use impromptu_core::protocol::ScopeBudget;
use impromptu_core::state::{
    hex_lower, normalize_tag, sha256_hex_json, EdgeKind, EdgeSchema, FieldType,
    GraphSchemaRegistry, NodeKind, NodeSchema, TypedNode,
};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::io::Read as _;
use std::sync::atomic::{AtomicU64, Ordering};

const OWNER_TAG_DIGEST_HEX_LEN: usize = 48;

const AUTOMATION_STATUS_TAGS: &[&str] = &["status:enabled", "status:paused", "status:deleted"];
const AUTOMATION_RUN_STATUS_TAGS: &[&str] = &[
    "status:succeeded",
    "status:failed",
    "status:timed_out",
    "status:cancelled",
    "status:skipped",
];

fn default_true() -> bool {
    true
}

fn default_timeout_s() -> u64 {
    DEFAULT_CALL_TIMEOUT_S
}

fn default_max_fires_per_hour() -> u32 {
    DEFAULT_MAX_FIRES_PER_HOUR
}

fn default_max_depth() -> u32 {
    DEFAULT_CALL_DEPTH
}

fn default_max_consecutive_failures() -> u32 {
    DEFAULT_MAX_CONSECUTIVE_FAILURES
}

fn deserialize_patch_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

fn random_hex_8() -> String {
    let mut buf = [0u8; 8];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok()
    {
        return hex_lower(&buf);
    }
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{:08x}{:08x}", std::process::id(), seq as u32)
}

/// Generates a compact, collision-resistant automation ID (`<= 38` bytes).
pub fn new_automation_id() -> String {
    format!("auto-{:x}-{}", epoch_now_ms(), random_hex_8())
}

/// Generates a compact, collision-resistant run ID (`<= 54` bytes) so
/// `automation_run:<automation_id>:<run_id>` stays strictly within the 256-byte Store node ID cap
/// even for 128-byte automation IDs.
pub fn new_run_id() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("run-{:x}-{:x}-{}", epoch_now_ms(), seq, random_hex_8())
}

/// Validates an automation ID (`1..=128` bytes, `[A-Za-z0-9_.:-]`).
pub fn validate_automation_id(raw: &str) -> Result<String, AutomationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AutomationError::InvalidArguments(
            "automation id must be non-empty".into(),
        ));
    }
    if trimmed.len() > MAX_CALL_ID_LEN {
        return Err(AutomationError::InvalidArguments(format!(
            "automation id '{trimmed}' exceeds {MAX_CALL_ID_LEN} bytes"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
    {
        return Err(AutomationError::InvalidArguments(format!(
            "invalid automation id '{trimmed}': expected [A-Za-z0-9_.:-]"
        )));
    }
    Ok(trimmed.to_string())
}

/// Validates an automation title (non-empty after trim, `<= 160` chars).
pub fn validate_automation_title(raw: &str) -> Result<String, AutomationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AutomationError::InvalidArguments(
            "automation title must be non-empty".into(),
        ));
    }
    let count = trimmed.chars().count();
    if count > MAX_AUTOMATION_TITLE_CHARS {
        return Err(AutomationError::InvalidArguments(format!(
            "automation title exceeds {MAX_AUTOMATION_TITLE_CHARS} chars (got {count})"
        )));
    }
    Ok(trimmed.to_string())
}

pub fn automation_node_id(tenant_id: &str, id: &str) -> String {
    format!("{AUTOMATION_ID_PREFIX}{tenant_id}:{id}")
}

/// Parses `automation:<tenant_id>:<id>` into `(tenant_id, id)`.
pub fn parse_automation_node_id(node_id: &str) -> Option<(String, String)> {
    let rest = node_id.strip_prefix(AUTOMATION_ID_PREFIX)?;
    let (tenant, id) = rest.split_once(':')?;
    if tenant.is_empty() || tenant != tenant.trim() || id.is_empty() || id != id.trim() {
        return None;
    }
    let tenant = normalize_tenant_id(Some(tenant)).ok()?;
    let id = validate_automation_id(id).ok()?;
    Some((tenant, id))
}

pub fn automation_run_node_id(automation_id: &str, run_id: &str) -> String {
    format!("{AUTOMATION_RUN_ID_PREFIX}{automation_id}:{run_id}")
}

/// Builds the projected `automation:<id>` tag for an `automation_run` node, hashing to
/// `automation:sha256:<hex48>` when `automation:<id>` exceeds `MAX_TAG_LEN` (128 B), starts with
/// `automation:sha256:`, or fails `normalize_tag` (e.g. trailing `:` or `:::`).
pub fn automation_run_owner_tag(automation_id: &str) -> String {
    let candidate = format!("{AUTOMATION_ID_PREFIX}{automation_id}");
    if !automation_id.starts_with("sha256:") {
        if let Ok(norm) = normalize_tag(&candidate) {
            return norm;
        }
    }
    let digest = sha256_hex_json(&Value::String(automation_id.to_string()));
    format!(
        "{AUTOMATION_ID_PREFIX}sha256:{}",
        &digest[..OWNER_TAG_DIGEST_HEX_LEN]
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationStatus {
    Enabled,
    Paused,
    Deleted,
}

impl AutomationStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Paused => "paused",
            Self::Deleted => "deleted",
        }
    }

    pub fn tag(self) -> String {
        format!("status:{}", self.as_str())
    }

    pub const fn from_enabled(enabled: bool) -> Self {
        if enabled {
            Self::Enabled
        } else {
            Self::Paused
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationStatusFilter {
    Enabled,
    Paused,
    #[default]
    All,
}

impl AutomationStatusFilter {
    pub fn parse(raw: &str) -> Result<Self, AutomationError> {
        match raw.trim() {
            "enabled" => Ok(Self::Enabled),
            "paused" => Ok(Self::Paused),
            "all" => Ok(Self::All),
            other => Err(AutomationError::InvalidArguments(format!(
                "invalid status filter '{other}' (expected enabled, paused, or all)"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AutomationSourceKind {
    Cron,
    GitCommit,
    StoreEvent,
    Webhook,
    Conversation,
    Manual,
}

impl AutomationSourceKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::GitCommit => "git_commit",
            Self::StoreEvent => "store_event",
            Self::Webhook => "webhook",
            Self::Conversation => "conversation",
            Self::Manual => "manual",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, AutomationError> {
        match raw.trim() {
            "cron" => Ok(Self::Cron),
            "git_commit" => Ok(Self::GitCommit),
            "store_event" => Ok(Self::StoreEvent),
            "webhook" => Ok(Self::Webhook),
            "conversation" => Ok(Self::Conversation),
            "manual" => Ok(Self::Manual),
            other => Err(AutomationError::InvalidArguments(format!(
                "invalid source_kind '{other}' (expected cron, git_commit, store_event, webhook, conversation, or manual)"
            ))),
        }
    }
}

/// Trigger source definition (`specs/automations.md` §3.2).
///
/// `StoreEvent` uses `event_kind` so it does not collide with the `kind` discriminator tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[schemars(transform = super::normalize_tagged_enum_schema)]
pub enum AutomationSource {
    Cron {
        expr: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tz: Option<String>,
    },
    GitCommit {
        repo: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path_glob: Option<String>,
    },
    StoreEvent {
        event_kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        topic: Option<String>,
    },
    Webhook {
        provider: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event: Option<String>,
    },
    Conversation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel: Option<String>,
    },
    Manual,
}

fn require_non_empty(field: &str, raw: &str) -> Result<String, AutomationError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AutomationError::InvalidArguments(format!(
            "{field} must be non-empty"
        )));
    }
    Ok(trimmed.to_string())
}

fn opt_non_empty(field: &str, raw: Option<&str>) -> Result<Option<String>, AutomationError> {
    match raw {
        None => Ok(None),
        Some(s) => require_non_empty(field, s).map(Some),
    }
}

impl AutomationSource {
    pub const fn kind(&self) -> AutomationSourceKind {
        match self {
            Self::Cron { .. } => AutomationSourceKind::Cron,
            Self::GitCommit { .. } => AutomationSourceKind::GitCommit,
            Self::StoreEvent { .. } => AutomationSourceKind::StoreEvent,
            Self::Webhook { .. } => AutomationSourceKind::Webhook,
            Self::Conversation { .. } => AutomationSourceKind::Conversation,
            Self::Manual => AutomationSourceKind::Manual,
        }
    }

    /// Validates and returns a normalized copy (trimmed fields, canonical IANA timezone name).
    pub fn validated(&self) -> Result<Self, AutomationError> {
        match self {
            Self::Cron { expr, tz } => {
                let expr = require_non_empty("source.expr", expr)?;
                CronExpr::parse(&expr)
                    .map_err(|e| AutomationError::InvalidArguments(format!("source.expr: {e}")))?;
                let tz = match tz.as_deref() {
                    None => None,
                    Some(raw) => Some(
                        parse_iana_tz(raw)
                            .map_err(|e| {
                                AutomationError::InvalidArguments(format!("source.tz: {e}"))
                            })?
                            .name()
                            .to_string(),
                    ),
                };
                Ok(Self::Cron { expr, tz })
            }
            Self::GitCommit {
                repo,
                branch,
                path_glob,
            } => Ok(Self::GitCommit {
                repo: require_non_empty("source.repo", repo)?,
                branch: opt_non_empty("source.branch", branch.as_deref())?,
                path_glob: opt_non_empty("source.path_glob", path_glob.as_deref())?,
            }),
            Self::StoreEvent {
                event_kind,
                channel,
                topic,
            } => Ok(Self::StoreEvent {
                event_kind: require_non_empty("source.event_kind", event_kind)?,
                channel: opt_non_empty("source.channel", channel.as_deref())?,
                topic: opt_non_empty("source.topic", topic.as_deref())?,
            }),
            Self::Webhook { provider, event } => Ok(Self::Webhook {
                provider: require_non_empty("source.provider", provider)?,
                event: opt_non_empty("source.event", event.as_deref())?,
            }),
            Self::Conversation { hint, channel } => {
                let hint = opt_non_empty("source.hint", hint.as_deref())?;
                if let Some(ref h) = hint {
                    let count = h.chars().count();
                    if count > MAX_CONVERSATION_HINT_CHARS {
                        return Err(AutomationError::InvalidArguments(format!(
                            "source.hint exceeds {MAX_CONVERSATION_HINT_CHARS} chars (got {count})"
                        )));
                    }
                }
                let channel = opt_non_empty("source.channel", channel.as_deref())?;
                if let Some(ref ch) = channel {
                    let stripped = ch
                        .strip_prefix("channel:")
                        .or_else(|| ch.strip_prefix('#'))
                        .unwrap_or(ch)
                        .trim();
                    if stripped.is_empty() {
                        return Err(AutomationError::InvalidArguments(
                            "source.channel must be non-empty after removing any '#' or 'channel:' prefix"
                                .into(),
                        ));
                    }
                }
                Ok(Self::Conversation { hint, channel })
            }
            Self::Manual => Ok(Self::Manual),
        }
    }
}

/// Deterministic execution guardrails (`specs/automations.md` §3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Guardrails {
    #[serde(default = "default_true")]
    pub ignore_self_runs: bool,
    pub one_shot: bool,
    pub cooldown_s: u64,
    #[serde(default = "default_max_fires_per_hour")]
    pub max_fires_per_hour: u32,
    #[serde(default = "default_max_depth")]
    #[schemars(range(min = 0, max = 16))]
    pub max_depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    #[serde(default = "default_max_consecutive_failures")]
    pub max_consecutive_failures: u32,
}

impl Default for Guardrails {
    fn default() -> Self {
        Self {
            ignore_self_runs: true,
            one_shot: false,
            cooldown_s: 0,
            max_fires_per_hour: DEFAULT_MAX_FIRES_PER_HOUR,
            max_depth: DEFAULT_CALL_DEPTH,
            dedup_key: None,
            max_consecutive_failures: DEFAULT_MAX_CONSECUTIVE_FAILURES,
        }
    }
}

impl Guardrails {
    pub fn validated(&self) -> Result<Self, AutomationError> {
        if self.max_depth > MAX_CALL_DEPTH {
            return Err(AutomationError::InvalidArguments(format!(
                "guardrails.max_depth ({}) must be within 0..={MAX_CALL_DEPTH}",
                self.max_depth
            )));
        }
        let dedup_key = opt_non_empty("guardrails.dedup_key", self.dedup_key.as_deref())?;
        Ok(Self {
            dedup_key,
            ..self.clone()
        })
    }
}

/// Persistent `automation` Store `Node` body (`specs/automations.md` §3.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Automation {
    pub id: String,
    pub title: String,
    pub enabled: bool,
    pub source: AutomationSource,
    pub when: Callable,
    #[serde(rename = "do")]
    pub action: Callable,
    #[serde(default)]
    pub guardrails: Guardrails,
    #[serde(default)]
    pub allowed_tools: BTreeSet<String>,
    #[serde(default = "default_timeout_s")]
    pub timeout_s: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ScopeBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at_ms: Option<i64>,
    #[serde(default)]
    pub consecutive_failures: u32,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl Automation {
    /// Validates and normalizes the rule, enforcing `when.allowed_tools ⊆ allowed_tools`,
    /// `do.allowed_tools ⊆ allowed_tools`, and `allowed_tools ⊆ caller_ceiling` when supplied.
    pub fn validated(
        &self,
        caller_ceiling: Option<&BTreeSet<String>>,
    ) -> Result<Self, AutomationError> {
        let id = validate_automation_id(&self.id)?;
        let title = validate_automation_title(&self.title)?;
        let source = self.source.validated()?;
        let guardrails = self.guardrails.validated()?;
        validate_tool_set(&self.allowed_tools)?;
        if let Some(ceiling) = caller_ceiling {
            narrow_allowed_tools(ceiling, &self.allowed_tools)?;
        }
        validate_timeout_s(self.timeout_s)?;
        if let Some(ref b) = self.budget {
            b.validate().map_err(AutomationError::InvalidArguments)?;
        }
        self.when.validate()?;
        self.action.validate()?;
        narrow_allowed_tools(&self.allowed_tools, self.when.allowed_tools())?;
        narrow_allowed_tools(&self.allowed_tools, self.action.allowed_tools())?;
        Ok(Self {
            id,
            title,
            enabled: self.enabled,
            source,
            when: self.when.clone(),
            action: self.action.clone(),
            guardrails,
            allowed_tools: self.allowed_tools.clone(),
            timeout_s: self.timeout_s,
            budget: self.budget,
            next_check_at_ms: self.next_check_at_ms,
            consecutive_failures: self.consecutive_failures,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        })
    }

    /// Compares user-authored specification fields for idempotent `automation.create`.
    pub fn same_spec(&self, other: &Self) -> bool {
        self.id == other.id
            && self.title == other.title
            && self.enabled == other.enabled
            && self.source == other.source
            && self.when == other.when
            && self.action == other.action
            && self.guardrails == other.guardrails
            && self.allowed_tools == other.allowed_tools
            && self.timeout_s == other.timeout_s
            && self.budget == other.budget
    }
}

pub fn automation_tags(
    tenant_id: &str,
    source_kind: AutomationSourceKind,
    status: AutomationStatus,
    one_shot: bool,
) -> Vec<String> {
    let mut tags = vec![
        AUTOMATION_KIND.to_string(),
        format!("tenant:{tenant_id}"),
        format!("source:{}", source_kind.as_str()),
        status.tag(),
    ];
    if one_shot {
        tags.push(AUTOMATION_ONE_SHOT_TAG.to_string());
    }
    tags
}

impl TypedNode for Automation {
    const KIND: &'static str = AUTOMATION_KIND;

    fn schema() -> NodeSchema {
        NodeSchema::new(NodeKind::parse(AUTOMATION_KIND).expect("valid automation NodeKind"))
            .with_required_fields([
                "id",
                "title",
                "enabled",
                "source",
                "when",
                "do",
                "guardrails",
                "allowed_tools",
                "timeout_s",
                "consecutive_failures",
                "created_at_ms",
                "updated_at_ms",
            ])
            .with_field_type("id", FieldType::NonEmptyString)
            .with_field_type("title", FieldType::NonEmptyString)
            .with_field_type("enabled", FieldType::Boolean)
            .with_field_type("source", FieldType::Object)
            .with_field_type("when", FieldType::Object)
            .with_field_type("do", FieldType::Object)
            .with_field_type("guardrails", FieldType::Object)
            .with_field_type("allowed_tools", FieldType::Array)
            .with_field_type("timeout_s", FieldType::Integer)
            .with_field_type("budget", FieldType::Object)
            .with_field_type("next_check_at_ms", FieldType::Integer)
            .with_field_type("consecutive_failures", FieldType::Integer)
            .with_field_type("created_at_ms", FieldType::Integer)
            .with_field_type("updated_at_ms", FieldType::Integer)
            .with_deny_unknown_fields(true)
            .with_allowed_status_tags(AUTOMATION_STATUS_TAGS.iter().copied())
            .with_require_status_tag(true)
    }

    fn extra_tags(&self) -> Vec<String> {
        let mut tags = vec![
            format!("source:{}", self.source.kind().as_str()),
            AutomationStatus::from_enabled(self.enabled).tag(),
        ];
        if self.guardrails.one_shot {
            tags.push(AUTOMATION_ONE_SHOT_TAG.to_string());
        }
        tags
    }
}

/// Immutable `automation_run` Store `Node` body (`specs/automations.md` §3.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationRun {
    pub run_id: String,
    pub automation_id: String,
    pub trace_id: String,
    pub source_kind: AutomationSourceKind,
    pub trigger_payload: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedup_key: Option<String>,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub duration_ms: u64,
    pub when_decision: WhenDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_verdict: Option<WhenVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_result: Option<CallResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_error: Option<CallError>,
    pub do_status: CallStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub do_output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub do_error: Option<CallError>,
    #[serde(default)]
    pub evidence_blobs: Vec<String>,
    #[serde(default)]
    pub usage: BudgetUsage,
    #[serde(default)]
    pub children: Vec<CallTraceEntry>,
    pub disabled_after_run: bool,
}

impl AutomationRun {
    /// Returns `true` when this run actually fired `do` (counted for `cooldown_s` and
    /// `max_fires_per_hour`).
    pub const fn counted_as_do_fire(&self) -> bool {
        matches!(self.when_decision, WhenDecision::Fired)
            && !matches!(self.do_status, CallStatus::Skipped)
    }
}

pub fn automation_run_tags(
    automation_id: &str,
    when_decision: WhenDecision,
    do_status: CallStatus,
) -> Vec<String> {
    vec![
        AUTOMATION_RUN_KIND.to_string(),
        automation_run_owner_tag(automation_id),
        format!("when:{}", when_decision.as_str()),
        format!("status:{}", do_status.as_str()),
    ]
}

impl TypedNode for AutomationRun {
    const KIND: &'static str = AUTOMATION_RUN_KIND;

    fn schema() -> NodeSchema {
        NodeSchema::new(
            NodeKind::parse(AUTOMATION_RUN_KIND).expect("valid automation_run NodeKind"),
        )
        .with_required_fields([
            "run_id",
            "automation_id",
            "trace_id",
            "source_kind",
            "trigger_payload",
            "started_at_ms",
            "finished_at_ms",
            "duration_ms",
            "when_decision",
            "do_status",
            "evidence_blobs",
            "usage",
            "children",
            "disabled_after_run",
        ])
        .with_field_type("run_id", FieldType::NonEmptyString)
        .with_field_type("automation_id", FieldType::NonEmptyString)
        .with_field_type("trace_id", FieldType::NonEmptyString)
        .with_field_type("source_kind", FieldType::NonEmptyString)
        .with_field_type("trigger_payload", FieldType::Any)
        .with_field_type("dedup_key", FieldType::String)
        .with_field_type("started_at_ms", FieldType::Integer)
        .with_field_type("finished_at_ms", FieldType::Integer)
        .with_field_type("duration_ms", FieldType::Integer)
        .with_field_type("when_decision", FieldType::NonEmptyString)
        .with_field_type("when_verdict", FieldType::Object)
        .with_field_type("when_result", FieldType::Object)
        .with_field_type("when_error", FieldType::Object)
        .with_field_type("do_status", FieldType::NonEmptyString)
        .with_field_type("do_output", FieldType::Any)
        .with_field_type("do_error", FieldType::Object)
        .with_field_type("evidence_blobs", FieldType::Array)
        .with_field_type("usage", FieldType::Object)
        .with_field_type("children", FieldType::Array)
        .with_field_type("disabled_after_run", FieldType::Boolean)
        .with_deny_unknown_fields(true)
        .with_allowed_status_tags(AUTOMATION_RUN_STATUS_TAGS.iter().copied())
        .with_require_status_tag(true)
    }

    fn extra_tags(&self) -> Vec<String> {
        vec![
            automation_run_owner_tag(&self.automation_id),
            format!("when:{}", self.when_decision.as_str()),
            format!("status:{}", self.do_status.as_str()),
        ]
    }
}

/// Plugin-scoped daemon-written edge `<automation> --automation.run--> node:<automation_run>`.
///
/// Registered directly as an [`EdgeSchema`] on [`GraphSchemaRegistry`] (matching other
/// plugin-scoped dotted edge kinds such as `cos.*`) rather than the shared client-writable
/// `TypedEdge` set in `clients/web/core/idb.ts`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AutomationRunEdge;

impl AutomationRunEdge {
    pub const KIND: &'static str = AUTOMATION_RUN_EDGE_KIND;

    pub fn kind() -> Result<EdgeKind, String> {
        EdgeKind::parse(Self::KIND)
    }

    pub fn schema() -> EdgeSchema {
        EdgeSchema::new(
            EdgeKind::parse(AUTOMATION_RUN_EDGE_KIND).expect("valid automation.run EdgeKind"),
            [NodeKind::parse(AUTOMATION_KIND).expect("valid automation NodeKind")],
            [NodeKind::parse(AUTOMATION_RUN_KIND).expect("valid automation_run NodeKind")],
        )
    }
}

/// Registers `automation`, `automation_run`, and `automation.run` on a [`GraphSchemaRegistry`].
pub fn register_automation_graph_schemas(reg: &mut GraphSchemaRegistry) -> Result<(), String> {
    reg.register_typed_node::<Automation>()?;
    reg.register_typed_node::<AutomationRun>()?;
    reg.register_edge(AutomationRunEdge::schema())?;
    Ok(())
}

// ── Tool & RPC request/response structs (`specs/automations.md`) ────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationCreateReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub title: String,
    pub source: AutomationSource,
    pub when: Callable,
    #[serde(rename = "do")]
    pub action: Callable,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrails: Option<Guardrails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 3600))]
    pub timeout_s: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<ScopeBudget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AutomationListReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<AutomationStatusFilter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<AutomationSourceKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationGetReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_runs: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub runs_limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationUpdateReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<AutomationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Callable>,
    #[serde(default, rename = "do", skip_serializing_if = "Option::is_none")]
    pub action: Option<Callable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrails: Option<Guardrails>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<BTreeSet<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 3600))]
    pub timeout_s: Option<u64>,
    /// Omitted preserves the existing budget; explicit JSON `null` clears it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_patch_option"
    )]
    #[schemars(with = "Option<ScopeBudget>")]
    pub budget: Option<Option<ScopeBudget>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationPauseReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationResumeReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationDeleteReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationRunNowReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_when: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationRunsReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1, max = 200))]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationVersionedRes {
    pub automation: Automation,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationListItem {
    pub node_id: String,
    pub tenant_id: String,
    pub automation: Automation,
    pub version: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationListRes {
    pub items: Vec<AutomationListItem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationGetRes {
    pub automation: Automation,
    pub version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<Vec<AutomationRun>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationDeleteRes {
    pub id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationRunNowRes {
    pub run: AutomationRun,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AutomationRunsRes {
    pub runs: Vec<AutomationRun>,
}

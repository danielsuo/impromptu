//! Versioned `cos_*` [`TableSpec`] definitions, row codecs, and the bounded
//! CAS-persisted [`CosTimerStore`] (`cos_timers`).
//!
//! All `cos_*` tables are `versioned = true` and mutated with `silent: true`
//! so quiet ticks, dedupe bookkeeping, and coalescing never bloat `events.seq`.

use crate::event::{validate_key, TriggerTier};
use crate::{
    CosError, CosErrorCode, DEFAULT_CAS_RETRIES, DEFAULT_MAX_TIMER_ROWS, EVENT_TIMER_DUE,
    TABLE_COS_BUDGET_LEDGER, TABLE_COS_COALESCE, TABLE_COS_DEDUPE, TABLE_COS_REACTIONS,
    TABLE_COS_TIMERS, TABLE_COS_WATERMARKS,
};
use impromptu_core::state::{
    ColSpec, ColType, CommitError, CommitMeta, CommitOp, CommitProvenance, Filter, IndexSpec,
    OrderBy, Precondition, RowData, SqlVal, StoreBackend, StoreRead, StoreReadResult, TableQuery,
    TableSpec,
};
use impromptu_core::types::{IfcLabel, TrustClass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Returns the versioned [`TableSpec`] for `cos_dedupe`.
pub fn cos_dedupe_spec() -> TableSpec {
    TableSpec::new(
        TABLE_COS_DEDUPE,
        "pk",
        vec![
            ColSpec::new("pk", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("trigger_id", ColType::Text),
            ColSpec::new("provider_pkg", ColType::Text),
            ColSpec::new("dedupe_sha256", ColType::Text),
            ColSpec::new("tier", ColType::Text),
            ColSpec::new("escalated", ColType::Bool),
            ColSpec::new("buffered", ColType::Bool),
            ColSpec::new("first_seen_ms", ColType::Int),
            ColSpec::new("last_seen_ms", ColType::Int),
            ColSpec::new("expires_at_ms", ColType::Int),
            ColSpec::new("store_seq", ColType::Int),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new("idx_cos_dedupe_expires", vec!["expires_at_ms".into()]),
        IndexSpec::new("idx_cos_dedupe_lru", vec!["last_seen_ms".into()]),
        IndexSpec::new("idx_cos_dedupe_pkg", vec!["provider_pkg".into()]),
    ])
    .with_versioned(true)
}

/// Returns the versioned [`TableSpec`] for `cos_coalesce`.
pub fn cos_coalesce_spec() -> TableSpec {
    TableSpec::new(
        TABLE_COS_COALESCE,
        "pk",
        vec![
            ColSpec::new("pk", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("loop_id", ColType::Text),
            ColSpec::new("provider_pkg", ColType::Text),
            ColSpec::nullable("subject_key", ColType::Text),
            ColSpec::new("tier", ColType::Text),
            ColSpec::new("opened_at_ms", ColType::Int),
            ColSpec::new("flush_at_ms", ColType::Int),
            ColSpec::new("item_count", ColType::Int),
            ColSpec::new("dropped_count", ColType::Int),
            ColSpec::new("bytes_used", ColType::Int),
            ColSpec::new("max_store_seq", ColType::Int),
            ColSpec::new("provenance", ColType::Text),
            ColSpec::new("ifc_label", ColType::Json),
            ColSpec::new("items", ColType::Json),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new("idx_cos_coalesce_flush", vec!["flush_at_ms".into()]),
        IndexSpec::new(
            "idx_cos_coalesce_scope",
            vec!["scope_id".into(), "loop_id".into()],
        ),
    ])
    .with_versioned(true)
}

/// Returns the versioned [`TableSpec`] for `cos_watermarks`.
pub fn cos_watermarks_spec() -> TableSpec {
    TableSpec::new(
        TABLE_COS_WATERMARKS,
        "pk",
        vec![
            ColSpec::new("pk", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("stream_key", ColType::Text),
            ColSpec::new("last_seq", ColType::Int),
            ColSpec::new("last_event_ms", ColType::Int),
            ColSpec::new("overlap_floor_ms", ColType::Int),
            ColSpec::new("last_wake_ms", ColType::Int),
            ColSpec::new("window_start_ms", ColType::Int),
            ColSpec::new("window_wake_count", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
    )
    .with_indexes(vec![IndexSpec::new(
        "idx_cos_watermarks_updated",
        vec!["updated_at_ms".into()],
    )])
    .with_versioned(true)
}

/// Returns the versioned [`TableSpec`] for `cos_timers`.
pub fn cos_timers_spec() -> TableSpec {
    TableSpec::new(
        TABLE_COS_TIMERS,
        "timer_id",
        vec![
            ColSpec::new("timer_id", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("provider_pkg", ColType::Text),
            ColSpec::new("run_id", ColType::Text),
            ColSpec::new("epoch", ColType::Int),
            ColSpec::new("step_seq", ColType::Int),
            ColSpec::new("kind", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("due_at_ms", ColType::Int),
            ColSpec::nullable("pause_reason", ColType::Text),
            ColSpec::new("dedupe_key", ColType::Text),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new(
            "idx_cos_timers_due",
            vec!["status".into(), "due_at_ms".into()],
        ),
        IndexSpec::new(
            "idx_cos_timers_pkg",
            vec!["provider_pkg".into(), "status".into()],
        ),
        IndexSpec::new(
            "idx_cos_timers_scope",
            vec!["scope_id".into(), "status".into()],
        ),
    ])
    .with_versioned(true)
}

/// Returns the versioned [`TableSpec`] for `cos_reactions`.
pub fn cos_reactions_spec() -> TableSpec {
    TableSpec::new(
        TABLE_COS_REACTIONS,
        "pk",
        vec![
            ColSpec::new("pk", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("category", ColType::Text),
            ColSpec::new("fingerprint", ColType::Text),
            ColSpec::new("dismiss_count", ColType::Int),
            ColSpec::new("last_severity", ColType::Int),
            ColSpec::new("last_revision", ColType::Int),
            ColSpec::new("mute_offered", ColType::Bool),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new(
            "idx_cos_reactions_cat",
            vec!["scope_id".into(), "category".into()],
        ),
        IndexSpec::new("idx_cos_reactions_updated", vec!["updated_at_ms".into()]),
    ])
    .with_versioned(true)
}

/// Returns the versioned [`TableSpec`] for `cos_budget_ledger`.
pub fn cos_budget_ledger_spec() -> TableSpec {
    TableSpec::new(
        TABLE_COS_BUDGET_LEDGER,
        "run_id",
        vec![
            ColSpec::new("run_id", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("provider_pkg", ColType::Text),
            ColSpec::new("tokens_spent", ColType::Int),
            ColSpec::new("cost_micros_spent", ColType::Int),
            ColSpec::new("steps_spent", ColType::Int),
            ColSpec::new("agents_spent", ColType::Int),
            ColSpec::new("repairs_spent", ColType::Int),
            ColSpec::new("burst_iterations", ColType::Int),
            ColSpec::new("window_24h_start_ms", ColType::Int),
            ColSpec::new("window_24h_iterations", ColType::Int),
            ColSpec::new("last_activity_ms", ColType::Int),
            ColSpec::new("state_json", ColType::Text),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
    )
    .with_indexes(vec![
        IndexSpec::new(
            "idx_cos_budget_ledger_scope",
            vec!["scope_id".into(), "provider_pkg".into()],
        ),
        IndexSpec::new(
            "idx_cos_budget_ledger_updated",
            vec!["updated_at_ms".into()],
        ),
    ])
    .with_versioned(true)
}

/// Returns all six versioned [`TableSpec`]s owned by `packages/cos`.
pub fn cos_table_specs() -> Vec<TableSpec> {
    vec![
        cos_dedupe_spec(),
        cos_coalesce_spec(),
        cos_watermarks_spec(),
        cos_timers_spec(),
        cos_reactions_spec(),
        cos_budget_ledger_spec(),
    ]
}

/// Idempotently validates and registers all six `cos_*` tables on `store`.
pub fn ensure_cos_tables(store: &dyn StoreBackend) -> Result<(), CosError> {
    for spec in cos_table_specs() {
        spec.validate()
            .map_err(|msg| CosError::at(CosErrorCode::StoreError, &spec.name, msg))?;
        store
            .ensure_table_spec(&spec)
            .map_err(|msg| CosError::at(CosErrorCode::StoreError, &spec.name, msg))?;
    }
    Ok(())
}

/// One-shot timer category persisted in `cos_timers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimerKind {
    GotoDelay,
    WaitTimeout,
    CoalesceFlush,
    CommitmentSla,
}

impl TimerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GotoDelay => "goto_delay",
            Self::WaitTimeout => "wait_timeout",
            Self::CoalesceFlush => "coalesce_flush",
            Self::CommitmentSla => "commitment_sla",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "goto_delay" => Some(Self::GotoDelay),
            "wait_timeout" => Some(Self::WaitTimeout),
            "coalesce_flush" => Some(Self::CoalesceFlush),
            "commitment_sla" => Some(Self::CommitmentSla),
            _ => None,
        }
    }
}

/// Lifecycle state of a `cos_timers` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TimerStatus {
    Armed,
    Paused,
    Fired,
    Cancelled,
}

impl TimerStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Armed => "armed",
            Self::Paused => "paused",
            Self::Fired => "fired",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "armed" => Some(Self::Armed),
            "paused" => Some(Self::Paused),
            "fired" => Some(Self::Fired),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }

    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Fired | Self::Cancelled)
    }
}

/// Input specification for arming a one-shot timer in `cos_timers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CosTimerSpec {
    pub timer_id: String,
    pub scope_id: String,
    pub provider_pkg: String,
    pub run_id: String,
    pub epoch: u64,
    pub step_seq: u64,
    pub kind: TimerKind,
    pub due_at_ms: i64,
}

impl CosTimerSpec {
    pub fn dedupe_key(&self) -> String {
        format!(
            "timer:{}:{}:{}:{}",
            self.run_id,
            self.epoch,
            self.step_seq,
            self.kind.as_str()
        )
    }

    pub fn validate(&self) -> Result<(), CosError> {
        validate_key(&self.timer_id, "timer_id")?;
        validate_key(&self.scope_id, "scope_id")?;
        validate_key(&self.provider_pkg, "provider_pkg")?;
        validate_key(&self.run_id, "run_id")?;
        let _ = u64_to_i64(self.epoch, "epoch")?;
        let _ = u64_to_i64(self.step_seq, "step_seq")?;
        if self.due_at_ms < 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "due_at_ms",
                format!("due_at_ms must be non-negative (got {})", self.due_at_ms),
            ));
        }
        Ok(())
    }
}

/// Persisted `cos_timers` row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CosTimer {
    pub timer_id: String,
    pub scope_id: String,
    pub provider_pkg: String,
    pub run_id: String,
    pub epoch: u64,
    pub step_seq: u64,
    pub kind: TimerKind,
    pub status: TimerStatus,
    pub due_at_ms: i64,
    pub pause_reason: Option<String>,
    pub dedupe_key: String,
    pub updated_at_ms: i64,
    pub version: u64,
}

impl CosTimer {
    pub(crate) fn from_spec(spec: &CosTimerSpec, now_ms: i64) -> Result<Self, CosError> {
        spec.validate()?;
        Ok(Self {
            timer_id: spec.timer_id.clone(),
            scope_id: spec.scope_id.clone(),
            provider_pkg: spec.provider_pkg.clone(),
            run_id: spec.run_id.clone(),
            epoch: spec.epoch,
            step_seq: spec.step_seq,
            kind: spec.kind,
            status: TimerStatus::Armed,
            due_at_ms: spec.due_at_ms,
            pause_reason: None,
            dedupe_key: spec.dedupe_key(),
            updated_at_ms: now_ms,
            version: 0,
        })
    }

    pub(crate) fn from_row(row: &RowData) -> Result<Self, CosError> {
        let kind_raw = req_text(row, TABLE_COS_TIMERS, "kind")?;
        let kind = TimerKind::parse(&kind_raw).ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_timers.kind",
                format!("unknown timer kind '{kind_raw}'"),
            )
        })?;
        let status_raw = req_text(row, TABLE_COS_TIMERS, "status")?;
        let status = TimerStatus::parse(&status_raw).ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_timers.status",
                format!("unknown timer status '{status_raw}'"),
            )
        })?;
        Ok(Self {
            timer_id: req_text(row, TABLE_COS_TIMERS, "timer_id")?,
            scope_id: req_text(row, TABLE_COS_TIMERS, "scope_id")?,
            provider_pkg: req_text(row, TABLE_COS_TIMERS, "provider_pkg")?,
            run_id: req_text(row, TABLE_COS_TIMERS, "run_id")?,
            epoch: req_u64(row, TABLE_COS_TIMERS, "epoch")?,
            step_seq: req_u64(row, TABLE_COS_TIMERS, "step_seq")?,
            kind,
            status,
            due_at_ms: req_i64(row, TABLE_COS_TIMERS, "due_at_ms")?,
            pause_reason: opt_text(row, TABLE_COS_TIMERS, "pause_reason")?,
            dedupe_key: req_text(row, TABLE_COS_TIMERS, "dedupe_key")?,
            updated_at_ms: req_i64(row, TABLE_COS_TIMERS, "updated_at_ms")?,
            version: row.version.unwrap_or(0),
        })
    }

    pub(crate) fn to_put_op(&self, actor: &str) -> Result<CommitOp, CosError> {
        let mut values = BTreeMap::new();
        values.insert("timer_id".into(), SqlVal::Text(self.timer_id.clone()));
        values.insert("scope_id".into(), SqlVal::Text(self.scope_id.clone()));
        values.insert(
            "provider_pkg".into(),
            SqlVal::Text(self.provider_pkg.clone()),
        );
        values.insert("run_id".into(), SqlVal::Text(self.run_id.clone()));
        values.insert("epoch".into(), SqlVal::Int(u64_to_i64(self.epoch, "epoch")?));
        values.insert(
            "step_seq".into(),
            SqlVal::Int(u64_to_i64(self.step_seq, "step_seq")?),
        );
        values.insert("kind".into(), SqlVal::Text(self.kind.as_str().into()));
        values.insert("status".into(), SqlVal::Text(self.status.as_str().into()));
        values.insert("due_at_ms".into(), SqlVal::Int(self.due_at_ms));
        values.insert(
            "pause_reason".into(),
            match &self.pause_reason {
                Some(r) => SqlVal::Text(r.clone()),
                None => SqlVal::Null,
            },
        );
        values.insert("dedupe_key".into(), SqlVal::Text(self.dedupe_key.clone()));
        values.insert("updated_at_ms".into(), SqlVal::Int(self.updated_at_ms));
        Ok(CommitOp::TablePut {
            table: TABLE_COS_TIMERS.into(),
            pk: SqlVal::Text(self.timer_id.clone()),
            values,
            actor: actor.into(),
            silent: true,
        })
    }
}

/// Compact summary of one event buffered inside a `cos_coalesce` bucket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CoalescedItem {
    pub dedupe_pk: String,
    pub store_seq: u64,
    pub event_kind: String,
    pub trigger_id: String,
    pub dedupe_key: String,
    pub tier: TriggerTier,
    pub provenance: CommitProvenance,
    pub trust_class: TrustClass,
    pub actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_ref: Option<String>,
    pub payload: Value,
    pub occurred_at_ms: i64,
}

/// Persisted `cos_watermarks` row tracking monotonic replay cursors and the
/// durable `AttentionCap` wake window for `(scope_id, stream_key)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CosWatermark {
    pub pk: String,
    pub scope_id: String,
    pub stream_key: String,
    pub last_seq: u64,
    pub last_event_ms: i64,
    pub overlap_floor_ms: i64,
    /// UTC epoch ms of the most recent delivered wake (`-1` when none yet).
    pub last_wake_ms: i64,
    /// UTC epoch ms when the current `AttentionCap` window opened (`-1` when none yet).
    pub window_start_ms: i64,
    pub window_wake_count: u32,
    pub updated_at_ms: i64,
    pub version: u64,
}

impl CosWatermark {
    pub(crate) fn fresh(pk: String, scope_id: &str, stream_key: &str) -> Self {
        Self {
            pk,
            scope_id: scope_id.to_string(),
            stream_key: stream_key.to_string(),
            last_seq: 0,
            last_event_ms: 0,
            overlap_floor_ms: 0,
            last_wake_ms: -1,
            window_start_ms: -1,
            window_wake_count: 0,
            updated_at_ms: 0,
            version: 0,
        }
    }

    pub(crate) fn from_row(row: &RowData) -> Result<Self, CosError> {
        let count_u64 = req_u64(row, TABLE_COS_WATERMARKS, "window_wake_count")?;
        let window_wake_count = u32::try_from(count_u64).map_err(|_| {
            CosError::at(
                CosErrorCode::OutOfBounds,
                "cos_watermarks.window_wake_count",
                format!("window_wake_count {count_u64} exceeds u32"),
            )
        })?;
        Ok(Self {
            pk: req_text(row, TABLE_COS_WATERMARKS, "pk")?,
            scope_id: req_text(row, TABLE_COS_WATERMARKS, "scope_id")?,
            stream_key: req_text(row, TABLE_COS_WATERMARKS, "stream_key")?,
            last_seq: req_u64(row, TABLE_COS_WATERMARKS, "last_seq")?,
            last_event_ms: req_i64(row, TABLE_COS_WATERMARKS, "last_event_ms")?,
            overlap_floor_ms: req_i64(row, TABLE_COS_WATERMARKS, "overlap_floor_ms")?,
            last_wake_ms: req_i64(row, TABLE_COS_WATERMARKS, "last_wake_ms")?,
            window_start_ms: req_i64(row, TABLE_COS_WATERMARKS, "window_start_ms")?,
            window_wake_count,
            updated_at_ms: req_i64(row, TABLE_COS_WATERMARKS, "updated_at_ms")?,
            version: row.version.unwrap_or(0),
        })
    }

    pub(crate) fn to_put_op(&self, actor: &str) -> Result<CommitOp, CosError> {
        let mut values = BTreeMap::new();
        values.insert("pk".into(), SqlVal::Text(self.pk.clone()));
        values.insert("scope_id".into(), SqlVal::Text(self.scope_id.clone()));
        values.insert("stream_key".into(), SqlVal::Text(self.stream_key.clone()));
        values.insert(
            "last_seq".into(),
            SqlVal::Int(u64_to_i64(self.last_seq, "last_seq")?),
        );
        values.insert("last_event_ms".into(), SqlVal::Int(self.last_event_ms));
        values.insert("overlap_floor_ms".into(), SqlVal::Int(self.overlap_floor_ms));
        values.insert("last_wake_ms".into(), SqlVal::Int(self.last_wake_ms));
        values.insert("window_start_ms".into(), SqlVal::Int(self.window_start_ms));
        values.insert(
            "window_wake_count".into(),
            SqlVal::Int(i64::from(self.window_wake_count)),
        );
        values.insert("updated_at_ms".into(), SqlVal::Int(self.updated_at_ms));
        Ok(CommitOp::TablePut {
            table: TABLE_COS_WATERMARKS.into(),
            pk: SqlVal::Text(self.pk.clone()),
            values,
            actor: actor.into(),
            silent: true,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DedupeRow {
    pub pk: String,
    pub scope_id: String,
    pub trigger_id: String,
    pub provider_pkg: String,
    pub dedupe_sha256: String,
    pub tier: TriggerTier,
    pub escalated: bool,
    pub buffered: bool,
    pub first_seen_ms: i64,
    pub last_seen_ms: i64,
    pub expires_at_ms: i64,
    pub store_seq: u64,
    pub version: u64,
}

impl DedupeRow {
    pub(crate) fn from_row(row: &RowData) -> Result<Self, CosError> {
        let tier_raw = req_text(row, TABLE_COS_DEDUPE, "tier")?;
        let tier = TriggerTier::parse(&tier_raw).ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_dedupe.tier",
                format!("unknown trigger tier '{tier_raw}'"),
            )
        })?;
        Ok(Self {
            pk: req_text(row, TABLE_COS_DEDUPE, "pk")?,
            scope_id: req_text(row, TABLE_COS_DEDUPE, "scope_id")?,
            trigger_id: req_text(row, TABLE_COS_DEDUPE, "trigger_id")?,
            provider_pkg: req_text(row, TABLE_COS_DEDUPE, "provider_pkg")?,
            dedupe_sha256: req_text(row, TABLE_COS_DEDUPE, "dedupe_sha256")?,
            tier,
            escalated: req_bool(row, TABLE_COS_DEDUPE, "escalated")?,
            buffered: req_bool(row, TABLE_COS_DEDUPE, "buffered")?,
            first_seen_ms: req_i64(row, TABLE_COS_DEDUPE, "first_seen_ms")?,
            last_seen_ms: req_i64(row, TABLE_COS_DEDUPE, "last_seen_ms")?,
            expires_at_ms: req_i64(row, TABLE_COS_DEDUPE, "expires_at_ms")?,
            store_seq: req_u64(row, TABLE_COS_DEDUPE, "store_seq")?,
            version: row.version.unwrap_or(0),
        })
    }

    pub(crate) fn to_put_op(&self, actor: &str) -> Result<CommitOp, CosError> {
        let mut values = BTreeMap::new();
        values.insert("pk".into(), SqlVal::Text(self.pk.clone()));
        values.insert("scope_id".into(), SqlVal::Text(self.scope_id.clone()));
        values.insert("trigger_id".into(), SqlVal::Text(self.trigger_id.clone()));
        values.insert(
            "provider_pkg".into(),
            SqlVal::Text(self.provider_pkg.clone()),
        );
        values.insert(
            "dedupe_sha256".into(),
            SqlVal::Text(self.dedupe_sha256.clone()),
        );
        values.insert("tier".into(), SqlVal::Text(self.tier.as_str().into()));
        values.insert("escalated".into(), SqlVal::Bool(self.escalated));
        values.insert("buffered".into(), SqlVal::Bool(self.buffered));
        values.insert("first_seen_ms".into(), SqlVal::Int(self.first_seen_ms));
        values.insert("last_seen_ms".into(), SqlVal::Int(self.last_seen_ms));
        values.insert("expires_at_ms".into(), SqlVal::Int(self.expires_at_ms));
        values.insert(
            "store_seq".into(),
            SqlVal::Int(u64_to_i64(self.store_seq, "store_seq")?),
        );
        Ok(CommitOp::TablePut {
            table: TABLE_COS_DEDUPE.into(),
            pk: SqlVal::Text(self.pk.clone()),
            values,
            actor: actor.into(),
            silent: true,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CoalesceBucket {
    pub pk: String,
    pub scope_id: String,
    pub loop_id: String,
    pub provider_pkg: String,
    pub subject_key: Option<String>,
    pub tier: TriggerTier,
    pub opened_at_ms: i64,
    pub flush_at_ms: i64,
    pub dropped_count: u64,
    pub bytes_used: usize,
    pub max_store_seq: u64,
    pub provenance: CommitProvenance,
    pub ifc_label: IfcLabel,
    pub items: Vec<CoalescedItem>,
    pub version: u64,
}

impl CoalesceBucket {
    pub(crate) fn from_row(row: &RowData) -> Result<Self, CosError> {
        let tier_raw = req_text(row, TABLE_COS_COALESCE, "tier")?;
        let tier = TriggerTier::parse(&tier_raw).ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_coalesce.tier",
                format!("unknown trigger tier '{tier_raw}'"),
            )
        })?;
        let prov_raw = req_text(row, TABLE_COS_COALESCE, "provenance")?;
        let provenance = CommitProvenance::parse(&prov_raw).ok_or_else(|| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_coalesce.provenance",
                format!("unknown provenance '{prov_raw}'"),
            )
        })?;
        let ifc_val = req_json(row, TABLE_COS_COALESCE, "ifc_label")?;
        let ifc_label: IfcLabel = serde_json::from_value(ifc_val).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_coalesce.ifc_label",
                err.to_string(),
            )
        })?;
        let items_val = req_json(row, TABLE_COS_COALESCE, "items")?;
        let items: Vec<CoalescedItem> = serde_json::from_value(items_val).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_coalesce.items",
                err.to_string(),
            )
        })?;
        let bytes_u64 = req_u64(row, TABLE_COS_COALESCE, "bytes_used")?;
        let bytes_used = usize::try_from(bytes_u64).map_err(|_| {
            CosError::at(
                CosErrorCode::OutOfBounds,
                "cos_coalesce.bytes_used",
                format!("bytes_used {bytes_u64} exceeds usize"),
            )
        })?;
        Ok(Self {
            pk: req_text(row, TABLE_COS_COALESCE, "pk")?,
            scope_id: req_text(row, TABLE_COS_COALESCE, "scope_id")?,
            loop_id: req_text(row, TABLE_COS_COALESCE, "loop_id")?,
            provider_pkg: req_text(row, TABLE_COS_COALESCE, "provider_pkg")?,
            subject_key: opt_text(row, TABLE_COS_COALESCE, "subject_key")?,
            tier,
            opened_at_ms: req_i64(row, TABLE_COS_COALESCE, "opened_at_ms")?,
            flush_at_ms: req_i64(row, TABLE_COS_COALESCE, "flush_at_ms")?,
            dropped_count: req_u64(row, TABLE_COS_COALESCE, "dropped_count")?,
            bytes_used,
            max_store_seq: req_u64(row, TABLE_COS_COALESCE, "max_store_seq")?,
            provenance,
            ifc_label,
            items,
            version: row.version.unwrap_or(0),
        })
    }

    pub(crate) fn to_put_op(&self, actor: &str) -> Result<CommitOp, CosError> {
        let ifc_json = serde_json::to_value(&self.ifc_label).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_coalesce.ifc_label",
                err.to_string(),
            )
        })?;
        let items_json = serde_json::to_value(&self.items).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_coalesce.items",
                err.to_string(),
            )
        })?;
        let mut values = BTreeMap::new();
        values.insert("pk".into(), SqlVal::Text(self.pk.clone()));
        values.insert("scope_id".into(), SqlVal::Text(self.scope_id.clone()));
        values.insert("loop_id".into(), SqlVal::Text(self.loop_id.clone()));
        values.insert(
            "provider_pkg".into(),
            SqlVal::Text(self.provider_pkg.clone()),
        );
        values.insert(
            "subject_key".into(),
            match &self.subject_key {
                Some(s) => SqlVal::Text(s.clone()),
                None => SqlVal::Null,
            },
        );
        values.insert("tier".into(), SqlVal::Text(self.tier.as_str().into()));
        values.insert("opened_at_ms".into(), SqlVal::Int(self.opened_at_ms));
        values.insert("flush_at_ms".into(), SqlVal::Int(self.flush_at_ms));
        values.insert(
            "item_count".into(),
            SqlVal::Int(u64_to_i64(self.items.len() as u64, "item_count")?),
        );
        values.insert(
            "dropped_count".into(),
            SqlVal::Int(u64_to_i64(self.dropped_count, "dropped_count")?),
        );
        values.insert(
            "bytes_used".into(),
            SqlVal::Int(u64_to_i64(self.bytes_used as u64, "bytes_used")?),
        );
        values.insert(
            "max_store_seq".into(),
            SqlVal::Int(u64_to_i64(self.max_store_seq, "max_store_seq")?),
        );
        values.insert(
            "provenance".into(),
            SqlVal::Text(self.provenance.as_str().into()),
        );
        values.insert("ifc_label".into(), SqlVal::Json(ifc_json));
        values.insert("items".into(), SqlVal::Json(items_json));
        Ok(CommitOp::TablePut {
            table: TABLE_COS_COALESCE.into(),
            pk: SqlVal::Text(self.pk.clone()),
            values,
            actor: actor.into(),
            silent: true,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReactionRow {
    pub pk: String,
    pub scope_id: String,
    pub category: String,
    pub fingerprint: String,
    pub dismiss_count: u64,
    pub last_severity: i64,
    pub last_revision: i64,
    pub mute_offered: bool,
    pub updated_at_ms: i64,
    pub version: u64,
}

impl ReactionRow {
    pub(crate) fn from_row(row: &RowData) -> Result<Self, CosError> {
        Ok(Self {
            pk: req_text(row, TABLE_COS_REACTIONS, "pk")?,
            scope_id: req_text(row, TABLE_COS_REACTIONS, "scope_id")?,
            category: req_text(row, TABLE_COS_REACTIONS, "category")?,
            fingerprint: req_text(row, TABLE_COS_REACTIONS, "fingerprint")?,
            dismiss_count: req_u64(row, TABLE_COS_REACTIONS, "dismiss_count")?,
            last_severity: req_i64(row, TABLE_COS_REACTIONS, "last_severity")?,
            last_revision: req_i64(row, TABLE_COS_REACTIONS, "last_revision")?,
            mute_offered: req_bool(row, TABLE_COS_REACTIONS, "mute_offered")?,
            updated_at_ms: req_i64(row, TABLE_COS_REACTIONS, "updated_at_ms")?,
            version: row.version.unwrap_or(0),
        })
    }

    pub(crate) fn to_put_op(&self, actor: &str) -> Result<CommitOp, CosError> {
        let mut values = BTreeMap::new();
        values.insert("pk".into(), SqlVal::Text(self.pk.clone()));
        values.insert("scope_id".into(), SqlVal::Text(self.scope_id.clone()));
        values.insert("category".into(), SqlVal::Text(self.category.clone()));
        values.insert("fingerprint".into(), SqlVal::Text(self.fingerprint.clone()));
        values.insert(
            "dismiss_count".into(),
            SqlVal::Int(u64_to_i64(self.dismiss_count, "dismiss_count")?),
        );
        values.insert("last_severity".into(), SqlVal::Int(self.last_severity));
        values.insert("last_revision".into(), SqlVal::Int(self.last_revision));
        values.insert("mute_offered".into(), SqlVal::Bool(self.mute_offered));
        values.insert("updated_at_ms".into(), SqlVal::Int(self.updated_at_ms));
        Ok(CommitOp::TablePut {
            table: TABLE_COS_REACTIONS.into(),
            pk: SqlVal::Text(self.pk.clone()),
            values,
            actor: actor.into(),
            silent: true,
        })
    }
}

pub(crate) fn u64_to_i64(val: u64, field: &str) -> Result<i64, CosError> {
    i64::try_from(val).map_err(|_| {
        CosError::at(
            CosErrorCode::OutOfBounds,
            field,
            format!("value {val} exceeds signed 64-bit Store integer range"),
        )
    })
}

pub(crate) fn req_text(row: &RowData, table: &str, col: &str) -> Result<String, CosError> {
    match row.columns.get(col) {
        Some(SqlVal::Text(s)) => Ok(s.clone()),
        other => Err(CosError::at(
            CosErrorCode::ParseError,
            format!("{table}.{col}"),
            format!("expected text column, got {other:?}"),
        )),
    }
}

pub(crate) fn opt_text(row: &RowData, table: &str, col: &str) -> Result<Option<String>, CosError> {
    match row.columns.get(col) {
        None | Some(SqlVal::Null) => Ok(None),
        Some(SqlVal::Text(s)) => Ok(Some(s.clone())),
        other => Err(CosError::at(
            CosErrorCode::ParseError,
            format!("{table}.{col}"),
            format!("expected nullable text column, got {other:?}"),
        )),
    }
}

pub(crate) fn req_i64(row: &RowData, table: &str, col: &str) -> Result<i64, CosError> {
    match row.columns.get(col) {
        Some(SqlVal::Int(v)) => Ok(*v),
        other => Err(CosError::at(
            CosErrorCode::ParseError,
            format!("{table}.{col}"),
            format!("expected int column, got {other:?}"),
        )),
    }
}

pub(crate) fn req_u64(row: &RowData, table: &str, col: &str) -> Result<u64, CosError> {
    let raw = req_i64(row, table, col)?;
    u64::try_from(raw).map_err(|_| {
        CosError::at(
            CosErrorCode::OutOfBounds,
            format!("{table}.{col}"),
            format!("expected non-negative integer, got {raw}"),
        )
    })
}

pub(crate) fn req_bool(row: &RowData, table: &str, col: &str) -> Result<bool, CosError> {
    match row.columns.get(col) {
        Some(SqlVal::Bool(b)) => Ok(*b),
        other => Err(CosError::at(
            CosErrorCode::ParseError,
            format!("{table}.{col}"),
            format!("expected bool column, got {other:?}"),
        )),
    }
}

pub(crate) fn req_json(row: &RowData, table: &str, col: &str) -> Result<Value, CosError> {
    match row.columns.get(col) {
        Some(SqlVal::Json(v)) => Ok(v.clone()),
        Some(SqlVal::Text(s)) => serde_json::from_str(s).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                format!("{table}.{col}"),
                err.to_string(),
            )
        }),
        other => Err(CosError::at(
            CosErrorCode::ParseError,
            format!("{table}.{col}"),
            format!("expected json column, got {other:?}"),
        )),
    }
}

pub(crate) fn table_get(
    store: &dyn StoreBackend,
    table: &str,
    pk: &str,
) -> Result<Option<RowData>, CosError> {
    match store
        .read(StoreRead::TableGet {
            table: table.into(),
            pk: SqlVal::Text(pk.into()),
        })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, table, msg))?
    {
        StoreReadResult::TableRow(row) => Ok(row),
        _ => Err(CosError::at(
            CosErrorCode::StoreError,
            table,
            "unexpected StoreReadResult for TableGet",
        )),
    }
}

pub(crate) fn table_query(
    store: &dyn StoreBackend,
    table: &str,
    query: TableQuery,
) -> Result<Vec<RowData>, CosError> {
    match store
        .read(StoreRead::TableQuery {
            table: table.into(),
            query,
        })
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, table, msg))?
    {
        StoreReadResult::TableRows(rows) => Ok(rows),
        _ => Err(CosError::at(
            CosErrorCode::StoreError,
            table,
            "unexpected StoreReadResult for TableQuery",
        )),
    }
}

pub(crate) fn try_table_query(
    store: &dyn StoreBackend,
    spec: &TableSpec,
    query: TableQuery,
) -> Result<Option<Vec<RowData>>, CosError> {
    match store
        .try_read_table_spec(
            spec,
            StoreRead::TableQuery {
                table: spec.name.clone(),
                query,
            },
        )
        .map_err(|msg| CosError::at(CosErrorCode::StoreError, &spec.name, msg))?
    {
        None => Ok(None),
        Some(StoreReadResult::TableRows(rows)) => Ok(Some(rows)),
        Some(_) => Err(CosError::at(
            CosErrorCode::StoreError,
            &spec.name,
            "unexpected StoreReadResult for try_read_table_spec",
        )),
    }
}

pub(crate) fn table_version_pre(table: &str, pk: &str, expected: u64) -> Precondition {
    Precondition::TableVersion {
        table: table.into(),
        pk: SqlVal::Text(pk.into()),
        expected,
    }
}

pub(crate) fn silent_delete_op(table: &str, pk: &str, actor: &str) -> CommitOp {
    CommitOp::TableDelete {
        table: table.into(),
        pk: SqlVal::Text(pk.into()),
        actor: actor.into(),
        silent: true,
    }
}

pub(crate) fn map_commit_err(field: &str, err: CommitError) -> CosError {
    match err {
        CommitError::PreconditionFailed(msg) => CosError::at(CosErrorCode::CasConflict, field, msg),
        CommitError::PermissionDenied(msg) => {
            CosError::at(CosErrorCode::PolicyViolation, field, msg)
        }
        other => CosError::at(CosErrorCode::StoreError, field, other.to_string()),
    }
}

/// Appends CAS-guarded `TableDelete` ops evicting the oldest rows (ordered by
/// `order_col ASC`, tie-broken by `pk ASC`) so inserting one new row stays
/// within `max_rows`.
pub(crate) fn plan_lru_evictions(
    store: &dyn StoreBackend,
    table: &str,
    order_col: &str,
    exclude_pk: &str,
    max_rows: usize,
    actor: &str,
) -> Result<Vec<(Precondition, CommitOp)>, CosError> {
    let rows = table_query(
        store,
        table,
        TableQuery::new().order_by(OrderBy::asc(order_col)),
    )?;
    let mut candidates: Vec<(i64, String, u64)> = Vec::with_capacity(rows.len());
    for row in &rows {
        let pk = req_text(row, table, "pk")?;
        if pk == exclude_pk {
            continue;
        }
        let ts = req_i64(row, table, order_col)?;
        candidates.push((ts, pk, row.version.unwrap_or(0)));
    }
    if candidates.len() < max_rows {
        return Ok(Vec::new());
    }
    candidates.sort();
    let to_evict = candidates.len() + 1 - max_rows;
    Ok(candidates
        .into_iter()
        .take(to_evict)
        .map(|(_, pk, ver)| {
            (
                table_version_pre(table, &pk, ver),
                silent_delete_op(table, &pk, actor),
            )
        })
        .collect())
}

/// Reads currently `armed` `cos_timers` rows without issuing DDL (returns an
/// empty vector if `cos_timers` has not been created yet).
pub(crate) fn try_read_armed_timers(store: &dyn StoreBackend) -> Result<Vec<CosTimer>, CosError> {
    let spec = cos_timers_spec();
    let query = TableQuery::where_eq("status", TimerStatus::Armed.as_str())
        .order_by(OrderBy::asc("due_at_ms"));
    let Some(rows) = try_table_query(store, &spec, query)? else {
        return Ok(Vec::new());
    };
    let mut timers = Vec::with_capacity(rows.len());
    for row in &rows {
        timers.push(CosTimer::from_row(row)?);
    }
    timers.sort_by(|a, b| a.due_at_ms.cmp(&b.due_at_ms).then(a.timer_id.cmp(&b.timer_id)));
    Ok(timers)
}

/// Persisted `cos_budget_ledger` row tracking cumulative spend, standing-loop
/// burst/24h iteration windows, inactivity timestamp, and durable continuation
/// metadata (`RunRuntimeState`) alongside `cos.loop_run` (`silent: true`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CosBudgetLedgerRow {
    pub run_id: String,
    pub scope_id: String,
    pub provider_pkg: String,
    pub tokens_spent: i64,
    pub cost_micros_spent: i64,
    pub steps_spent: i64,
    pub agents_spent: i64,
    pub repairs_spent: i64,
    pub burst_iterations: u32,
    pub window_24h_start_ms: i64,
    pub window_24h_iterations: u32,
    pub last_activity_ms: i64,
    pub state_json: Value,
    pub updated_at_ms: i64,
    pub version: u64,
}

impl CosBudgetLedgerRow {
    pub(crate) fn fresh(
        run_id: &str,
        scope_id: &str,
        provider_pkg: &str,
        now_ms: i64,
        state_json: Value,
    ) -> Self {
        Self {
            run_id: run_id.to_string(),
            scope_id: scope_id.to_string(),
            provider_pkg: provider_pkg.to_string(),
            tokens_spent: 0,
            cost_micros_spent: 0,
            steps_spent: 0,
            agents_spent: 0,
            repairs_spent: 0,
            burst_iterations: 1,
            window_24h_start_ms: now_ms,
            window_24h_iterations: 1,
            last_activity_ms: now_ms,
            state_json,
            updated_at_ms: now_ms,
            version: 0,
        }
    }

    pub(crate) fn from_row(row: &RowData) -> Result<Self, CosError> {
        let burst_u64 = req_u64(row, TABLE_COS_BUDGET_LEDGER, "burst_iterations")?;
        let burst_iterations = u32::try_from(burst_u64).map_err(|_| {
            CosError::at(
                CosErrorCode::OutOfBounds,
                "cos_budget_ledger.burst_iterations",
                format!("burst_iterations {burst_u64} exceeds u32"),
            )
        })?;
        let win_u64 = req_u64(row, TABLE_COS_BUDGET_LEDGER, "window_24h_iterations")?;
        let window_24h_iterations = u32::try_from(win_u64).map_err(|_| {
            CosError::at(
                CosErrorCode::OutOfBounds,
                "cos_budget_ledger.window_24h_iterations",
                format!("window_24h_iterations {win_u64} exceeds u32"),
            )
        })?;
        Ok(Self {
            run_id: req_text(row, TABLE_COS_BUDGET_LEDGER, "run_id")?,
            scope_id: req_text(row, TABLE_COS_BUDGET_LEDGER, "scope_id")?,
            provider_pkg: req_text(row, TABLE_COS_BUDGET_LEDGER, "provider_pkg")?,
            tokens_spent: req_i64(row, TABLE_COS_BUDGET_LEDGER, "tokens_spent")?,
            cost_micros_spent: req_i64(row, TABLE_COS_BUDGET_LEDGER, "cost_micros_spent")?,
            steps_spent: req_i64(row, TABLE_COS_BUDGET_LEDGER, "steps_spent")?,
            agents_spent: req_i64(row, TABLE_COS_BUDGET_LEDGER, "agents_spent")?,
            repairs_spent: req_i64(row, TABLE_COS_BUDGET_LEDGER, "repairs_spent")?,
            burst_iterations,
            window_24h_start_ms: req_i64(row, TABLE_COS_BUDGET_LEDGER, "window_24h_start_ms")?,
            window_24h_iterations,
            last_activity_ms: req_i64(row, TABLE_COS_BUDGET_LEDGER, "last_activity_ms")?,
            state_json: req_json(row, TABLE_COS_BUDGET_LEDGER, "state_json")?,
            updated_at_ms: req_i64(row, TABLE_COS_BUDGET_LEDGER, "updated_at_ms")?,
            version: row.version.unwrap_or(0),
        })
    }

    pub(crate) fn to_put_op(&self, actor: &str) -> Result<CommitOp, CosError> {
        let encoded = serde_json::to_string(&self.state_json).map_err(|err| {
            CosError::at(
                CosErrorCode::ParseError,
                "cos_budget_ledger.state_json",
                err.to_string(),
            )
        })?;
        let mut values = BTreeMap::new();
        values.insert("run_id".into(), SqlVal::Text(self.run_id.clone()));
        values.insert("scope_id".into(), SqlVal::Text(self.scope_id.clone()));
        values.insert(
            "provider_pkg".into(),
            SqlVal::Text(self.provider_pkg.clone()),
        );
        values.insert("tokens_spent".into(), SqlVal::Int(self.tokens_spent));
        values.insert(
            "cost_micros_spent".into(),
            SqlVal::Int(self.cost_micros_spent),
        );
        values.insert("steps_spent".into(), SqlVal::Int(self.steps_spent));
        values.insert("agents_spent".into(), SqlVal::Int(self.agents_spent));
        values.insert("repairs_spent".into(), SqlVal::Int(self.repairs_spent));
        values.insert(
            "burst_iterations".into(),
            SqlVal::Int(i64::from(self.burst_iterations)),
        );
        values.insert(
            "window_24h_start_ms".into(),
            SqlVal::Int(self.window_24h_start_ms),
        );
        values.insert(
            "window_24h_iterations".into(),
            SqlVal::Int(i64::from(self.window_24h_iterations)),
        );
        values.insert(
            "last_activity_ms".into(),
            SqlVal::Int(self.last_activity_ms),
        );
        values.insert("state_json".into(), SqlVal::Text(encoded));
        values.insert("updated_at_ms".into(), SqlVal::Int(self.updated_at_ms));
        Ok(CommitOp::TablePut {
            table: TABLE_COS_BUDGET_LEDGER.into(),
            pk: SqlVal::Text(self.run_id.clone()),
            values,
            actor: actor.into(),
            silent: true,
        })
    }
}

/// Reads a single `cos_budget_ledger` row without issuing DDL.
pub(crate) fn try_read_ledger_row(
    store: &dyn StoreBackend,
    run_id: &str,
) -> Result<Option<CosBudgetLedgerRow>, CosError> {
    let spec = cos_budget_ledger_spec();
    let query = TableQuery::where_eq("run_id", run_id).limit(1);
    let Some(rows) = try_table_query(store, &spec, query)? else {
        return Ok(None);
    };
    rows.first().map(CosBudgetLedgerRow::from_row).transpose()
}

/// Reads all `cos_timers` rows belonging to `run_id` without issuing DDL.
pub(crate) fn try_read_timers_for_run(
    store: &dyn StoreBackend,
    run_id: &str,
) -> Result<Vec<CosTimer>, CosError> {
    let spec = cos_timers_spec();
    let query = TableQuery::where_eq("run_id", run_id).order_by(OrderBy::asc("due_at_ms"));
    let Some(rows) = try_table_query(store, &spec, query)? else {
        return Ok(Vec::new());
    };
    let mut timers = Vec::with_capacity(rows.len());
    for row in &rows {
        timers.push(CosTimer::from_row(row)?);
    }
    timers.sort_by(|a, b| a.due_at_ms.cmp(&b.due_at_ms).then(a.timer_id.cmp(&b.timer_id)));
    Ok(timers)
}

/// Bounded, CAS-persisted one-shot timer store backed by `cos_timers`.
#[derive(Clone)]
pub struct CosTimerStore {
    store: Arc<dyn StoreBackend>,
    actor: String,
    max_rows: usize,
    max_cas_retries: usize,
}

impl CosTimerStore {
    pub fn new(store: Arc<dyn StoreBackend>, actor: impl Into<String>) -> Self {
        Self {
            store,
            actor: actor.into(),
            max_rows: DEFAULT_MAX_TIMER_ROWS,
            max_cas_retries: DEFAULT_CAS_RETRIES,
        }
    }

    pub fn with_max_rows(mut self, max_rows: usize) -> Result<Self, CosError> {
        if max_rows == 0 {
            return Err(CosError::at(
                CosErrorCode::OutOfBounds,
                "max_timer_rows",
                "max_timer_rows must be >= 1",
            ));
        }
        self.max_rows = max_rows;
        Ok(self)
    }

    pub fn ensure_table(&self) -> Result<(), CosError> {
        let spec = cos_timers_spec();
        spec.validate()
            .map_err(|msg| CosError::at(CosErrorCode::StoreError, TABLE_COS_TIMERS, msg))?;
        self.store
            .ensure_table_spec(&spec)
            .map_err(|msg| CosError::at(CosErrorCode::StoreError, TABLE_COS_TIMERS, msg))
    }

    fn commit_meta() -> CommitMeta {
        CommitMeta {
            provenance: Some(CommitProvenance::Request),
            ..CommitMeta::default()
        }
    }

    /// Idempotently arms (or re-arms) a one-shot timer via CAS.
    ///
    /// Prunes oldest terminal (`fired` / `cancelled`) rows when at capacity;
    /// fails closed with [`CosErrorCode::CapacityExceeded`] rather than
    /// evicting an active (`armed` / `paused`) timer.
    pub fn arm(&self, spec: &CosTimerSpec, now_ms: i64) -> Result<CosTimer, CosError> {
        spec.validate()?;
        let dedupe_key = spec.dedupe_key();
        for _ in 0..self.max_cas_retries {
            let existing = table_get(self.store.as_ref(), TABLE_COS_TIMERS, &spec.timer_id)?
                .map(|r| CosTimer::from_row(&r))
                .transpose()?;
            if let Some(ref cur) = existing {
                if cur.status == TimerStatus::Armed
                    && cur.scope_id == spec.scope_id
                    && cur.provider_pkg == spec.provider_pkg
                    && cur.run_id == spec.run_id
                    && cur.epoch == spec.epoch
                    && cur.step_seq == spec.step_seq
                    && cur.kind == spec.kind
                    && cur.due_at_ms == spec.due_at_ms
                    && cur.pause_reason.is_none()
                {
                    return Ok(cur.clone());
                }
            }
            let expected = existing.as_ref().map_or(0, |r| r.version);
            let mut pre = vec![table_version_pre(TABLE_COS_TIMERS, &spec.timer_id, expected)];
            let mut ops = Vec::new();
            if existing.is_none() {
                let rows = table_query(
                    self.store.as_ref(),
                    TABLE_COS_TIMERS,
                    TableQuery::new().order_by(OrderBy::asc("updated_at_ms")),
                )?;
                if rows.len() >= self.max_rows {
                    let needed = rows.len() + 1 - self.max_rows;
                    let mut terminal: Vec<(i64, String, u64)> = Vec::new();
                    for row in &rows {
                        let t = CosTimer::from_row(row)?;
                        if t.timer_id != spec.timer_id && t.status.is_terminal() {
                            terminal.push((t.updated_at_ms, t.timer_id, t.version));
                        }
                    }
                    terminal.sort();
                    if terminal.len() < needed {
                        return Err(CosError::at(
                            CosErrorCode::CapacityExceeded,
                            TABLE_COS_TIMERS,
                            format!(
                                "cos_timers reached active capacity {} (cannot arm '{}')",
                                self.max_rows, spec.timer_id
                            ),
                        ));
                    }
                    for (_, pk, ver) in terminal.into_iter().take(needed) {
                        pre.push(table_version_pre(TABLE_COS_TIMERS, &pk, ver));
                        ops.push(silent_delete_op(TABLE_COS_TIMERS, &pk, &self.actor));
                    }
                }
            }
            let mut next = CosTimer {
                timer_id: spec.timer_id.clone(),
                scope_id: spec.scope_id.clone(),
                provider_pkg: spec.provider_pkg.clone(),
                run_id: spec.run_id.clone(),
                epoch: spec.epoch,
                step_seq: spec.step_seq,
                kind: spec.kind,
                status: TimerStatus::Armed,
                due_at_ms: spec.due_at_ms,
                pause_reason: None,
                dedupe_key: dedupe_key.clone(),
                updated_at_ms: now_ms,
                version: expected + 1,
            };
            ops.push(next.to_put_op(&self.actor)?);
            match self
                .store
                .commit_with_meta(&self.actor, &pre, &ops, &Self::commit_meta())
            {
                Ok(res) => {
                    if let Some(v) = res
                        .table_rows
                        .iter()
                        .find(|r| {
                            r.table == TABLE_COS_TIMERS
                                && r.row.columns.get("timer_id")
                                    == Some(&SqlVal::Text(spec.timer_id.clone()))
                        })
                        .and_then(|r| r.row.version)
                    {
                        next.version = v;
                    }
                    return Ok(next);
                }
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_TIMERS, err)),
            }
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_TIMERS,
            format!("exceeded CAS retries arming timer '{}'", spec.timer_id),
        ))
    }

    /// Claims up to `limit` due `armed` timers (`due_at_ms <= now_ms`),
    /// transitioning each atomically via CAS to `fired` (`silent: true`) and
    /// optionally emitting `cos.timer.due`. Timers won by a concurrent runner
    /// are skipped cleanly.
    pub fn claim_due(
        &self,
        now_ms: i64,
        limit: usize,
        emit_event: bool,
    ) -> Result<Vec<CosTimer>, CosError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let query = TableQuery::new()
            .filter(Filter::eq("status", TimerStatus::Armed.as_str()))
            .filter(Filter::lte("due_at_ms", now_ms))
            .order_by(OrderBy::asc("due_at_ms"))
            .limit(limit);
        let rows = table_query(self.store.as_ref(), TABLE_COS_TIMERS, query)?;
        let mut due = Vec::with_capacity(rows.len());
        for row in &rows {
            due.push(CosTimer::from_row(row)?);
        }
        due.sort_by(|a, b| a.due_at_ms.cmp(&b.due_at_ms).then(a.timer_id.cmp(&b.timer_id)));

        let mut claimed = Vec::new();
        for mut timer in due {
            let expected = timer.version;
            timer.status = TimerStatus::Fired;
            timer.updated_at_ms = now_ms;
            timer.version = expected + 1;
            let pre = [table_version_pre(TABLE_COS_TIMERS, &timer.timer_id, expected)];
            let mut ops = vec![timer.to_put_op(&self.actor)?];
            if emit_event {
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_TIMER_DUE.into(),
                    actor: self.actor.clone(),
                    target: format!("node:{}", timer.run_id),
                    payload: json!({
                        "timer_id": timer.timer_id,
                        "scope_id": timer.scope_id,
                        "provider_pkg": timer.provider_pkg,
                        "run_id": timer.run_id,
                        "epoch": timer.epoch,
                        "step_seq": timer.step_seq,
                        "kind": timer.kind.as_str(),
                        "dedupe_key": timer.dedupe_key,
                        "due_at_ms": timer.due_at_ms,
                        "trust_class": TrustClass::TrustedSystem,
                    }),
                });
            }
            match self
                .store
                .commit_with_meta(&self.actor, &pre, &ops, &Self::commit_meta())
            {
                Ok(_) => claimed.push(timer),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_TIMERS, err)),
            }
        }
        Ok(claimed)
    }

    /// Cancels an `armed` or `paused` timer via CAS (`false` if absent or already terminal).
    pub fn cancel(&self, timer_id: &str, now_ms: i64) -> Result<bool, CosError> {
        for _ in 0..self.max_cas_retries {
            let Some(row) = table_get(self.store.as_ref(), TABLE_COS_TIMERS, timer_id)? else {
                return Ok(false);
            };
            let mut timer = CosTimer::from_row(&row)?;
            if timer.status.is_terminal() {
                return Ok(false);
            }
            let expected = timer.version;
            timer.status = TimerStatus::Cancelled;
            timer.updated_at_ms = now_ms;
            let pre = [table_version_pre(TABLE_COS_TIMERS, timer_id, expected)];
            let ops = [timer.to_put_op(&self.actor)?];
            match self
                .store
                .commit_with_meta(&self.actor, &pre, &ops, &Self::commit_meta())
            {
                Ok(_) => return Ok(true),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_TIMERS, err)),
            }
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_TIMERS,
            format!("exceeded CAS retries cancelling timer '{timer_id}'"),
        ))
    }

    /// Atomically pauses all `armed` timers matching `scope_id` (0-DDL if table absent).
    pub fn pause_for_scope(
        &self,
        scope_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<usize, CosError> {
        self.pause_matching(|t| t.scope_id == scope_id, reason, now_ms)
    }

    /// Atomically pauses all `armed` timers matching `provider_pkg` (0-DDL if table absent).
    pub fn pause_for_provider(
        &self,
        provider_pkg: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<usize, CosError> {
        self.pause_matching(|t| t.provider_pkg == provider_pkg, reason, now_ms)
    }

    fn pause_matching<F>(&self, pred: F, reason: &str, now_ms: i64) -> Result<usize, CosError>
    where
        F: Fn(&CosTimer) -> bool,
    {
        for _ in 0..self.max_cas_retries {
            let armed = try_read_armed_timers(self.store.as_ref())?;
            let mut pre = Vec::new();
            let mut ops = Vec::new();
            for mut timer in armed.into_iter().filter(&pred) {
                pre.push(table_version_pre(
                    TABLE_COS_TIMERS,
                    &timer.timer_id,
                    timer.version,
                ));
                timer.status = TimerStatus::Paused;
                timer.pause_reason = Some(reason.to_string());
                timer.updated_at_ms = now_ms;
                ops.push(timer.to_put_op(&self.actor)?);
            }
            if ops.is_empty() {
                return Ok(0);
            }
            let count = ops.len();
            match self
                .store
                .commit_with_meta(&self.actor, &pre, &ops, &Self::commit_meta())
            {
                Ok(_) => return Ok(count),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_TIMERS, err)),
            }
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_TIMERS,
            "exceeded CAS retries pausing timers",
        ))
    }

    /// Resumes `paused` timers for `scope_id` (optionally scoped to `provider_pkg`)
    /// with single-catchup coalescing: multiple overdue timers for the same
    /// `run_id` collapse to at most one `armed` timer due at `now_ms` (the
    /// newest `(epoch, step_seq)`), cancelling older overdue duplicates.
    pub fn resume_single_catchup(
        &self,
        scope_id: &str,
        provider_pkg: Option<&str>,
        now_ms: i64,
    ) -> Result<usize, CosError> {
        let spec = cos_timers_spec();
        for _ in 0..self.max_cas_retries {
            let query = TableQuery::new()
                .filter(Filter::eq("scope_id", scope_id))
                .filter(Filter::eq("status", TimerStatus::Paused.as_str()));
            let Some(rows) = try_table_query(self.store.as_ref(), &spec, query)? else {
                return Ok(0);
            };
            let mut paused = Vec::new();
            for row in &rows {
                let t = CosTimer::from_row(row)?;
                if provider_pkg.is_none_or(|p| t.provider_pkg == p) {
                    paused.push(t);
                }
            }
            if paused.is_empty() {
                return Ok(0);
            }
            // Prefer highest (epoch, step_seq, due_at_ms) when collapsing overdue timers.
            paused.sort_by(|a, b| {
                b.epoch
                    .cmp(&a.epoch)
                    .then(b.step_seq.cmp(&a.step_seq))
                    .then(b.due_at_ms.cmp(&a.due_at_ms))
                    .then(a.timer_id.cmp(&b.timer_id))
            });
            let mut kept_overdue_runs = BTreeSet::new();
            let mut pre = Vec::with_capacity(paused.len());
            let mut ops = Vec::with_capacity(paused.len());
            let mut resumed = 0usize;
            for mut timer in paused {
                pre.push(table_version_pre(
                    TABLE_COS_TIMERS,
                    &timer.timer_id,
                    timer.version,
                ));
                if timer.due_at_ms <= now_ms {
                    if kept_overdue_runs.insert(timer.run_id.clone()) {
                        timer.status = TimerStatus::Armed;
                        timer.due_at_ms = now_ms;
                        timer.pause_reason = None;
                        resumed += 1;
                    } else {
                        timer.status = TimerStatus::Cancelled;
                        timer.pause_reason = Some("catchup_coalesced".into());
                    }
                } else {
                    timer.status = TimerStatus::Armed;
                    timer.pause_reason = None;
                    resumed += 1;
                }
                timer.updated_at_ms = now_ms;
                ops.push(timer.to_put_op(&self.actor)?);
            }
            match self
                .store
                .commit_with_meta(&self.actor, &pre, &ops, &Self::commit_meta())
            {
                Ok(_) => return Ok(resumed),
                Err(CommitError::PreconditionFailed(_)) => continue,
                Err(err) => return Err(map_commit_err(TABLE_COS_TIMERS, err)),
            }
        }
        Err(CosError::at(
            CosErrorCode::CasConflict,
            TABLE_COS_TIMERS,
            "exceeded CAS retries resuming timers",
        ))
    }

    /// Reads a single timer row by ID.
    pub fn get(&self, timer_id: &str) -> Result<Option<CosTimer>, CosError> {
        table_get(self.store.as_ref(), TABLE_COS_TIMERS, timer_id)?
            .map(|r| CosTimer::from_row(&r))
            .transpose()
    }
}

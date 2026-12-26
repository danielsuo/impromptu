//! Bounded SQLite WAL `agent_traces` store (`traces.db`) and [`TapeTrajectory`] observer.

use crate::non_empty;
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::{lock_or_recover, Context, Func, Output};
use impromptu_turn::{
    overlay_state_keys,
    ContextTurnExt,
    InputTurnExt,
    TurnState as State,
    ToolResult,
};
use impromptu_store::{
    ensure_sqlite_parent_dir, is_remote_store_target, resolve_store_sidecar_path,
    retry_sqlite_busy, sq, sqlite_wal_init_sql,
};
use rusqlite::{params, types::Value as Sv, Connection, TransactionBehavior::Immediate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::{sync::Mutex as AsyncMutex, time::Instant};
use tokio_util::sync::CancellationToken;

pub const MAX_TRACES_PER_AGENT: usize = 2000;
pub const MAX_SUMMARY_TRACES_PER_AGENT: usize = 20_000;
pub const MAX_TRACE_PREVIEW_BYTES: usize = 2048;

/// Resolves the sibling `traces.db` path adjacent to a local Store file path,
/// or a credential-free hashed sidecar path under the state directory for remote
/// store URIs (never treating `scheme://user:pw@...` as a relative directory).
pub fn traces_db_path_for_store(store_path: &Path) -> PathBuf {
    resolve_store_sidecar_path(store_path, "traces.db")
}

const MAX_TELEMETRY_FIELD_PREVIEW_BYTES: usize = 256;
const SUMMARY_KINDS_SQL: &str =
    "('step.done', 'model.error', 'turn.done', 'turn.preempted', 'turn.start', 'skills.usage', 'compaction.done')";
const TELEMETRY_TRIGGER_KEYS: [&str; 9] = [
    "usage",
    "tokens_in",
    "tokens_cached",
    "tokens_out",
    "tokens_thought",
    "model",
    "ms",
    "ttft_ms",
    "stop_reason",
];
const TELEMETRY_PRESERVE_KEYS: [&str; 30] = [
    "turn",
    "step",
    "steps",
    "status",
    "code",
    "usage",
    "tokens_in",
    "tokens_cached",
    "tokens_cache_write_5m",
    "tokens_cache_write_1h",
    "tokens_cache_write_other",
    "tokens_out",
    "tokens_thought",
    "cost_usd",
    "cost_source",
    "model",
    "provider",
    "endpoint",
    "ms",
    "ttft_ms",
    "stop_reason",
    "finish_reason",
    "finishReason",
    "truncated",
    "ui_renderer",
    "trace_id",
    "session_id",
    "dedup_key",
    "provider_request_id",
    "requests_429_tracked",
];
const TELEMETRY_VERBOSE_KEYS: [&str; 5] = ["text", "thought", "signature", "calls", "reply"];

const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
const EVENTS: &str = "turn.start,step.start,model.thought,model.chunk,step.done,tool.call,tool.done,turn.done,compaction.done,app.shutdown";
const SCHEMA_SQL: &str = "CREATE TABLE IF NOT EXISTS agent_traces (seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL, turn INTEGER NOT NULL, step INTEGER NOT NULL, kind TEXT NOT NULL, payload TEXT NOT NULL, created_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS idx_agent_traces_agent_seq ON agent_traces(agent_id, seq); CREATE TABLE IF NOT EXISTS skill_usage (seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL, turn INTEGER NOT NULL, skill_name TEXT NOT NULL, origin TEXT NOT NULL DEFAULT '', source TEXT NOT NULL DEFAULT '', path TEXT, via TEXT, mode TEXT NOT NULL DEFAULT 'injected', trigger TEXT NOT NULL DEFAULT '', matched TEXT, created_at INTEGER NOT NULL); CREATE INDEX IF NOT EXISTS idx_skill_usage_agent_turn ON skill_usage(agent_id, turn, seq); CREATE INDEX IF NOT EXISTS idx_skill_usage_skill_agent ON skill_usage(skill_name, agent_id, seq);";

type Res<T> = Result<T, String>;
type Entry = (u64, u32, String, Value);
type Buf = (u64, u32, String, String, Instant);
type Coord = (TraceDb, AsyncMutex<(Option<Buf>, u64, bool, u32)>, CancellationToken);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TraceEntry {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub step: u32,
    pub kind: String,
    pub payload: Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillUsageItem {
    pub skill_name: String,
    pub origin: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub mode: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageRecord {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub skill_name: String,
    pub origin: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub mode: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageSummary {
    pub skill_name: String,
    pub uses: u64,
    pub agents: Vec<String>,
    pub origins: Vec<String>,
    pub triggers: Vec<String>,
    pub last_turn: u64,
    pub last_used_at: i64,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractedSkillsState {
    pub items: Vec<SkillUsageItem>,
    pub loaded_count: usize,
    pub advertised_count: usize,
    pub origin_counts: BTreeMap<String, usize>,
}

pub(crate) fn extract_skills_usage_from_state(val: &Value) -> ExtractedSkillsState {
    let loaded_count = val["loaded_count"].as_u64().unwrap_or(0) as usize;
    let advertised_count = val["invocable"].as_array().map_or(0, Vec::len);
    let mut origin_counts = BTreeMap::new();
    if let Some(obj) = val["origin_counts"].as_object() {
        for (k, v) in obj {
            if let Some(n) = v.as_u64() {
                origin_counts.insert(k.clone(), n as usize);
            }
        }
    }
    let mut items = Vec::new();
    if let Some(arr) = val["turn_usage"].as_array() {
        for u in arr {
            let Some(name) = u["name"].as_str().and_then(non_empty) else { continue };
            items.push(SkillUsageItem {
                skill_name: name.into(),
                origin: u["origin"].as_str().unwrap_or("").into(),
                source: u["source"].as_str().unwrap_or("").into(),
                path: u["path"].as_str().and_then(non_empty).map(Into::into),
                via: u["via"].as_str().and_then(non_empty).map(Into::into),
                mode: u["mode"].as_str().and_then(non_empty).unwrap_or("injected").into(),
                trigger: u["trigger"].as_str().unwrap_or("").into(),
                matched: u["matched"].as_str().and_then(non_empty).map(Into::into),
            });
        }
    } else if let Some(arr) = val["injected_skills"].as_array() {
        let avail = val["available"].as_array();
        for n in arr.iter().filter_map(Value::as_str).filter_map(non_empty) {
            let meta = avail.and_then(|v| v.iter().find(|e| e["name"].as_str() == Some(n)));
            items.push(SkillUsageItem {
                skill_name: n.into(),
                origin: String::new(),
                source: meta.and_then(|m| m["source"].as_str()).unwrap_or("").into(),
                path: meta.and_then(|m| m["path"].as_str()).and_then(non_empty).map(Into::into),
                via: None,
                mode: "injected".into(),
                trigger: "turn_match".into(),
                matched: None,
            });
        }
    }
    ExtractedSkillsState { items, loaded_count, advertised_count, origin_counts }
}

pub fn truncate_utf8_bytes(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.into(), false);
    }
    let end = (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    (s[..end].into(), true)
}

fn req_field<'a>(field: &str, raw: &'a str) -> Res<&'a str> {
    non_empty(raw).ok_or_else(|| format!("{field} must not be empty"))
}

#[derive(Clone)]
pub struct TraceDb {
    conn: Arc<Mutex<Connection>>,
}

impl TraceDb {
    fn init(path: Option<&Path>) -> Res<Self> {
        ensure_sqlite_parent_dir(path)?;
        let conn =
            path.map_or_else(Connection::open_in_memory, Connection::open).map_err(sq("open"))?;
        let sql = sqlite_wal_init_sql(path.is_some(), SCHEMA_SQL);
        retry_sqlite_busy(|| conn.execute_batch(&sql).map_err(sq("schema init")))?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)) })
    }
    pub fn open(p: impl AsRef<Path>) -> Res<Self> {
        Self::init(Some(p.as_ref()))
    }
    /// Opens an existing `traces.db` strictly read-only (`SQLITE_OPEN_READ_ONLY`), returning
    /// `Ok(None)` if the file does not exist so callers never create or mutate `traces.db`.
    pub fn open_readonly(p: impl AsRef<Path>) -> Res<Option<Self>> {
        let path = p.as_ref();
        if is_remote_store_target(&path.to_string_lossy()) || !path.is_file() {
            return Ok(None);
        }
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags).map_err(sq("open_readonly"))?;
        let _ = conn.busy_timeout(Duration::from_millis(250));
        Ok(Some(Self { conn: Arc::new(Mutex::new(conn)) }))
    }
    pub fn open_in_memory() -> Res<Self> {
        Self::init(None)
    }
    fn with_conn<T>(&self, mut f: impl FnMut(&mut Connection) -> Res<T>) -> Res<T> {
        retry_sqlite_busy(|| f(&mut lock_or_recover(&self.conn)))
    }
    pub fn append(&self, id: &str, turn: u64, step: u32, k: &str, pl: Value) -> Res<TraceEntry> {
        let (id, kind) = (req_field("agent_id", id)?, req_field("trace kind", k)?);
        let pl = redact_json(&pl);
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let (created_at, enc) = (i64::try_from(ts).unwrap_or(i64::MAX), pl.to_string());
        let seq = self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(Immediate).map_err(sq("tx"))?;
            tx.execute(
                "INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, turn as i64, step as i64, kind, &enc, created_at],
            ).map_err(sq("append"))?;
            let seq = tx.last_insert_rowid();
            if matches!(kind, "turn.done" | "turn.preempted") {
                let prune_noisy = format!(
                    "DELETE FROM agent_traces WHERE agent_id = ?1 AND kind NOT IN {SUMMARY_KINDS_SQL} AND seq <= COALESCE((SELECT seq FROM agent_traces WHERE agent_id = ?1 AND kind NOT IN {SUMMARY_KINDS_SQL} ORDER BY seq DESC LIMIT 1 OFFSET ?2), 0)"
                );
                tx.execute(&prune_noisy, params![id, MAX_TRACES_PER_AGENT as i64])
                    .map_err(sq("prune"))?;
                let prune_summary = format!(
                    "DELETE FROM agent_traces WHERE agent_id = ?1 AND kind IN {SUMMARY_KINDS_SQL} AND seq <= COALESCE((SELECT seq FROM agent_traces WHERE agent_id = ?1 AND kind IN {SUMMARY_KINDS_SQL} ORDER BY seq DESC LIMIT 1 OFFSET ?2), 0)"
                );
                tx.execute(&prune_summary, params![id, MAX_SUMMARY_TRACES_PER_AGENT as i64])
                    .map_err(sq("prune_summary"))?;
            }
            tx.commit().map_err(sq("commit"))?;
            Ok(seq)
        })?;
        let (agent_id, kind) = (id.into(), kind.into());
        Ok(TraceEntry { seq, agent_id, turn, step, kind, payload: pl, created_at })
    }
    fn query_sql(&self, sql: &str, args: &[Sv]) -> Res<Vec<TraceEntry>> {
        self.with_conn(|conn| {
            let mut st = conn.prepare_cached(sql).map_err(sq("trace"))?;
            let rows = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    let (raw, t, s): (String, i64, i64) = (r.get(5)?, r.get(2)?, r.get(3)?);
                    let (turn, step) = (t.max(0) as u64, s.max(0) as u32);
                    let payload = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
                    let (seq, agent_id, kind, created_at) =
                        (r.get(0)?, r.get(1)?, r.get(4)?, r.get(6)?);
                    Ok(TraceEntry { seq, agent_id, turn, step, kind, payload, created_at })
                })
                .map_err(sq("trace"))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(sq("trace"))
        })
    }
    pub fn latest_seq(&self) -> Res<i64> {
        self.with_conn(|conn| {
            conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM agent_traces", [], |r| r.get(0))
                .map_err(sq("latest_seq"))
        })
    }
    pub fn since_seq(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Res<Vec<TraceEntry>> {
        let (min, lim) = (Sv::Integer(after_seq.max(0)), Sv::Integer(limit.min(5000) as i64));
        if let Some(id) = agent_id {
            let id = req_field("agent_id", id)?;
            self.query_sql(
                "SELECT seq, agent_id, turn, step, kind, payload, created_at FROM agent_traces WHERE agent_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
                &[Sv::Text(id.into()), min, lim],
            )
        } else {
            self.query_sql(
                "SELECT seq, agent_id, turn, step, kind, payload, created_at FROM agent_traces WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
                &[min, lim],
            )
        }
    }
    pub fn since(&self, id: &str, seq: i64, n: usize) -> Res<Vec<TraceEntry>> {
        self.since_seq(seq, Some(id), n)
    }
    pub fn tail(&self, id: &str, n: usize) -> Res<Vec<TraceEntry>> {
        let id = req_field("agent_id", id)?;
        let mut r = self.query_sql(
            "SELECT seq, agent_id, turn, step, kind, payload, created_at FROM agent_traces WHERE agent_id = ?1 ORDER BY seq DESC LIMIT ?2",
            &[Sv::Text(id.into()), Sv::Integer(n.min(5000) as i64)],
        )?;
        r.reverse();
        Ok(r)
    }
    pub fn tail_all(&self, n: usize) -> Res<Vec<TraceEntry>> {
        let mut r = self.query_sql(
            "SELECT seq, agent_id, turn, step, kind, payload, created_at FROM agent_traces ORDER BY seq DESC LIMIT ?1",
            &[Sv::Integer(n.min(5000) as i64)],
        )?;
        r.reverse();
        Ok(r)
    }
    /// Queries only trace kinds relevant to skill-read telemetry (`turn.start`, `skills.usage`,
    /// `tool.call`, `tool.done`) so streaming `model.thought`/`model.chunk` rows do not crowd out
    /// explicit `read_file` opens within `limit`.
    pub(crate) fn skill_telemetry_traces(
        &self,
        after_seq: i64,
        agent_id: Option<&str>,
        limit: usize,
    ) -> Res<Vec<TraceEntry>> {
        let mut conds =
            vec!["kind IN ('turn.start', 'skills.usage', 'tool.call', 'tool.done')".to_string()];
        let mut args: Vec<Sv> = Vec::new();
        if let Some(id) = agent_id {
            let id = req_field("agent_id", id)?;
            args.push(Sv::Text(id.into()));
            conds.push(format!("agent_id = ?{}", args.len()));
        }
        let ascending = after_seq > 0;
        if ascending {
            args.push(Sv::Integer(after_seq));
            conds.push(format!("seq > ?{}", args.len()));
        }
        args.push(Sv::Integer(limit.clamp(1, 5000) as i64));
        let order = if ascending { "ASC" } else { "DESC" };
        let sql = format!(
            "SELECT seq, agent_id, turn, step, kind, payload, created_at FROM agent_traces WHERE {} ORDER BY seq {order} LIMIT ?{}",
            conds.join(" AND "),
            args.len()
        );
        let mut rows = self.query_sql(&sql, &args)?;
        if !ascending {
            rows.reverse();
        }
        Ok(rows)
    }
    pub fn record_skill_usage(
        &self,
        id: &str,
        turn: u64,
        items: &[SkillUsageItem],
    ) -> Res<Vec<SkillUsageRecord>> {
        let id = req_field("agent_id", id)?;
        if items.is_empty() {
            return Ok(vec![]);
        }
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let created_at = i64::try_from(ts).unwrap_or(i64::MAX);
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(Immediate).map_err(sq("skill_usage tx"))?;
            let mut out = Vec::with_capacity(items.len());
            {
                let mut st = tx
                    .prepare_cached(
                        "INSERT INTO skill_usage (agent_id, turn, skill_name, origin, source, path, via, mode, trigger, matched, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    )
                    .map_err(sq("skill_usage insert"))?;
                for it in items {
                    let Some(name) = non_empty(&it.skill_name) else { continue };
                    let mode = non_empty(&it.mode).unwrap_or("injected");
                    let origin = redact_secrets(&it.origin);
                    let source = redact_secrets(&it.source);
                    let path = it.path.as_deref().map(redact_secrets);
                    let via = it.via.as_deref().map(redact_secrets);
                    let trigger = redact_secrets(&it.trigger);
                    let matched = it.matched.as_deref().map(redact_secrets);
                    st.execute(params![
                        id,
                        turn as i64,
                        name,
                        &origin,
                        &source,
                        path.as_deref(),
                        via.as_deref(),
                        mode,
                        &trigger,
                        matched.as_deref(),
                        created_at,
                    ])
                    .map_err(sq("skill_usage insert"))?;
                    out.push(SkillUsageRecord {
                        seq: tx.last_insert_rowid(),
                        agent_id: id.into(),
                        turn,
                        skill_name: name.into(),
                        origin,
                        source,
                        path,
                        via,
                        mode: mode.into(),
                        trigger,
                        matched,
                        created_at,
                    });
                }
            }
            tx.commit().map_err(sq("skill_usage commit"))?;
            Ok(out)
        })
    }
    pub fn skill_usage(
        &self,
        agent_id: Option<&str>,
        skill_name: Option<&str>,
        turn: Option<u64>,
        limit: usize,
    ) -> Res<Vec<SkillUsageRecord>> {
        let mut conds = Vec::new();
        let mut args: Vec<Sv> = Vec::new();
        if let Some(a) = agent_id.and_then(non_empty) {
            args.push(Sv::Text(a.into()));
            conds.push(format!("agent_id = ?{}", args.len()));
        }
        if let Some(s) = skill_name.and_then(non_empty) {
            args.push(Sv::Text(s.into()));
            conds.push(format!("skill_name = ?{}", args.len()));
        }
        if let Some(t) = turn {
            args.push(Sv::Integer(t as i64));
            conds.push(format!("turn = ?{}", args.len()));
        }
        args.push(Sv::Integer(limit.clamp(1, 5000) as i64));
        let where_sql = if conds.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conds.join(" AND "))
        };
        let sql = format!(
            "SELECT seq, agent_id, turn, skill_name, origin, source, path, via, mode, trigger, matched, created_at FROM skill_usage{where_sql} ORDER BY seq DESC LIMIT ?{}",
            args.len()
        );
        self.with_conn(|conn| {
            let mut st = conn.prepare_cached(&sql).map_err(sq("skill_usage query"))?;
            let rows = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    Ok(SkillUsageRecord {
                        seq: r.get(0)?,
                        agent_id: r.get(1)?,
                        turn: r.get::<_, i64>(2)?.max(0) as u64,
                        skill_name: r.get(3)?,
                        origin: r.get(4)?,
                        source: r.get(5)?,
                        path: r.get(6)?,
                        via: r.get(7)?,
                        mode: r.get(8)?,
                        trigger: r.get(9)?,
                        matched: r.get(10)?,
                        created_at: r.get(11)?,
                    })
                })
                .map_err(sq("skill_usage query"))?;
            rows.collect::<Result<Vec<_>, _>>().map_err(sq("skill_usage query"))
        })
    }
    pub fn skill_usage_summary(
        &self,
        agent_id: Option<&str>,
        skill_name: Option<&str>,
        limit: usize,
    ) -> Res<Vec<SkillUsageSummary>> {
        let mut conds = Vec::new();
        let mut args: Vec<Sv> = Vec::new();
        if let Some(a) = agent_id.and_then(non_empty) {
            args.push(Sv::Text(a.into()));
            conds.push(format!("agent_id = ?{}", args.len()));
        }
        if let Some(s) = skill_name.and_then(non_empty) {
            args.push(Sv::Text(s.into()));
            conds.push(format!("skill_name = ?{}", args.len()));
        }
        let where_sql = if conds.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conds.join(" AND "))
        };
        let sql = format!(
            "SELECT skill_name, agent_id, origin, trigger, turn, created_at FROM skill_usage{where_sql} ORDER BY seq ASC"
        );
        #[derive(Default)]
        struct Acc {
            uses: u64,
            agents: BTreeSet<String>,
            origins: BTreeSet<String>,
            triggers: BTreeSet<String>,
            last_turn: u64,
            last_used_at: i64,
        }
        let mut by: BTreeMap<String, Acc> = BTreeMap::new();
        self.with_conn(|conn| {
            let mut st = conn.prepare_cached(&sql).map_err(sq("skill_usage summary"))?;
            let rows = st
                .query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?.max(0) as u64,
                        r.get::<_, i64>(5)?,
                    ))
                })
                .map_err(sq("skill_usage summary"))?;
            for row in rows {
                let (name, agent, origin, trigger, turn, created_at) =
                    row.map_err(sq("skill_usage summary"))?;
                let e = by.entry(name).or_default();
                e.uses += 1;
                e.agents.insert(agent);
                if !origin.is_empty() {
                    e.origins.insert(origin);
                }
                if !trigger.is_empty() {
                    e.triggers.insert(trigger);
                }
                e.last_turn = e.last_turn.max(turn);
                e.last_used_at = e.last_used_at.max(created_at);
            }
            Ok(())
        })?;
        let mut out: Vec<_> = by
            .into_iter()
            .map(|(skill_name, e)| SkillUsageSummary {
                skill_name,
                uses: e.uses,
                agents: e.agents.into_iter().collect(),
                origins: e.origins.into_iter().collect(),
                triggers: e.triggers.into_iter().collect(),
                last_turn: e.last_turn,
                last_used_at: e.last_used_at,
            })
            .collect();
        out.sort_by(|a, b| {
            b.uses
                .cmp(&a.uses)
                .then_with(|| b.last_used_at.cmp(&a.last_used_at))
                .then_with(|| a.skill_name.cmp(&b.skill_name))
        });
        out.truncate(limit.clamp(1, 5000));
        Ok(out)
    }
}

pub fn format_skill_usage(records: &[SkillUsageRecord], summary: &[SkillUsageSummary]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "skills used: {} unique, {} events", summary.len(), records.len());
    for s in summary {
        let orig = if s.origins.is_empty() { "-".into() } else { s.origins.join(",") };
        let trig = if s.triggers.is_empty() { "-".into() } else { s.triggers.join(",") };
        let _ = writeln!(
            out,
            "  {:<24} uses={:<4} origins=[{}] triggers=[{}] agents={:?} last_turn={}",
            s.skill_name, s.uses, orig, trig, s.agents, s.last_turn
        );
    }
    if !records.is_empty() {
        let _ = writeln!(out, "recent events:");
        for r in records {
            let orig = if r.origin.is_empty() { "-" } else { r.origin.as_str() };
            let trig = if r.trigger.is_empty() { "-" } else { r.trigger.as_str() };
            let via = r.via.as_deref().or(r.path.as_deref()).unwrap_or(&r.source);
            let _ = writeln!(
                out,
                "  #{:<4} agent={} turn={} skill={} mode={} origin={} trigger={} via={}",
                r.seq, r.agent_id, r.turn, r.skill_name, r.mode, orig, trig, via
            );
        }
    }
    out
}

fn compact_skills_usage_payload(ex: &ExtractedSkillsState) -> Value {
    let mk = |full: bool, cap: usize| {
        let skills: Vec<Value> = ex
            .items
            .iter()
            .take(cap)
            .map(|it| {
                let mut m = serde_json::Map::new();
                m.insert("name".into(), json!(it.skill_name));
                if !it.origin.is_empty() {
                    m.insert("origin".into(), json!(it.origin));
                }
                m.insert("mode".into(), json!(it.mode));
                if !it.trigger.is_empty() {
                    m.insert("trigger".into(), json!(it.trigger));
                }
                if full {
                    if let Some(v) = &it.matched {
                        m.insert("matched".into(), json!(v));
                    }
                    if let Some(v) = &it.via {
                        m.insert("via".into(), json!(v));
                    } else if !it.source.is_empty() {
                        m.insert("source".into(), json!(it.source));
                    }
                }
                Value::Object(m)
            })
            .collect();
        let mut obj = json!({
            "skills": skills,
            "injected_count": ex.items.len(),
            "loaded_count": ex.loaded_count,
            "advertised_count": ex.advertised_count,
            "origin_counts": ex.origin_counts,
        });
        if cap < ex.items.len() {
            obj["truncated"] = json!(true);
        }
        obj
    };
    let v = mk(true, ex.items.len());
    if v.to_string().len() <= MAX_TRACE_PREVIEW_BYTES {
        return v;
    }
    for cap in [ex.items.len(), 16, 8, 4, 1] {
        let v = mk(false, cap);
        if v.to_string().len() <= MAX_TRACE_PREVIEW_BYTES || cap == 1 {
            return v;
        }
    }
    v
}

fn trunc_val_max(val: &Value, max: usize) -> Option<Value> {
    let raw = val.as_str().map(str::to_owned).unwrap_or_else(|| val.to_string());
    (raw.len() > max).then(|| json!(truncate_utf8_bytes(&raw, max).0))
}

fn trunc_val(val: &Value) -> Option<Value> {
    trunc_val_max(val, MAX_TRACE_PREVIEW_BYTES)
}

fn has_telemetry_keys(obj: &Value) -> bool {
    obj.as_object().is_some_and(|m| {
        TELEMETRY_TRIGGER_KEYS.iter().any(|k| m.contains_key(*k))
            || m.get("reply").is_some_and(|r| {
                r.as_object()
                    .is_some_and(|rm| TELEMETRY_TRIGGER_KEYS.iter().any(|k| rm.contains_key(*k)))
            })
    })
}

fn json_map_serialized_len(m: &serde_json::Map<String, Value>) -> usize {
    struct CountWriter(usize);
    impl std::io::Write for CountWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut w = CountWriter(0);
    let _ = serde_json::to_writer(&mut w, m);
    w.0
}

fn compact_telemetry_object(map: &mut serde_json::Map<String, Value>) {
    for key in ["user_input", "args", "output", "error", "final_text"] {
        if let Some(trimmed) = map.get(key).and_then(trunc_val) {
            map.insert(key.into(), trimmed);
            map.insert("truncated".into(), json!(true));
        }
    }
    if json_map_serialized_len(map) <= MAX_TRACE_PREVIEW_BYTES {
        return;
    }
    let has_top_reply_fields = ["tokens_in", "text", "thought", "calls", "usage", "ms"]
        .iter()
        .any(|k| map.contains_key(*k));
    if let Some(Value::Object(mut rmap)) = map.remove("reply") {
        if has_top_reply_fields {
            let dup_keys: Vec<String> =
                rmap.keys().filter(|k| map.contains_key(k.as_str())).cloned().collect();
            for k in dup_keys {
                rmap.remove(&k);
            }
        }
        if !rmap.is_empty() {
            compact_telemetry_object(&mut rmap);
            map.insert("reply".into(), Value::Object(rmap));
        }
        map.insert("truncated".into(), json!(true));
    }
    for key in TELEMETRY_VERBOSE_KEYS {
        if key == "reply" && map.get("reply").is_some_and(Value::is_object) {
            continue;
        }
        if json_map_serialized_len(map) <= MAX_TRACE_PREVIEW_BYTES {
            return;
        }
        if let Some(trimmed) =
            map.get(key).and_then(|v| trunc_val_max(v, MAX_TELEMETRY_FIELD_PREVIEW_BYTES))
        {
            map.insert(key.into(), trimmed);
            map.insert("truncated".into(), json!(true));
        }
    }
    if json_map_serialized_len(map) <= MAX_TRACE_PREVIEW_BYTES {
        return;
    }
    let extra_keys: Vec<String> = map
        .keys()
        .filter(|k| {
            !TELEMETRY_PRESERVE_KEYS.contains(&k.as_str())
                && !TELEMETRY_VERBOSE_KEYS.contains(&k.as_str())
                && !["user_input", "args", "output", "error", "final_text"].contains(&k.as_str())
        })
        .cloned()
        .collect();
    for key in extra_keys {
        if json_map_serialized_len(map) <= MAX_TRACE_PREVIEW_BYTES {
            break;
        }
        if let Some(trimmed) =
            map.get(&key).and_then(|v| trunc_val_max(v, MAX_TELEMETRY_FIELD_PREVIEW_BYTES))
        {
            map.insert(key, trimmed);
            map.insert("truncated".into(), json!(true));
        }
    }
}

fn format_payload(kind: &str, payload: &Value) -> Value {
    let mut obj = if kind == "tool.done" {
        ToolResult::deserialize(&payload["result"]).map_or_else(
            |_| redact_json(payload),
            |r| {
                let mut v = json!({
                    "id": r.id,
                    "name": r.name,
                    "ok": payload["ok"],
                    "ms": payload["ms"],
                    "output": r.output.as_deref().unwrap_or_else(String::as_str)
                });
                if let Some(ui) = payload.get("ui_renderer").and_then(Value::as_str) {
                    v["ui_renderer"] = json!(ui);
                }
                redact_json(&v)
            },
        )
    } else {
        redact_json(payload)
    };
    if obj.is_object() && (kind == "step.done" || has_telemetry_keys(&obj)) {
        if let Some(map) = obj.as_object_mut() {
            compact_telemetry_object(map);
        }
        return obj;
    }
    let mut matched = false;
    for key in ["user_input", "args", "output", "error", "final_text"] {
        if let Some(v) = obj.get(key) {
            matched = true;
            if let Some(trimmed) = trunc_val(v) {
                (obj[key], obj["truncated"]) = (trimmed, json!(true));
            }
        }
    }
    if matched {
        return obj;
    }
    trunc_val(&obj).map_or(obj, |val| json!({"value": val, "truncated": true}))
}

fn take_buf(st: &mut (Option<Buf>, u64, bool, u32)) -> Option<Entry> {
    let out =
        st.0.take()
            .filter(|b| !b.3.is_empty())
            .map(|(t, s, k, txt, _)| (t, s, k, json!({"text": txt})));
    if out.is_some() || st.2 {
        (st.1, st.2) = (st.1.wrapping_add(1), false);
    }
    out
}

async fn flush(
    db: &TraceDb,
    id: &str,
    entries: Vec<Entry>,
    skill_usage: Option<(u64, Vec<SkillUsageItem>)>,
) {
    if entries.is_empty() && skill_usage.is_none() {
        return;
    }
    let (db, id) = (db.clone(), id.to_owned());
    let _ = tokio::task::spawn_blocking(move || {
        for (t, s, k, p) in entries {
            let _ = db.append(&id, t, s, &k, p);
        }
        if let Some((turn, items)) = skill_usage {
            let _ = db.record_skill_usage(&id, turn, &items);
        }
    })
    .await;
}

async fn handle_event(
    coord: &Arc<Coord>,
    id: &str,
    kind: &str,
    turn: u64,
    payload: Value,
    app_st: &State,
) {
    let (mut guard, mut entries, mut skill_usage) = (coord.1.lock().await, Vec::new(), None);
    guard.3 = match kind {
        "turn.start" => 0,
        "step.start" => guard.3.saturating_add(1),
        _ => guard.3,
    };
    let step = guard.3;
    match kind {
        kind @ ("model.thought" | "model.chunk") => {
            let txt = payload["text"].as_str().unwrap_or("");
            if txt.is_empty() {
                return;
            }
            if guard.0.as_ref().is_some_and(|b| (b.0, b.1, &*b.2) != (turn, step, kind)) {
                entries.extend(take_buf(&mut guard));
            }
            let buf = guard.0.get_or_insert_with(|| {
                (turn, step, kind.into(), String::new(), Instant::now())
            });
            buf.3.push_str(txt);
            if buf.3.len() >= 512 || buf.4.elapsed() >= FLUSH_INTERVAL {
                entries.extend(take_buf(&mut guard));
            } else if !guard.2 {
                guard.2 = true;
                let (co, tok, ep, aid) =
                    (Arc::clone(coord), coord.2.child_token(), guard.1, id.to_owned());
                tokio::spawn(async move {
                    if tok.run_until_cancelled(tokio::time::sleep(FLUSH_INTERVAL)).await.is_some() {
                        let mut g = co.1.lock().await;
                        if g.1 == ep {
                            flush(&co.0, &aid, take_buf(&mut g).into_iter().collect(), None).await;
                        }
                    }
                });
            }
        }
        "app.shutdown" => {
            entries.extend(take_buf(&mut guard));
            coord.2.cancel();
        }
        kind => {
            entries.extend(take_buf(&mut guard));
            let okind = match kind {
                "step.done" if payload.get("error").and_then(Value::as_str).is_some() => {
                    "model.error"
                }
                "turn.done" if payload["status"] == "preempted" => "turn.preempted",
                k => k,
            };
            entries.push((turn, step, okind.into(), format_payload(okind, &payload)));
            if kind == "turn.start" {
                if let Some(sk_val) = app_st.plugin_state.get("skills") {
                    let ex = extract_skills_usage_from_state(sk_val);
                    if !ex.items.is_empty() {
                        entries.push((
                            turn,
                            step,
                            "skills.usage".into(),
                            compact_skills_usage_payload(&ex),
                        ));
                        skill_usage = Some((turn, ex.items));
                    }
                }
            }
        }
    }
    flush(&coord.0, id, entries, skill_usage).await;
}

#[derive(Clone)]
pub struct TrajectoryRecorder {
    coord: Arc<Coord>,
    agent_id: String,
}

impl TrajectoryRecorder {
    pub fn new(trace_db: TraceDb, agent_id: String, stop: CancellationToken) -> Self {
        let coord = Arc::new((trace_db, AsyncMutex::new((None, 0, false, 0)), stop));
        Self { coord, agent_id }
    }

    pub fn db(&self) -> &TraceDb {
        &self.coord.0
    }

    pub async fn handle(&self, kind: &str, turn: u64, payload: Value, app_st: &State) {
        handle_event(&self.coord, &self.agent_id, kind, turn, payload, app_st).await;
    }

    pub async fn flush_all(&self) {
        let mut guard = self.coord.1.lock().await;
        let entries: Vec<Entry> = take_buf(&mut guard).into_iter().collect();
        self.coord.2.cancel();
        drop(guard);
        flush(&self.coord.0, &self.agent_id, entries, None).await;
    }
}

fn agent_id(trusted: &BTreeMap<String, Value>, def: Option<&str>) -> Option<String> {
    trusted.get("principal").and_then(Value::as_str).or(def).and_then(non_empty).map(Into::into)
}

#[derive(Clone)]
pub struct TapeTrajectory {
    trace_db: TraceDb,
    default_agent_id: Option<String>,
}

impl TapeTrajectory {
    pub fn new(trace_db: TraceDb, default_agent_id: impl Into<String>) -> Self {
        Self { trace_db, default_agent_id: non_empty(&default_agent_id.into()).map(Into::into) }
    }

    pub fn attach(self, ctx: &mut Context) {
        let def = self.default_agent_id;
        if agent_id(&ctx.trusted(), def.as_deref()).is_none() {
            return;
        }
        let coord = Arc::new((
            self.trace_db,
            AsyncMutex::new((None, 0, false, 0)),
            ctx.cancel.child_token(),
        ));
        let func = Func::on("tape_trajectory", EVENTS.split(','), move |inp, state| {
            let id = inp.ctx().and_then(|c| agent_id(&c.trusted(), def.as_deref()));
            let coord = Arc::clone(&coord);
            async move {
                if let Some(id) = id {
                    let app_st = overlay_state_keys(&inp.turn_state(), &state, []).await;
                    handle_event(&coord, &id, &inp.event.kind, inp.turn(), inp.event.payload, &app_st).await;
                }
                Ok(Output::default())
            }
        })
        .with_priority(i32::MAX);
        ctx.func(func);
    }
}

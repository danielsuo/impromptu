//! Automatic and bounded background pruning of dead ephemeral `agent_skills` rows.
//!
//! Uses `Store::raw_table_query` and silent `CommitOp::TableDelete` so `packages/swarm` adds
//! zero runtime dependency edge on `packages/skills` and never floods the event log with
//! `table.deleted` events during cleanup.

use crate::actors::{
    actor_get, canonical_actor_id, is_ephemeral_actor, is_paged_out_actor, is_retired_actor,
    is_task_dispatch_worker_id, strip_agent_prefix, Actor,
};
use crate::agent_types::RoleLifecycle;
use crate::task_dispatch::TABLE_TASK_DISPATCH_ENTRIES;
use impromptu_core::state::{
    canonical_caller_principal, is_agent_principal, Caller, CommitError, CommitOp, Filter, OrderBy,
    RowData, SqlVal, TableQuery,
};
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};

const TABLE_AGENT_SKILLS: &str = "agent_skills";
const COL_ID: &str = "id";
const COL_AGENT: &str = "agent";
const COL_SKILL: &str = "skill";
const COL_RECORD_JSON: &str = "record_json";
const COL_UPDATED_AT: &str = "updated_at";

/// Maximum `CommitOp::TableDelete` ops grouped into one silent Store commit.
const DELETE_CHUNK_ROWS: usize = 500;
/// Maximum distinct `agent_skills.agent` keys inspected per background watchdog tick.
const DEFAULT_MAX_AGENTS_PER_TICK: usize = 128;
/// Maximum `agent_skills` rows deleted per background watchdog tick.
const DEFAULT_MAX_ROWS_PER_TICK: usize = 5_000;
/// Page size for keyset-paginating `task_dispatch_entries`.
const DISPATCH_PAGE_LIMIT: usize = 1_000;
/// Grace window before pruning `agent_skills` rows for an absent/deleted ephemeral actor,
/// avoiding races with a newly spawning actor whose skills land just before `actor_upsert`.
const ORPHAN_SPAWN_GRACE_MS: i64 = 60_000;
/// Backoff between completed full background passes over `agent_skills`.
const IDLE_RESCAN_BACKOFF_MS: i64 = 300_000;

pub(super) fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// Matches ephemeral fork principals emitted by [`crate::edges::format_fork_principal`]
/// (`<trunk>-f-<1..=16 lowercase hex digits>`).
pub(crate) fn is_fork_principal(id: &str) -> bool {
    let bare = strip_agent_prefix(id).trim();
    let Some((trunk, suffix)) = bare.rsplit_once("-f-") else {
        return false;
    };
    !trunk.is_empty()
        && (1..=16).contains(&suffix.len())
        && suffix.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Deletes all `agent_skills` rows for a single retired or deleted ephemeral agent principal
/// (checking both bare `<id>` and canonical `agent:<id>` keys) in silent 500-row chunks.
///
/// Callers must verify the actor is ephemeral and retired/deleted before invoking this helper.
pub(crate) fn prune_agent_skills_for_actor(
    store: &dyn StoreBackend,
    caller: &Caller,
    actor_id: &str,
) -> Result<usize, String> {
    let Ok(canonical) = canonical_actor_id(actor_id) else {
        return Ok(0);
    };
    if !is_agent_principal(&canonical) {
        return Ok(0);
    }
    let bare = strip_agent_prefix(&canonical).trim();
    if bare.is_empty() {
        return Ok(0);
    }
    let actor_str = canonical_caller_principal(&caller.principal)?;
    let commit_caller = Caller::raw(actor_str.clone());
    let mut total = 0usize;
    total += delete_rows_for_key(store, &commit_caller, &actor_str, bare, usize::MAX, None)?.0;
    if canonical != bare {
        total +=
            delete_rows_for_key(store, &commit_caller, &actor_str, &canonical, usize::MAX, None)?.0;
    }
    Ok(total)
}

/// Bounded, cursor-based, idempotent background pruner for historical dead ephemeral
/// `agent_skills` rows.
#[derive(Debug, Clone)]
pub(super) struct AgentSkillsPruner {
    cursor: Option<String>,
    next_full_scan_ms: Option<i64>,
    dispatched_cache: Option<HashSet<String>>,
    max_agents_per_tick: usize,
    max_rows_per_tick: usize,
}

impl Default for AgentSkillsPruner {
    fn default() -> Self {
        Self {
            cursor: None,
            next_full_scan_ms: None,
            dispatched_cache: None,
            max_agents_per_tick: DEFAULT_MAX_AGENTS_PER_TICK,
            max_rows_per_tick: DEFAULT_MAX_ROWS_PER_TICK,
        }
    }
}

impl AgentSkillsPruner {
    /// Runs one bounded pruning slice over `agent_skills`, returning the number of deleted rows.
    pub(super) fn sweep_tick(
        &mut self,
        store: &dyn StoreBackend,
        caller: &Caller,
        agents: &[Actor],
        now_ms: i64,
    ) -> Result<usize, String> {
        if self.cursor.is_none() && self.next_full_scan_ms.is_some_and(|at| now_ms < at) {
            return Ok(0);
        }
        let actor_str = canonical_caller_principal(&caller.principal)?;
        let commit_caller = Caller::raw(actor_str.clone());
        let known: HashMap<&str, &Actor> = agents.iter().map(|a| (a.short_id(), a)).collect();
        let orphan_cutoff_ms = now_ms.saturating_sub(ORPHAN_SPAWN_GRACE_MS);

        let mut inspected = 0usize;
        let mut deleted = 0usize;
        while inspected < self.max_agents_per_tick && deleted < self.max_rows_per_tick {
            let Some(raw_agent) = next_agent_key(store, self.cursor.as_deref())? else {
                self.cursor = None;
                self.dispatched_cache = None;
                self.next_full_scan_ms = Some(now_ms.saturating_add(IDLE_RESCAN_BACKOFF_MS));
                break;
            };
            inspected += 1;

            let decision = self.classify_agent(store, &known, &raw_agent)?;
            let max_updated_at = match decision {
                PruneDecision::Keep => {
                    self.cursor = Some(raw_agent);
                    continue;
                }
                PruneDecision::PruneImmediate => None,
                PruneDecision::PruneOrphan => Some(orphan_cutoff_ms),
            };

            let budget = self.max_rows_per_tick.saturating_sub(deleted);
            let (removed, exhausted) = delete_rows_for_key(
                store,
                &commit_caller,
                &actor_str,
                &raw_agent,
                budget,
                max_updated_at,
            )?;
            deleted += removed;
            if exhausted {
                self.cursor = Some(raw_agent);
            } else {
                // Hit the per-tick row budget mid-agent; resume from the same key next tick.
                break;
            }
        }
        Ok(deleted)
    }

    fn classify_agent(
        &mut self,
        store: &dyn StoreBackend,
        known: &HashMap<&str, &Actor>,
        raw_agent: &str,
    ) -> Result<PruneDecision, String> {
        let trimmed = raw_agent.trim();
        if trimmed.is_empty() {
            return Ok(PruneDecision::Keep);
        }
        let Ok(canonical) = canonical_actor_id(trimmed) else {
            return Ok(PruneDecision::Keep);
        };
        if !is_agent_principal(&canonical) {
            return Ok(PruneDecision::Keep);
        }
        let bare = strip_agent_prefix(&canonical).trim();
        if bare.is_empty() {
            return Ok(PruneDecision::Keep);
        }

        if let Some(actor) = known.get(bare) {
            return Ok(classify_live_actor(actor));
        }
        // Re-check directly in case `agent_list` omitted a row or the actor spawned concurrently.
        if let Some(actor) = actor_get(store, &canonical)? {
            return Ok(classify_live_actor(&actor));
        }

        if is_task_dispatch_worker_id(bare) || is_fork_principal(bare) {
            return Ok(PruneDecision::PruneOrphan);
        }
        if self.dispatched_cache.is_none() {
            self.dispatched_cache = Some(load_dispatched_ephemeral_principals(store)?);
        }
        if self.dispatched_cache.as_ref().is_some_and(|set| set.contains(bare)) {
            Ok(PruneDecision::PruneOrphan)
        } else {
            Ok(PruneDecision::Keep)
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PruneDecision {
    Keep,
    PruneImmediate,
    PruneOrphan,
}

fn classify_live_actor(actor: &Actor) -> PruneDecision {
    if is_ephemeral_actor(actor)
        && is_retired_actor(actor)
        && actor.offline
        && !is_paged_out_actor(actor)
    {
        PruneDecision::PruneImmediate
    } else {
        PruneDecision::Keep
    }
}

fn row_text<'a>(row: &'a RowData, col: &str) -> Option<&'a str> {
    match row.columns.get(col) {
        Some(SqlVal::Text(s)) => Some(s.as_str()),
        _ => None,
    }
}

fn row_updated_at(row: &RowData) -> Option<i64> {
    row.updated_at.or_else(|| match row.columns.get(COL_UPDATED_AT) {
        Some(SqlVal::Int(v)) => Some(*v),
        _ => None,
    })
}

fn next_agent_key(store: &dyn StoreBackend, after: Option<&str>) -> Result<Option<String>, String> {
    let filters = match after {
        Some(prev) => vec![Filter::gt(COL_AGENT, SqlVal::Text(prev.to_string()))],
        None => Vec::new(),
    };
    let rows = store.raw_table_query(
        TABLE_AGENT_SKILLS,
        TableQuery {
            filters,
            order_by: vec![OrderBy::asc(COL_AGENT), OrderBy::asc(COL_SKILL)],
            limit: Some(1),
        },
    )?;
    Ok(rows.first().and_then(|r| row_text(r, COL_AGENT)).map(str::to_string))
}

/// Deletes up to `max_rows` rows matching `agent = raw_agent` (and, when `max_updated_at` is
/// `Some(cutoff)`, `updated_at <= cutoff`). Returns `(deleted_count, exhausted_key)`.
fn delete_rows_for_key(
    store: &dyn StoreBackend,
    commit_caller: &Caller,
    actor_str: &str,
    raw_agent: &str,
    max_rows: usize,
    max_updated_at: Option<i64>,
) -> Result<(usize, bool), String> {
    let mut deleted = 0usize;
    let mut last_id: Option<String> = None;
    loop {
        let remaining = max_rows.saturating_sub(deleted);
        if remaining == 0 {
            return Ok((deleted, false));
        }
        let limit = remaining.min(DELETE_CHUNK_ROWS);
        let mut filters = vec![Filter::eq(COL_AGENT, SqlVal::Text(raw_agent.to_string()))];
        if let Some(prev_id) = &last_id {
            filters.push(Filter::gt(COL_ID, SqlVal::Text(prev_id.clone())));
        }
        let rows = store.raw_table_query(
            TABLE_AGENT_SKILLS,
            TableQuery { filters, order_by: vec![OrderBy::asc(COL_ID)], limit: Some(limit) },
        )?;
        if rows.is_empty() {
            return Ok((deleted, true));
        }
        let fetched = rows.len();
        let mut ops = Vec::with_capacity(fetched);
        let mut advanced = false;
        for row in &rows {
            let Some(id) = row_text(row, COL_ID) else {
                continue;
            };
            if last_id.as_deref() != Some(id) {
                last_id = Some(id.to_string());
                advanced = true;
            }
            if let Some(cutoff) = max_updated_at {
                if row_updated_at(row).is_some_and(|ts| ts > cutoff) {
                    continue;
                }
            }
            ops.push(CommitOp::TableDelete {
                table: TABLE_AGENT_SKILLS.into(),
                pk: SqlVal::Text(id.to_string()),
                actor: actor_str.to_string(),
                silent: true,
            });
        }
        if !ops.is_empty() {
            match store.commit_as(commit_caller, &[], &ops) {
                Ok(res) => deleted += res.deleted_rows.len(),
                Err(CommitError::Validation(msg)) if msg.contains("is not registered") => {
                    return Ok((deleted, true));
                }
                Err(err) => return Err(err.to_string()),
            }
        }
        if fetched < limit || !advanced {
            return Ok((deleted, true));
        }
    }
}

#[derive(Deserialize)]
struct DispatchRecordPrincipals {
    #[serde(default)]
    last_worker: Option<String>,
    #[serde(default)]
    role_slots: BTreeMap<String, DispatchSlotPrincipal>,
    #[serde(default)]
    runs: Vec<DispatchRunPrincipal>,
}

#[derive(Deserialize)]
struct DispatchSlotPrincipal {
    #[serde(default)]
    lifecycle: RoleLifecycle,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    principal: String,
}

#[derive(Deserialize)]
struct DispatchRunPrincipal {
    #[serde(default)]
    principal: String,
}

fn insert_bare(set: &mut HashSet<String>, raw: &str) {
    let bare = strip_agent_prefix(raw).trim();
    if !bare.is_empty() {
        set.insert(bare.to_string());
    }
}

/// Keyset-paginates `task_dispatch_entries` and returns bare principals of historical
/// non-standing, inactive dispatched ephemeral workers/slots/runs.
fn load_dispatched_ephemeral_principals(store: &dyn StoreBackend) -> Result<HashSet<String>, String> {
    let mut ephemeral = HashSet::new();
    let mut excluded = HashSet::new();
    let mut last_id: Option<String> = None;
    loop {
        let filters = match &last_id {
            Some(prev) => vec![Filter::gt(COL_ID, SqlVal::Text(prev.clone()))],
            None => Vec::new(),
        };
        let rows = store.raw_table_query(
            TABLE_TASK_DISPATCH_ENTRIES,
            TableQuery {
                filters,
                order_by: vec![OrderBy::asc(COL_ID)],
                limit: Some(DISPATCH_PAGE_LIMIT),
            },
        )?;
        if rows.is_empty() {
            break;
        }
        let fetched = rows.len();
        let mut advanced = false;
        for row in &rows {
            if let Some(id) = row_text(row, COL_ID) {
                if last_id.as_deref() != Some(id) {
                    last_id = Some(id.to_string());
                    advanced = true;
                }
            }
            let Some(raw_json) = row_text(row, COL_RECORD_JSON) else {
                continue;
            };
            let Ok(rec) = serde_json::from_str::<DispatchRecordPrincipals>(raw_json) else {
                continue;
            };
            if let Some(worker) = rec.last_worker.as_deref() {
                insert_bare(&mut ephemeral, worker);
            }
            for slot in rec.role_slots.values() {
                if slot.lifecycle == RoleLifecycle::Standing || slot.active {
                    insert_bare(&mut excluded, &slot.principal);
                } else {
                    insert_bare(&mut ephemeral, &slot.principal);
                }
            }
            for run in &rec.runs {
                insert_bare(&mut ephemeral, &run.principal);
            }
        }
        if fetched < DISPATCH_PAGE_LIMIT || !advanced {
            break;
        }
    }
    ephemeral.retain(|p| !excluded.contains(p));
    Ok(ephemeral)
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use crate::actor_bridge::watchdog::{
        CapacityWatchdogConfig, SwarmCapacityWatchdog, META_PAGED_OUT,
    };
    use crate::actors::{
        actor_delete_with_report, actor_upsert, mark_actor_retired_as, ActorUpsertReq,
        META_RETIRED, TAG_EPHEMERAL, TAG_OFFLINE, TAG_RETIRED,
    };
    use impromptu_core::state::{ColDef, ColType, StoreRecord, TableSchema};
    use impromptu_core::store_table;
    use impromptu_store::{EphemeralStore, RpcStoreOpener, StoreOpener, StoreTarget};
    use serde_json::json;

    fn open_test_sqlite(path: std::path::PathBuf) -> Store {
        impromptu_store::seed_store_owner_path(&path, "human:owner").unwrap();
        RpcStoreOpener::default()
            .open(&StoreTarget::Sqlite(path))
            .expect("open SQLite store via RPC")
    }

    store_table! {
        struct TestAgentSkill {
            table: "agent_skills",
            pk: id,
            versioned: true,
            columns: {
                id: Text,
                agent: Text,
                skill: Text,
                enabled: Bool,
                override_state: Option<Text>,
            },
            indexes: [
                idx_agent_skills_agent(agent, skill),
            ],
        }
    }

    fn ensure_skill_tables(store: &Store) -> Result<(), String> {
        store.ensure_table(&TestAgentSkill::SCHEMA)
    }

    const TEST_DISPATCH_SCHEMA: TableSchema = TableSchema {
        name: TABLE_TASK_DISPATCH_ENTRIES,
        primary_key: "id",
        columns: &[
            ColDef::new("id", ColType::Text),
            ColDef::new("owner", ColType::Text),
            ColDef::new("kind", ColType::Text),
            ColDef::new("entry_key", ColType::Text),
            ColDef::new("parked", ColType::Int),
            ColDef::new("record_json", ColType::Text),
            ColDef::new("updated_at", ColType::Int),
        ],
        indexes: &[],
        versioned: false,
    };

    fn seed_skills(store: &Store, agent: &str, count: usize) {
        let caller = Caller::new("lead");
        for i in 0..count {
            let skill = format!("skill-{i:02}");
            store
                .table_put(
                    &caller,
                    &TestAgentSkill {
                        id: format!("{agent}/{skill}"),
                        agent: agent.to_string(),
                        skill,
                        enabled: true,
                        override_state: None,
                    },
                    None,
                    true,
                )
                .unwrap();
        }
    }

    fn remaining_counts(store: &Store) -> BTreeMap<String, usize> {
        let rows = store
            .raw_table_query(
                TABLE_AGENT_SKILLS,
                TableQuery { order_by: vec![OrderBy::asc(COL_ID)], limit: Some(5_000), ..Default::default() },
            )
            .unwrap();
        let mut out = BTreeMap::new();
        for r in &rows {
            if let Some(a) = row_text(r, COL_AGENT) {
                *out.entry(a.to_string()).or_insert(0) += 1;
            }
        }
        out
    }

    fn seed_dispatch_entry(store: &Store, id: &str, record: serde_json::Value) {
        store.ensure_table(&TEST_DISPATCH_SCHEMA).unwrap();
        let mut values = BTreeMap::new();
        values.insert("id".into(), SqlVal::Text(id.into()));
        values.insert("owner".into(), SqlVal::Text("agent:lead".into()));
        values.insert("kind".into(), SqlVal::Text("task".into()));
        values.insert("entry_key".into(), SqlVal::Text(id.into()));
        values.insert("parked".into(), SqlVal::Int(0));
        values.insert("record_json".into(), SqlVal::Text(record.to_string()));
        values.insert("updated_at".into(), SqlVal::Int(store.now_ms()));
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::TablePut {
                    table: TABLE_TASK_DISPATCH_ENTRIES.into(),
                    pk: SqlVal::Text(id.into()),
                    values,
                    actor: "agent:lead".into(),
                    silent: true,
                }],
            )
            .unwrap();
    }

    fn count_table_deleted_events(store: &Store, since_seq: u64) -> usize {
        store
            .events_since(since_seq, Some(5_000))
            .unwrap()
            .into_iter()
            .filter(|ev| ev.kind == "table.deleted")
            .count()
    }

    #[test]
    fn is_fork_principal_matches_only_lowercase_hex_suffixes() {
        for ok in ["lead-f-1", "lead-f-00c0c1", "agent:lead-f-1a", "alice/lead-f-0123456789abcdef"] {
            assert!(is_fork_principal(ok), "expected match for {ok}");
        }
        for bad in [
            "lead",
            "reviewer",
            "worker1",
            "-f-1",
            "lead-f-",
            "lead-f-foo",
            "lead-f-ABCDEF",
            "lead-f-0123456789abcdef0",
        ] {
            assert!(!is_fork_principal(bad), "expected non-match for {bad}");
        }
    }

    #[test]
    fn retire_and_delete_prune_only_ephemeral_agent_skills_silently() {
        let dir = tempfile::tempdir().unwrap();
        let store = open_test_sqlite(dir.path().join("store.db"));
        ensure_skill_tables(&store).unwrap();
        let admin_caller = Caller::raw("human:owner");

        // Standing actors and ephemeral actors.
        for id in ["lead", "reviewer"] {
            actor_upsert(
                &store,
                &Caller::new(id),
                ActorUpsertReq {
                    id: Some(id.into()),
                    handles: vec!["standing".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            seed_skills(&store, id, 2);
        }
        for id in ["w-retire-a1", "w-delete-a1", "w-live-a1"] {
            actor_upsert(
                &store,
                &Caller::new(id),
                ActorUpsertReq {
                    id: Some(id.into()),
                    handles: vec![TAG_EPHEMERAL.into()],
                    ..Default::default()
                },
            )
            .unwrap();
            seed_skills(&store, id, 3);
        }
        seed_skills(&store, "agent:w-retire-a1", 1);

        let before_seq = store.head_seq().unwrap();

        // Retiring a standing actor is a no-op; deleting a standing actor preserves its skills.
        assert!(!mark_actor_retired_as(&store, None, "lead", Some("test")).unwrap());
        assert!(actor_delete_with_report(&store, &admin_caller, "reviewer").unwrap().deleted);

        // Retiring an ephemeral actor removes both bare and canonical-prefixed rows.
        assert!(mark_actor_retired_as(&store, None, "w-retire-a1", Some("done")).unwrap());
        // Re-retiring an already-retired ephemeral actor cleans up stray rows idempotently.
        seed_skills(&store, "w-retire-a1", 1);
        assert!(mark_actor_retired_as(&store, None, "w-retire-a1", Some("done")).unwrap());

        // Deleting an ephemeral actor removes its rows.
        assert!(actor_delete_with_report(&store, &admin_caller, "w-delete-a1").unwrap().deleted);

        let counts = remaining_counts(&store);
        assert_eq!(counts.get("lead"), Some(&2));
        assert_eq!(counts.get("reviewer"), Some(&2));
        assert_eq!(counts.get("w-live-a1"), Some(&3));
        assert!(!counts.contains_key("w-retire-a1"));
        assert!(!counts.contains_key("agent:w-retire-a1"));
        assert!(!counts.contains_key("w-delete-a1"));
        assert_eq!(count_table_deleted_events(&store, before_seq), 0);
    }

    #[test]
    fn background_sweep_prunes_dead_ephemerals_on_reopened_sqlite_and_preserves_protected() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("store.db");
        let admin_caller = Caller::raw("human:owner");
        let seeded_at = {
            let store = open_test_sqlite(db_path.clone());
            ensure_skill_tables(&store).unwrap();

            // Active standing + live/online-retired/paged-out/dead ephemeral actor nodes.
            actor_upsert(
                &store,
                &Caller::new("lead"),
                ActorUpsertReq {
                    id: Some("lead".into()),
                    handles: vec!["standing".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            actor_upsert(
                &store,
                &Caller::new("w-live-a1"),
                ActorUpsertReq {
                    id: Some("w-live-a1".into()),
                    handles: vec![TAG_EPHEMERAL.into()],
                    ..Default::default()
                },
            )
            .unwrap();
            actor_upsert(
                &store,
                &Caller::new("w-retired-online-a1"),
                ActorUpsertReq {
                    id: Some("w-retired-online-a1".into()),
                    handles: vec![TAG_EPHEMERAL.into()],
                    meta: Some(json!({ META_RETIRED: true })),
                    ..Default::default()
                },
            )
            .unwrap();
            actor_upsert(
                &store,
                &Caller::new("w-retired-paged-a1"),
                ActorUpsertReq {
                    id: Some("w-retired-paged-a1".into()),
                    handles: vec![TAG_EPHEMERAL.into()],
                    meta: Some(json!({ META_RETIRED: true, META_PAGED_OUT: true })),
                    ..Default::default()
                },
            )
            .unwrap();
            store
                .commit_as(
                    &admin_caller,
                    &[],
                    &[CommitOp::AddTags {
                        id: "agent:w-retired-paged-a1".into(),
                        tags: vec![TAG_OFFLINE.into(), TAG_RETIRED.into()],
                        actor: "human:owner".into(),
                    }],
                )
                .unwrap();
            actor_upsert(
                &store,
                &Caller::new("w-dead-node-a1"),
                ActorUpsertReq {
                    id: Some("w-dead-node-a1".into()),
                    handles: vec![TAG_EPHEMERAL.into()],
                    meta: Some(json!({ META_RETIRED: true })),
                    ..Default::default()
                },
            )
            .unwrap();
            store
                .commit_as(
                    &admin_caller,
                    &[],
                    &[CommitOp::AddTags {
                        id: "agent:w-dead-node-a1".into(),
                        tags: vec![TAG_OFFLINE.into(), TAG_RETIRED.into()],
                        actor: "human:owner".into(),
                    }],
                )
                .unwrap();

            // Historical dispatch ledger records (scoped/oneshot/runs/last_worker vs standing/active).
            seed_dispatch_entry(
                &store,
                "e1",
                json!({
                    "last_worker": "worker-task-10-s1",
                    "role_slots": {
                        "rev:1": { "lifecycle": "scoped", "active": false, "principal": "reviewer-task-10-s1" },
                        "one:1": { "lifecycle": "oneshot", "active": false, "principal": "pm-task-10-s1" },
                        "std:1": { "lifecycle": "standing", "active": false, "principal": "standing-slot" },
                        "act:1": { "lifecycle": "scoped", "active": true, "principal": "active-slot" }
                    },
                    "runs": [
                        { "principal": "pm-goal-2-s1" },
                        { "principal": "standing-slot" },
                        { "principal": "active-slot" }
                    ]
                }),
            );

            for agent in [
                // Must be preserved:
                "lead",
                "agent:lead",
                "reviewer",
                "agent:reviewer",
                "worker1",
                "human:owner",
                "w-live-a1",
                "w-retired-online-a1",
                "w-retired-paged-a1",
                "standing-slot",
                "active-slot",
                // Must be pruned immediately (retired+offline+!paged_out node):
                "w-dead-node-a1",
                // Must be pruned only after 60s orphan spawn grace:
                "w-orphan-a2",
                "lead-f-00c0c1",
                "worker-task-10-s1",
                "reviewer-task-10-s1",
                "pm-task-10-s1",
                "pm-goal-2-s1",
            ] {
                seed_skills(&store, agent, 2);
            }
            store.now_ms()
        };

        // Reopen without calling `ensure_skill_tables` to verify schema introspection path.
        let store = open_test_sqlite(db_path.clone());
        let before_seq = store.head_seq().unwrap();
        let caller = Caller::new("lead");
        let mut wd = SwarmCapacityWatchdog::new(CapacityWatchdogConfig {
            enabled: true,
            ..Default::default()
        });

        // Within 60s orphan grace: only the explicitly retired+offline actor node is pruned.
        let r1 = wd.sweep(&store, &caller, seeded_at + 10_000).unwrap();
        assert_eq!(r1.pruned_agent_skill_rows, 2);
        let c1 = remaining_counts(&store);
        assert!(!c1.contains_key("w-dead-node-a1"));
        assert_eq!(c1.get("w-orphan-a2"), Some(&2));
        assert_eq!(c1.get("lead-f-00c0c1"), Some(&2));

        // Inside 5m idle rescan backoff: no rescan occurs yet.
        let r2 = wd.sweep(&store, &caller, seeded_at + 120_000).unwrap();
        assert_eq!(r2.pruned_agent_skill_rows, 0);

        // After 5m backoff (and past 60s grace): all 6 absent ephemeral agents (12 rows) prune.
        let after_backoff = seeded_at + 10_000 + IDLE_RESCAN_BACKOFF_MS;
        let r3 = wd.sweep(&store, &caller, after_backoff).unwrap();
        assert_eq!(r3.pruned_agent_skill_rows, 12);

        let c3 = remaining_counts(&store);
        let expected_kept = [
            "active-slot",
            "agent:lead",
            "agent:reviewer",
            "human:owner",
            "lead",
            "reviewer",
            "standing-slot",
            "w-live-a1",
            "w-retired-online-a1",
            "w-retired-paged-a1",
            "worker1",
        ];
        assert_eq!(c3.keys().map(String::as_str).collect::<Vec<_>>(), expected_kept);
        assert!(c3.values().all(|&n| n == 2));

        // Idempotent on re-run after another backoff, and zero `table.deleted` events emitted.
        let r4 = wd.sweep(&store, &caller, after_backoff + IDLE_RESCAN_BACKOFF_MS).unwrap();
        assert_eq!(r4.pruned_agent_skill_rows, 0);
        assert_eq!(remaining_counts(&store), c3);
        assert_eq!(count_table_deleted_events(&store, before_seq), 0);
    }

    #[test]
    fn background_sweep_respects_row_and_agent_budgets_and_missing_table_is_noop() {
        // Missing `agent_skills` table is a clean no-op.
        let empty = EphemeralStore::memory();
        let mut empty_pruner = AgentSkillsPruner::default();
        assert_eq!(
            empty_pruner
                .sweep_tick(empty.store(), &Caller::new("lead"), &[], empty.store().now_ms())
                .unwrap(),
            0
        );

        let dir = tempfile::tempdir().unwrap();
        let store = open_test_sqlite(dir.path().join("store.db"));
        ensure_skill_tables(&store).unwrap();
        seed_skills(&store, "lead-f-1", 5);
        seed_skills(&store, "lead-f-2", 2);
        seed_skills(&store, "lead-f-3", 2);
        seed_skills(&store, "reviewer", 1);
        let t0 = store.now_ms() + ORPHAN_SPAWN_GRACE_MS + 1_000;
        let caller = Caller::new("lead");

        let mut pruner = AgentSkillsPruner {
            max_agents_per_tick: 2,
            max_rows_per_tick: 3,
            ..Default::default()
        };
        // Tick 1: deletes 3/5 of lead-f-1 (stops mid-agent, no backoff).
        assert_eq!(pruner.sweep_tick(&store, &caller, &[], t0).unwrap(), 3);
        // Tick 2: deletes remaining 2/5 of lead-f-1 + 1/2 of lead-f-2.
        assert_eq!(pruner.sweep_tick(&store, &caller, &[], t0 + 1_000).unwrap(), 3);
        // Tick 3: deletes remaining 1/2 of lead-f-2 + 2/2 of lead-f-3.
        assert_eq!(pruner.sweep_tick(&store, &caller, &[], t0 + 2_000).unwrap(), 3);
        // Tick 4: skips `reviewer` and completes the pass.
        assert_eq!(pruner.sweep_tick(&store, &caller, &[], t0 + 3_000).unwrap(), 0);
        assert_eq!(remaining_counts(&store), BTreeMap::from([("reviewer".to_string(), 1)]));
    }
}

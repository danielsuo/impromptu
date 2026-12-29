//! Store-persisted per-file incremental watermarks (`usage_source_cursors` table) for
//! usage-source transcript and log adapters.
//!
//! Persisting `(mtime_ms, size_bytes, byte_offset, processed_count)` inside `Store` lets
//! background usage syncs skip unchanged files with a single `stat()` (`0` bytes read),
//! tail-seek active append-only JSONL files from the start of the last seen minute (keeping
//! 1-minute rollups 100% idempotent on crash/retry), and survive restarts with zero extra
//! sidecar files.

use crate::usage_events_store::is_distinct_sibling_backend;
use crate::{telemetry_store, TELEMETRY_DB_FILENAME};
use impromptu_core::state::{
    Caller, CommitOp, Filter, OrderBy, StoreBackend, StoreBackendExt, StoreRead, StoreReadResult,
    StoreRecord, TableQuery, TableSpec,
};
use impromptu_core::store_table;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

store_table! {
    #[derive(Default, Eq, Serialize, Deserialize)]
    #[serde(default)]
    pub struct UsageSourceCursor {
        table: "usage_source_cursors",
        pk: key,
        versioned: false,
        columns: {
            key: Text,
            source_id: Text,
            path: Text,
            mtime_ms: Int,
            size_bytes: Int,
            byte_offset: Int,
            processed_count: Int,
            min_ts_ms: Int,
            max_ts_ms: Int,
            updated_at_ms: Int,
            inode: Int,
        },
        indexes: [
            idx_usage_cursors_source(source_id, key)
        ],
    }
}

impl From<impromptu_core::agent::models_wire::UsageSourceCursor> for UsageSourceCursor {
    fn from(w: impromptu_core::agent::models_wire::UsageSourceCursor) -> Self {
        Self {
            key: w.key,
            source_id: w.source_id,
            path: w.path,
            mtime_ms: w.mtime_ms,
            size_bytes: w.size_bytes,
            byte_offset: w.byte_offset,
            processed_count: w.processed_count,
            min_ts_ms: w.min_ts_ms,
            max_ts_ms: w.max_ts_ms,
            updated_at_ms: w.updated_at_ms,
            inode: w.inode,
        }
    }
}

impl From<UsageSourceCursor> for impromptu_core::agent::models_wire::UsageSourceCursor {
    fn from(c: UsageSourceCursor) -> Self {
        Self {
            key: c.key,
            source_id: c.source_id,
            path: c.path,
            mtime_ms: c.mtime_ms,
            size_bytes: c.size_bytes,
            byte_offset: c.byte_offset,
            processed_count: c.processed_count,
            min_ts_ms: c.min_ts_ms,
            max_ts_ms: c.max_ts_ms,
            updated_at_ms: c.updated_at_ms,
            inode: c.inode,
        }
    }
}

/// Reserved `usage_source_cursors.key` tracking monotonic 3-tier `usage_rollup_{1m,1h,1d}`
/// backfill progress across restarts without introducing a separate metadata table.
pub(crate) const ROLLUP_BACKFILL_CURSOR_KEY: &str = "__system:usage_rollup_backfill_v1";
pub(crate) const ROLLUP_BACKFILL_CURSOR_SOURCE_ID: &str = "__internal_rollup_backfill";

#[inline]
pub(crate) fn is_internal_system_cursor(cursor: &UsageSourceCursor) -> bool {
    cursor.key == ROLLUP_BACKFILL_CURSOR_KEY
        || cursor.source_id == ROLLUP_BACKFILL_CURSOR_SOURCE_ID
}

/// Ensures the `usage_source_cursors` table exists in sibling `telemetry.db` (or `store` fallback).
pub fn ensure_usage_cursor_table(store: &dyn StoreBackend) -> Result<(), String> {
    telemetry_store(store)?.ensure_record_table::<UsageSourceCursor>()
}

/// Loads all persisted [`UsageSourceCursor`] rows keyed by [`UsageSourceCursor::key`], paging past
/// `Store`'s default 500-row / max 5,000-row `TableQuery` cap so large per-agent state trees stay
/// stat-only on incremental syncs.
pub fn load_usage_cursors(
    store: &dyn StoreBackend,
) -> Result<HashMap<String, UsageSourceCursor>, String> {
    const PAGE_SIZE: usize = 2_000;
    let target = telemetry_store(store)?;
    target.ensure_record_table::<UsageSourceCursor>()?;
    let mut out = HashMap::new();
    let mut after: Option<String> = None;
    loop {
        let mut q = TableQuery::new()
            .order_by(OrderBy::asc("key"))
            .limit(PAGE_SIZE);
        if let Some(ref k) = after {
            q = q.filter(Filter::gt("key", k.as_str()));
        }
        let page = target.table_query::<UsageSourceCursor>(q)?;
        if page.is_empty() {
            break;
        }
        let next_after = page.last().map(|c| c.key.clone());
        if next_after == after {
            break;
        }
        after = next_after;
        for c in page {
            if is_internal_system_cursor(&c) {
                continue;
            }
            out.insert(c.key.clone(), c);
        }
    }
    Ok(out)
}

/// Idempotently migrates legacy `usage_source_cursors` rows out of primary `store` into sibling
/// `telemetry.db`, deleting only copied keys and dropping the empty legacy table.
pub fn migrate_legacy_usage_cursors_from_primary(
    store: &dyn StoreBackend,
    caller: &Caller,
) -> Result<usize, String> {
    if store.is_distributed()
        || (store.path().is_some() && crate::local_telemetry_sibling_path(store).is_none())
    {
        return Ok(0);
    }
    let actor = caller.principal.trim();
    if actor.is_empty() {
        return Err("caller principal must not be empty".into());
    }
    const CHUNK: usize = 500;
    let mut sibling: Option<Arc<dyn StoreBackend>> = None;
    let mut migrated = 0usize;
    let mut cursor: Option<String> = None;
    loop {
        let mut q = TableQuery::new().order_by(OrderBy::asc("key")).limit(CHUNK);
        if let Some(ref k) = cursor {
            q = q.filter(Filter::gt("key", k.as_str()));
        }
        let page = store.try_table_query::<UsageSourceCursor>(q)?;
        if page.is_empty() {
            break;
        }
        let ts = if let Some(ref ts) = sibling {
            Arc::clone(ts)
        } else {
            let Some(opened) = store.open_sibling(TELEMETRY_DB_FILENAME)? else {
                return Ok(0);
            };
            if !is_distinct_sibling_backend(store, opened.as_ref()) {
                return Ok(0);
            }
            sibling = Some(Arc::clone(&opened));
            opened
        };
        cursor = page.last().map(|r| r.key.clone());
        ts.ensure_record_table::<UsageSourceCursor>()?;
        let mut put_ops = Vec::with_capacity(page.len());
        let mut del_ops = Vec::with_capacity(page.len());
        for row in page {
            let key = row.key.clone();
            let keep_existing = ts
                .try_table_get::<UsageSourceCursor>(key.as_str())?
                .is_some_and(|cur| cur.updated_at_ms >= row.updated_at_ms);
            if !keep_existing {
                put_ops.push(CommitOp::table_put::<UsageSourceCursor>(actor, &row, true)?);
                migrated += 1;
            }
            del_ops.push(CommitOp::table_delete::<UsageSourceCursor>(actor, key, true));
        }
        if !put_ops.is_empty() {
            ts.commit_as(caller, &[], &put_ops)?;
        }
        store.commit_as(caller, &[], &del_ops)?;
    }
    let empty_legacy_table_exists = matches!(
        store.try_read_table_spec(
            &TableSpec::from(&UsageSourceCursor::SCHEMA),
            StoreRead::TableQuery {
                table: UsageSourceCursor::SCHEMA.name.into(),
                query: TableQuery::new().limit(1),
            },
        )?,
        Some(StoreReadResult::TableRows(rows)) if rows.is_empty()
    );
    if empty_legacy_table_exists {
        let has_distinct_sibling = sibling.is_some()
            || store
                .open_sibling(TELEMETRY_DB_FILENAME)?
                .is_some_and(|sib| is_distinct_sibling_backend(store, sib.as_ref()));
        if has_distinct_sibling {
            let _ = store.drop_table(UsageSourceCursor::SCHEMA.name)?;
        }
    }
    Ok(migrated)
}

/// Builds a stable primary key for a `(source_id, path)` cursor entry.
pub fn cursor_key(source_id: &str, path: &Path) -> String {
    format!("{source_id}:{}", path.to_string_lossy())
}

/// Snapshot of a file's metadata used for incremental cursor validation across appends,
/// truncations, and inode-replacing log rotations/restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileStat {
    pub mtime_ms: i64,
    pub size_bytes: u64,
    pub inode: i64,
}

/// Returns `(mtime_ms, size_bytes, inode)` for an existing file, or `None` if inaccessible.
pub fn file_stat_full(path: &Path) -> Option<FileStat> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let mtime_ms = match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(_) => 0,
    };
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        meta.ino() as i64
    };
    #[cfg(not(unix))]
    let inode = 0i64;
    Some(FileStat {
        mtime_ms,
        size_bytes: meta.len(),
        inode,
    })
}

/// Returns `(mtime_ms, size_bytes)` for an existing file, or `None` if inaccessible.
pub fn file_stat(path: &Path) -> Option<(i64, u64)> {
    file_stat_full(path).map(|s| (s.mtime_ms, s.size_bytes))
}

/// Returns `true` when `cursor` matches the file's current `(mtime_ms, size_bytes)` exactly.
pub fn cursor_matches_stat(cursor: &UsageSourceCursor, mtime_ms: i64, size_bytes: u64) -> bool {
    cursor.mtime_ms == mtime_ms && cursor.size_bytes == size_bytes as i64
}

/// Returns `true` when `cursor` matches the file's current `(mtime_ms, size_bytes, inode)`.
/// A recorded `inode == 0` (pre-inode cursor schema) matches on `(mtime_ms, size_bytes)` only when
/// the file itself reports `inode == 0`; otherwise the file is re-verified once to record its inode.
pub fn cursor_matches_file_stat(cursor: &UsageSourceCursor, stat: FileStat) -> bool {
    cursor.mtime_ms == stat.mtime_ms
        && cursor.size_bytes == stat.size_bytes as i64
        && cursor.inode == stat.inode
}

/// Computes a safe incremental tail-seek byte offset, resetting to `0` if the file shrank,
/// was truncated below its previous `size_bytes` or `byte_offset`, or was replaced with a new
/// inode (log rotation / restart).
pub fn safe_tail_seek_offset(cursor: Option<&UsageSourceCursor>, stat: Option<FileStat>) -> u64 {
    let (Some(cur), Some(st)) = (cursor, stat) else {
        return 0;
    };
    if cur.byte_offset <= 0 || cur.size_bytes < 0 {
        return 0;
    }
    if st.inode != 0 && cur.inode != st.inode {
        return 0;
    }
    let prev_size = cur.size_bytes as u64;
    let offset = cur.byte_offset as u64;
    if st.size_bytes < prev_size || offset > st.size_bytes {
        return 0;
    }
    offset
}

/// Returns `true` when a cursor's recorded minute span `[min_ts_ms, max_ts_ms]` overlaps any
/// minute bucket in `touched_minutes` (or has unknown bounds `min_ts_ms == 0 && max_ts_ms == 0`
/// with `processed_count > 0`, e.g. from an older cursor schema before span tracking).
pub fn cursor_overlaps_minutes(
    cursor: &UsageSourceCursor,
    touched_minutes: &std::collections::HashSet<i64>,
) -> bool {
    if touched_minutes.is_empty() || cursor.processed_count == 0 {
        return false;
    }
    if cursor.min_ts_ms == 0 && cursor.max_ts_ms == 0 {
        return true;
    }
    touched_minutes
        .iter()
        .any(|&m| m >= cursor.min_ts_ms && m <= cursor.max_ts_ms)
}

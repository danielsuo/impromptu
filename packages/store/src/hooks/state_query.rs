//! `StateFn` / `StatePutFn` Store adapters (graph queries, bounded table
//! lookups, and scoped `state:<actor>:<key>` reads/writes).

use super::read_head_seq;
use crate::backend::{
    normalize_filter_tags, normalize_tag, opt_trimmed, validate_edge_kind, Caller, CommitOp, Edge,
    Node, SqlVal, StoreBackend, StoreEvent, StoreRead, StoreReadResult,
};
use crate::policy::format_state_node_id;
use crate::rpc_backend::is_missing_table_err;
use impromptu_core::{BoxFut, StateFn, StatePutFn};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TablePkKey {
    Text(String),
    Int(i64),
}

impl TablePkKey {
    pub(super) fn into_sql_val(self) -> SqlVal {
        match self {
            Self::Text(s) => SqlVal::Text(s),
            Self::Int(i) => SqlVal::Int(i),
        }
    }
}

pub(super) struct ParsedTableQuery {
    pub(super) table: String,
    pub(super) limit: usize,
    pub(super) file: Option<String>,
    pub(super) pk: Option<String>,
}

pub(super) struct TableQueryOutcome {
    pub(super) value: Option<Value>,
    pub(super) recorded: Option<(String, TablePkKey, u64)>,
}

pub(super) fn recording_after_state_fn(
    backend: Arc<dyn StoreBackend>,
    actor_namespace: &str,
    read_versions: Arc<Mutex<BTreeMap<String, u64>>>,
) -> StateFn {
    let ns = actor_namespace.trim().to_string();
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let res = read_state_key_inner(backend.as_ref(), &ns, &key, Some(&read_versions));
        Box::pin(async move { res })
    })
}

pub fn store_read_state_fn(backend: Arc<dyn StoreBackend>, actor_namespace: &str) -> StateFn {
    let ns = actor_namespace.trim().to_string();
    Arc::new(move |key: String| -> BoxFut<Result<Option<Value>, String>> {
        let res = read_state_key_inner(backend.as_ref(), &ns, &key, None);
        Box::pin(async move { res })
    })
}

pub fn store_write_state_fn(store: crate::store::Store, actor: &str) -> StatePutFn {
    let caller = Caller::raw(actor.trim().to_string());
    Arc::new(move |patch: BTreeMap<String, Option<Value>>| -> BoxFut<Result<(), String>> {
        let store = store.clone();
        let caller = caller.clone();
        Box::pin(async move {
            if patch.is_empty() {
                return Ok(());
            }
            let mut ops = Vec::with_capacity(patch.len());
            for (key, val) in patch {
                let sid = format_state_node_id(&caller.principal, &key)?;
                match val {
                    Some(body) => ops.push(CommitOp::PutNode {
                        id: Some(sid),
                        tags: vec!["state".to_string()],
                        owner: caller.principal.clone(),
                        body,
                    }),
                    None => {
                        if store.node_get(&sid)?.is_some_and(|n| !n.deleted) {
                            ops.push(CommitOp::DeleteNode {
                                id: sid,
                                actor: caller.principal.clone(),
                            });
                        }
                    }
                }
            }
            if ops.is_empty() {
                return Ok(());
            }
            store.commit_async_as(&caller, &[], &ops).await.map(|_| ()).map_err(String::from)
        })
    })
}

fn read_state_key_inner(
    backend: &dyn StoreBackend,
    actor_namespace: &str,
    key: &str,
    read_versions: Option<&Mutex<BTreeMap<String, u64>>>,
) -> Result<Option<Value>, String> {
    if let Some(id) = key.strip_prefix("node:") {
        let node = match backend.read(StoreRead::Node { id: id.trim().to_string() })? {
            StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
            other => return Err(format!("unexpected Node result: {other:?}")),
        };
        return node.map(|n| serde_json::to_value(n).map_err(|e| e.to_string())).transpose();
    }
    if let Some(id) = key.strip_prefix("tag_entries:") {
        let entries = match backend.read(StoreRead::NodeTagEntries {
            id: Some(id.trim().to_string()),
            tag: None,
            before_ts: None,
            before_id: None,
            limit: None,
        })? {
            StoreReadResult::NodeTagEntries(es) => es,
            other => return Err(format!("unexpected NodeTagEntries result: {other:?}")),
        };
        return serde_json::to_value(entries).map(Some).map_err(|e| e.to_string());
    }
    if key == "nodes" || key.starts_with("nodes?") {
        let nodes = exec_nodes_state_query(backend, key)?;
        return serde_json::to_value(nodes).map(Some).map_err(|e| e.to_string());
    }
    if key == "edges" || key.starts_with("edges?") {
        let (_, _, _, edges) = exec_edges_state_query(backend, key)?;
        return serde_json::to_value(edges).map(Some).map_err(|e| e.to_string());
    }
    if key == "events" || key.starts_with("events?") {
        let events = exec_events_state_query(backend, key)?;
        return serde_json::to_value(events).map(Some).map_err(|e| e.to_string());
    }
    if key == "head_seq" {
        return Ok(Some(json!(read_head_seq(backend))));
    }
    if let Some(tbl) = key.strip_prefix("table:") {
        let parsed = parse_table_state_query(tbl)?;
        return exec_table_state_query(backend, &parsed).map(|o| o.value);
    }
    let sid = format_state_node_id(actor_namespace, key)?;
    match backend.read(StoreRead::Node { id: sid.clone() })? {
        StoreReadResult::Node(Some(n)) if !n.deleted => {
            if let Some(rv) = read_versions {
                rv.lock().unwrap_or_else(|e| e.into_inner()).entry(sid).or_insert(n.version);
            }
            Ok(Some(n.body))
        }
        StoreReadResult::Node(_) => {
            if let Some(rv) = read_versions {
                rv.lock().unwrap_or_else(|e| e.into_inner()).entry(sid).or_insert(0);
            }
            Ok(None)
        }
        other => Err(format!("unexpected Node result: {other:?}")),
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let nib = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (nib(bytes[i + 1]), nib(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query_pairs(key: &str) -> Vec<(String, String)> {
    let Some((_, qs)) = key.split_once('?') else {
        return Vec::new();
    };
    qs.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(p), String::new()),
        })
        .collect()
}

fn push_csv_tags(dst: &mut Vec<String>, raw: &str) -> Result<(), String> {
    for item in raw.split(',') {
        let t = item.trim();
        if !t.is_empty() {
            dst.push(normalize_tag(t)?);
        }
    }
    Ok(())
}

pub(super) fn exec_nodes_state_query(
    backend: &dyn StoreBackend,
    key: &str,
) -> Result<Vec<Node>, String> {
    let mut owner = None;
    let mut tags = Vec::new();
    let mut any_tags = Vec::new();
    let mut exclude_tags = Vec::new();
    let mut limit = None;
    for (k, v) in parse_query_pairs(key) {
        match k.as_str() {
            "owner" => owner = opt_trimmed(Some(&v)),
            "tag" | "tags" => push_csv_tags(&mut tags, &v)?,
            "any_tag" | "any_tags" => push_csv_tags(&mut any_tags, &v)?,
            "exclude_tag" | "exclude_tags" => push_csv_tags(&mut exclude_tags, &v)?,
            "limit" => {
                limit = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|e| format!("invalid nodes?limit '{v}': {e}"))?,
                );
            }
            other => return Err(format!("unknown nodes query parameter '{other}'")),
        }
    }
    match backend.read(StoreRead::Nodes {
        owner,
        tags: normalize_filter_tags(&tags)?,
        any_tags: normalize_filter_tags(&any_tags)?,
        exclude_tags: normalize_filter_tags(&exclude_tags)?,
        order_by: None,
        limit,
    })? {
        StoreReadResult::Nodes(ns) => Ok(ns),
        other => Err(format!("unexpected Nodes result: {other:?}")),
    }
}

pub(super) type EdgeQueryOutcome = (Option<String>, Option<String>, Option<String>, Vec<Edge>);

pub(super) fn exec_edges_state_query(
    backend: &dyn StoreBackend,
    key: &str,
) -> Result<EdgeQueryOutcome, String> {
    let mut src = None;
    let mut dst = None;
    let mut kind = None;
    for (k, v) in parse_query_pairs(key) {
        match k.as_str() {
            "src" => src = opt_trimmed(Some(&v)),
            "dst" => dst = opt_trimmed(Some(&v)),
            "kind" => {
                let k = validate_edge_kind(Some(&v))?;
                kind = if k.is_empty() { None } else { Some(k) };
            }
            other => return Err(format!("unknown edges query parameter '{other}'")),
        }
    }
    let edges = match backend.read(StoreRead::Edges {
        src: src.clone(),
        dst: dst.clone(),
        kind: kind.clone(),
    })? {
        StoreReadResult::Edges(es) => es,
        other => return Err(format!("unexpected Edges result: {other:?}")),
    };
    Ok((src, dst, kind, edges))
}

pub(super) fn exec_events_state_query(
    backend: &dyn StoreBackend,
    key: &str,
) -> Result<Vec<StoreEvent>, String> {
    let mut since_seq = 0u64;
    let mut limit = None;
    for (k, v) in parse_query_pairs(key) {
        match k.as_str() {
            "since" | "since_seq" => {
                since_seq = v
                    .trim()
                    .parse::<u64>()
                    .map_err(|e| format!("invalid events?since '{v}': {e}"))?;
            }
            "limit" => {
                limit = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|e| format!("invalid events?limit '{v}': {e}"))?,
                );
            }
            other => return Err(format!("unknown events query parameter '{other}'")),
        }
    }
    match backend.read(StoreRead::EventsSince { since_seq, limit })? {
        StoreReadResult::Events(es) => Ok(es),
        other => Err(format!("unexpected Events result: {other:?}")),
    }
}

pub(super) fn parse_table_state_query(raw: &str) -> Result<ParsedTableQuery, String> {
    const DEFAULT_LIMIT: usize = 1_000;
    const MAX_LIMIT: usize = 10_000;
    let name_part = raw.split('?').next().unwrap_or(raw).trim();
    let table = crate::backend::validate_sql_ident("table", name_part)?.to_string();
    let mut limit = DEFAULT_LIMIT;
    let mut has_limit = false;
    let mut file: Option<String> = None;
    let mut pk: Option<String> = None;
    for (k, v) in parse_query_pairs(raw) {
        match k.as_str() {
            "limit" => {
                has_limit = true;
                limit = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| format!("invalid table:{table}?limit '{v}': {e}"))?
                    .min(MAX_LIMIT);
            }
            "file" => {
                let trimmed = v.trim();
                if !trimmed.is_empty() {
                    file = Some(trimmed.to_string());
                }
            }
            "pk" => {
                if pk.is_some() {
                    return Err(format!("duplicate table:{table}?pk query parameter"));
                }
                crate::backend::validate_non_empty("table pk", &v)?;
                pk = Some(v);
            }
            other => return Err(format!("unknown table query parameter '{other}'")),
        }
    }
    if has_limit && pk.is_some() {
        return Err(format!("table:{table} cannot combine 'pk' and 'limit' parameters"));
    }
    Ok(ParsedTableQuery { table, limit, file, pk })
}

pub(super) fn exec_table_state_query(
    backend: &dyn StoreBackend,
    parsed: &ParsedTableQuery,
) -> Result<TableQueryOutcome, String> {
    let sib = match parsed.file.as_deref() {
        Some(f) => {
            let primary_base =
                backend.path().and_then(|p| p.file_name()).and_then(|n| n.to_str());
            let clean = crate::backend::validate_sibling_filename(f, primary_base)?;
            if let Some(pp) = backend.path() {
                let base_dir = pp
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let sib_path = base_dir.join(&clean);
                match std::fs::symlink_metadata(&sib_path) {
                    Ok(m) if !m.file_type().is_symlink() && m.is_file() => {}
                    Ok(_) => {
                        return Err(format!(
                            "sibling store target '{}' is not a regular file",
                            sib_path.display()
                        ));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        let value = if parsed.pk.is_some() {
                            None
                        } else {
                            Some(Value::Array(Vec::new()))
                        };
                        return Ok(TableQueryOutcome { value, recorded: None });
                    }
                    Err(e) => {
                        return Err(format!(
                            "failed to stat sibling store '{}': {e}",
                            sib_path.display()
                        ));
                    }
                }
            }
            backend.open_sibling(&clean)?
        }
        None => None,
    };
    // Never record TableVersion against a separate sibling backend because
    // recorded preconditions are committed against the primary backend.
    let on_primary = parsed.file.is_none() && sib.is_none();
    let target: &dyn StoreBackend = sib.as_deref().unwrap_or(backend);
    if let Some(ref raw_pk) = parsed.pk {
        let mut pk_key = TablePkKey::Text(raw_pk.clone());
        let mut res = target.read(StoreRead::TableGet {
            table: parsed.table.clone(),
            pk: SqlVal::Text(raw_pk.clone()),
        });
        if let Err(ref e) = res {
            if e.contains("expects Int, got Text(") {
                if let Ok(n) = raw_pk.parse::<i64>() {
                    pk_key = TablePkKey::Int(n);
                    res = target.read(StoreRead::TableGet {
                        table: parsed.table.clone(),
                        pk: SqlVal::Int(n),
                    });
                }
            }
        }
        return match res {
            Ok(StoreReadResult::TableRow(Some(row))) => {
                // Skip present unversioned rows (version == None); backends reject
                // TableVersion with expected > 0 on unversioned tables.
                let recorded = if on_primary {
                    row.version.map(|v| (parsed.table.clone(), pk_key, v))
                } else {
                    None
                };
                let val = crate::plugin_bridge::row_to_json(
                    &row,
                    crate::plugin_bridge::RowFormat::Flat,
                );
                Ok(TableQueryOutcome { value: Some(val), recorded })
            }
            Ok(StoreReadResult::TableRow(None)) => {
                let recorded = on_primary.then(|| (parsed.table.clone(), pk_key, 0));
                Ok(TableQueryOutcome { value: None, recorded })
            }
            Ok(other) => Err(format!("unexpected TableRow result: {other:?}")),
            Err(e) if is_missing_table_err(&e) => {
                Ok(TableQueryOutcome { value: None, recorded: None })
            }
            Err(e) => Err(e),
        };
    }
    // Full-table scans intentionally omit TableVersion recording to avoid
    // locking every scanned row on distributed backends.
    let query = crate::backend::TableQuery::new().limit(parsed.limit);
    match target.read(StoreRead::TableQuery { table: parsed.table.clone(), query }) {
        Ok(StoreReadResult::TableRows(rows)) => Ok(TableQueryOutcome {
            value: Some(Value::Array(
                rows.iter()
                    .map(|r| {
                        crate::plugin_bridge::row_to_json(r, crate::plugin_bridge::RowFormat::Flat)
                    })
                    .collect(),
            )),
            recorded: None,
        }),
        Ok(other) => Err(format!("unexpected TableRows result: {other:?}")),
        Err(e) if is_missing_table_err(&e) => Ok(TableQueryOutcome { value: None, recorded: None }),
        Err(e) => Err(e),
    }
}

//! Standalone `store` terminal CLI.

mod cli;
use clap::Parser;
use cli::{EdgeCommand as Ec, NodeCommand as Nc, StoreCli, StoreCommand};
use impromptu_store::{
    compact_sqlite_store, opt_trimmed, resolve_configured_store_path, Caller, CommitOp,
    CompactOptions, Handle, NodePutReq, NodeQuery, Store, StoreEvent,
};
use serde_json::{json, Value};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let default = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from(".config"))
            .join("impromptu/config.toml");
        default.exists().then_some(default)
    })
}

fn pj(f: &str, r: &str) -> Result<Value, String> {
    serde_json::from_str(r).map_err(|e| format!("invalid {f} JSON: {e}"))
}
fn req(f: &str, r: &str) -> Result<String, String> {
    opt_trimmed(Some(r)).ok_or_else(|| format!("{f} must not be empty"))
}
fn opt(v: &Option<String>) -> Option<String> {
    opt_trimmed(v.as_deref())
}
fn ev_line(e: &StoreEvent) -> String {
    format!("#{} {} actor={} target={} payload={}", e.seq, e.kind, e.actor, e.target, e.payload)
}
fn out(j: bool, v: &Value, t: &str) -> Result<(), String> {
    if j {
        println!("{}", serde_json::to_string(v).map_err(|e| e.to_string())?);
    } else if !t.is_empty() {
        println!("{t}");
    }
    std::io::stdout().flush().map_err(|e| e.to_string())
}
fn lines<T>(xs: &[T], f: impl Fn(&T) -> String) -> String {
    xs.iter().map(f).collect::<Vec<_>>().join("\n")
}
fn node_line(n: &impromptu_store::Node) -> String {
    format!("{} [{}] v{} owner={} {}", n.id, n.tags.join(","), n.version, n.owner, n.body)
}
fn del_out(id: String, del: bool) -> (Value, String) {
    (json!({ "id": id, "deleted": del }), format!("deleted={del} {id}"))
}
fn dispatch(
    s: &Store,
    c: &Caller,
    path: &Path,
    cmd: &StoreCommand,
) -> Result<(Value, String), String> {
    use StoreCommand::*;
    match cmd {
        Status { events } => {
            let (nd, ed, seq) = (
                s.node_query(NodeQuery { limit: Some(200), ..Default::default() })?,
                s.edge_list(None, None)?,
                s.head_seq()?,
            );
            let lim = (*events).min(500);
            let evs = s.events_since(seq.saturating_sub(lim as u64), Some(lim))?;
            let t = format!(
                "store={} head_seq={} nodes={} edges={}",
                path.display(),
                seq,
                nd.len(),
                ed.len()
            );
            Ok((
                json!({ "store_path": path.display().to_string(), "head_seq": seq, "nodes": nd, "edges": ed, "recent_events": evs }),
                t,
            ))
        }
        Node { action: Nc::Put { id, tags, body, expected_version } } => {
            let n = s.node_put(
                c,
                NodePutReq {
                    id: opt(id),
                    tags: tags.clone(),
                    body: pj("--body", body)?,
                    expected_version: *expected_version,
                },
            )?;
            Ok((
                json!({ "node": n }),
                format!("node {} [{}] v{} owner={}", n.id, n.tags.join(","), n.version, n.owner),
            ))
        }
        Node { action: Nc::Get { id } } => {
            let id = req("--id", id)?;
            let n = s.node_get(&id)?.ok_or_else(|| format!("node '{id}' not found"))?;
            Ok((json!({ "node": n }), node_line(&n)))
        }
        Node { action: Nc::Query { owner, tags, any_tags, exclude_tags, limit } } => {
            let ns = s.node_query(NodeQuery {
                owner: opt(owner),
                tags: tags.clone(),
                any_tags: any_tags.clone(),
                exclude_tags: exclude_tags.clone(),
                limit: Some((*limit).clamp(1, 500)),
            })?;
            Ok((json!({ "nodes": ns }), lines(&ns, node_line)))
        }
        Node { action: Nc::Tag { id, tags, expected_version } } => {
            let id = req("--id", id)?;
            let n = s.node_add_tags(c, &id, tags.clone(), *expected_version)?;
            Ok((json!({ "node": n }), node_line(&n)))
        }
        Node { action: Nc::Untag { id, tags, expected_version } } => {
            let id = req("--id", id)?;
            let n = s.node_remove_tags(c, &id, tags.clone(), *expected_version)?;
            Ok((json!({ "node": n }), node_line(&n)))
        }
        Node { action: Nc::Delete { id, expected_version } } => {
            let id = req("--id", id)?;
            Ok(del_out(id.clone(), s.node_delete(c, &id, *expected_version)?))
        }
        Edge { action: Ec::Add { src, dst, kind } } => {
            let h = Handle::parse(dst)?;
            let e = match kind.as_deref() {
                Some(k) => s.edge_put_kind(c, &req("--src", src)?, &h, k)?,
                None => s.edge_put(c, &req("--src", src)?, &h)?,
            };
            let suffix = if e.kind.is_empty() { String::new() } else { format!(" [{}]", e.kind) };
            Ok((json!({ "edge": e }), format!("edge added {} -> {}{suffix}", e.src, e.dst)))
        }
        Edge { action: Ec::Remove { src, dst, kind } } => {
            let (src, h) = (req("--src", src)?, Handle::parse(dst)?);
            let rm = match kind.as_deref() {
                Some(k) => s.edge_delete_kind(c, &src, &h, k)?,
                None => s.edge_delete(c, &src, &h)?,
            };
            let d = h.as_str();
            Ok((
                json!({ "src": src, "dst": d, "kind": kind.as_deref().unwrap_or(""), "removed": rm }),
                format!("removed={rm} {src} -> {d}"),
            ))
        }
        Edge { action: Ec::List { src, dst, kind } } => {
            let es = s.edge_list_kind(opt(src).as_deref(), opt(dst).as_deref(), opt(kind).as_deref())?;
            Ok((
                json!({ "edges": es }),
                lines(&es, |e| {
                    if e.kind.is_empty() {
                        format!("{} -> {}", e.src, e.dst)
                    } else {
                        format!("{} -[{}]-> {}", e.src, e.kind, e.dst)
                    }
                }),
            ))
        }
        Commit { preconditions, ops } => {
            let ps: Vec<_> = serde_json::from_str(preconditions)
                .map_err(|e| format!("invalid --preconditions JSON: {e}"))?;
            let os: Vec<CommitOp> =
                serde_json::from_str(ops).map_err(|e| format!("invalid --ops JSON: {e}"))?;
            let r = s.commit_as(c, &ps, &os).map_err(|e| e.to_string())?;
            let t = format!(
                "committed head_seq={} nodes={} edges={} events={}",
                r.head_seq,
                r.nodes.len(),
                r.edges.len(),
                r.events.len()
            );
            Ok((serde_json::to_value(&r).map_err(|e| e.to_string())?, t))
        }
        EventEmit { kind, target, payload } => {
            let ev = s.emit_event(
                c,
                &req("--kind", kind)?,
                &req("--target", target)?,
                Some(pj("--payload", payload)?),
            )?;
            Ok((json!({ "event": ev }), format!("event #{} {} -> {}", ev.seq, ev.kind, ev.target)))
        }
        Tail { .. } | Compact { .. } => unreachable!(),
    }
}
fn main() -> Result<(), String> {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return Ok(());
    }
    tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?.block_on(async {
        let cli = StoreCli::parse();
        let path = resolve_configured_store_path(cli.store.as_deref(), resolve_config_path(cli.config.as_deref()).as_deref())?;
        let p = cli.principal.as_deref().map(|r| req("--principal", r)).transpose()?;
        let caller = match p {
            Some(raw) => Caller::from_external(&raw)?,
            None => Caller::human_owner(),
        };
        if let StoreCommand::Compact {
            event_kind,
            target_prefix,
            keep_latest_per_target,
            prune_nodes,
            purge_deleted_nodes,
            purge_orphan_edges,
            drop_empty_tables,
            no_vacuum,
            dry_run,
        } = &cli.command
        {
            if !caller.is_human() && !caller.is_store() {
                return Err("permission denied: compact requires a human principal".into());
            }
            let r = compact_sqlite_store(
                &path,
                &CompactOptions {
                    event_kind: event_kind.clone(),
                    target_prefix: target_prefix.clone(),
                    keep_latest_per_target: *keep_latest_per_target,
                    prune_node_ids: prune_nodes.clone(),
                    purge_deleted_nodes: *purge_deleted_nodes,
                    purge_orphan_edges: *purge_orphan_edges,
                    drop_empty_tables: drop_empty_tables.clone(),
                    vacuum: !*no_vacuum,
                    dry_run: *dry_run,
                },
            )?;
            let t = format!(
                "compact{} store={} nodes={}->{} (deleted={}, orphan_tags={}) edges_deleted={} events={}->{} (deleted={}) tables_dropped={:?} bytes={}->{} wal={}->{} vacuumed={} wal_busy={}",
                if r.dry_run { " [dry-run]" } else { "" },
                path.display(),
                r.nodes_before,
                r.nodes_after,
                r.nodes_deleted,
                r.orphan_tag_index_deleted,
                r.edges_deleted,
                r.events_before,
                r.events_after,
                r.events_deleted,
                r.tables_dropped,
                r.db_bytes_before,
                r.db_bytes_after,
                r.wal_bytes_before,
                r.wal_bytes_after,
                r.vacuumed,
                r.wal_checkpoint_busy
            );
            return out(cli.json, &json!({ "compact": r }), &t);
        }
        let (s, c, j) = (
            impromptu_store::open_sqlite_store(&path)?,
            caller,
            cli.json,
        );
        let StoreCommand::Tail { since, limit, follow } = &cli.command else {
            let (val, txt) = dispatch(&s, &c, &path, &cli.command)?;
            return out(j, &val, &txt);
        };
        let (mut cursor, batch) = (*since, (*limit).clamp(1, 5000));
        #[cfg(unix)]
        let term = follow
            .then(|| tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok())
            .flatten();
        let mut sub = follow.then(|| s.subscribe_all()).transpose()?;
        let shutdown = async move {
            #[cfg(unix)]
            if let Some(mut sig) = term {
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = sig.recv() => {} }
                return;
            }
            let _ = tokio::signal::ctrl_c().await;
        };
        tokio::pin!(shutdown);
        loop {
            let events = s.events_since(cursor, Some(batch))?;
            for ev in &events { out(j, &if j { json!(ev) } else { Value::Null }, &ev_line(ev))?; cursor = ev.seq; }
            if events.len() == batch { continue; }
            let Some(ref mut rx) = sub else { return Ok(()); };
            tokio::select! { _ = &mut shutdown => return Ok(()), r = rx.recv() => if r.is_none() { return Ok(()); } }
        }
    })
}

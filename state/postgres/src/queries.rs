//! Transactional read, metadata cursor, and idempotency-dedupe SQL helpers for [`super::PostgresBackend`].

use super::*;
use impromptu_core::state::{
    normalize_tag, parse_table_rev_meta, EventQuery, IncomingSummary, IncomingTreeItem,
    NodeOrderBy, OutEdgeTargetFilter, TagExclusion, TaggedPageItem, STORE_META_TABLE_REV_PREFIX,
};

const INCOMING_FRONTIER_CHUNK: usize = 256;
const INCOMING_FRONTIER_MAX_ROWS: usize = 10_000;
const EVENTS_QUERY_PAGE_CAP: usize = 1_000;
const INLINE_EVENT_TARGETS_LIMIT: usize = 16;

struct NormalizedSummarySpec {
    kinds: Vec<String>,
    exclusion: TagExclusion,
    max_owners: usize,
    max_descendants: usize,
}

struct NormalizedTaggedPage {
    tag: String,
    req_tags: Vec<String>,
    exclusion: TagExclusion,
    excl_kinds: Vec<String>,
    excl_tagged: Vec<OutEdgeTargetFilter>,
    before_ts: Option<i64>,
    before_id: Option<String>,
    limit: usize,
    include_out_edges: bool,
    include_tag_entries: bool,
    summary: Option<NormalizedSummarySpec>,
}

struct IncomingBfsSpec<'a> {
    edges_tbl: &'a str,
    nodes_tbl: &'a str,
    scope: &'a str,
    kinds: &'a [String],
    exclusion: &'a TagExclusion,
    max_nodes: usize,
}

fn normalize_edge_kinds(raw: &[String]) -> Result<Vec<String>, String> {
    let mut set = BTreeSet::new();
    for k in raw {
        set.insert(validate_edge_kind(Some(k))?);
    }
    Ok(set.into_iter().collect())
}

fn validate_page_cursor(
    before_ts: Option<i64>,
    before_id: Option<&str>,
) -> Result<(Option<i64>, Option<String>), String> {
    let bid = opt_trimmed(before_id);
    if before_ts.is_none() && bid.is_some() {
        return Err("before_id requires before_ts".into());
    }
    if let Some(ref id) = bid {
        reject_nul_text(id)?;
    }
    Ok((before_ts, bid))
}

fn is_before_page_cursor(
    ts: i64,
    id: &str,
    before_ts: Option<i64>,
    before_id: Option<&str>,
) -> bool {
    match before_ts {
        None => true,
        Some(bts) => ts < bts || (ts == bts && before_id.is_some_and(|bid| id < bid)),
    }
}

fn append_node_tag_exclusion_sql(sql: &mut String, params: &mut Vec<PgValue>, excl: &TagExclusion) {
    let mut flat_excl: BTreeSet<String> = excl.exclude_tags.iter().cloned().collect();
    if excl.unless_tag.is_none() {
        flat_excl.extend(excl.conditional_exclude_tags.iter().cloned());
    }
    if !flat_excl.is_empty() {
        params.push(PgValue::text_array(flat_excl.into_iter().collect()));
        sql.push_str(&format!(" AND NOT (n.tags && ${})", params.len()));
    }
    if let Some(ref unless) = excl.unless_tag {
        if !excl.conditional_exclude_tags.is_empty() {
            params.push(PgValue::text(unless));
            let u_p = params.len();
            params.push(PgValue::text_array(excl.conditional_exclude_tags.clone()));
            let c_p = params.len();
            sql.push_str(&format!(
                " AND (${u_p}::TEXT = ANY(n.tags) OR NOT (n.tags && ${c_p}))"
            ));
        }
    }
}

fn append_out_edge_exclusions_sql(
    sql: &mut String,
    params: &mut Vec<PgValue>,
    edges_tbl: &str,
    nodes_tbl: &str,
    excl_kinds: &[String],
    excl_tagged: &[OutEdgeTargetFilter],
) {
    if !excl_kinds.is_empty() {
        params.push(PgValue::text_array(excl_kinds.to_vec()));
        let kp = params.len();
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM {edges_tbl} ek \
             INNER JOIN {nodes_tbl} pk ON pk.scope = $1 AND pk.id = substr(ek.dst, 6) AND NOT pk.deleted \
             WHERE ek.scope = $1 AND ek.src = n.id \
             AND starts_with(ek.dst, 'node:') AND length(ek.dst) > 5 \
             AND ek.dst <> 'node:' || n.id AND ek.kind = ANY(${kp}))"
        ));
    }
    for (idx, f) in excl_tagged.iter().enumerate() {
        params.push(PgValue::text_array(f.kinds.clone()));
        let kp = params.len();
        params.push(PgValue::text_array(f.target_any_tags.clone()));
        let ap = params.len();
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM {edges_tbl} et{idx} \
             INNER JOIN {nodes_tbl} pt{idx} ON pt{idx}.scope = $1 AND pt{idx}.id = substr(et{idx}.dst, 6) AND NOT pt{idx}.deleted \
             WHERE et{idx}.scope = $1 AND et{idx}.src = n.id \
             AND starts_with(et{idx}.dst, 'node:') AND length(et{idx}.dst) > 5 \
             AND et{idx}.dst <> 'node:' || n.id AND et{idx}.kind = ANY(${kp}) \
             AND pt{idx}.tags && ${ap}"
        ));
        if !f.target_exclude_tags.is_empty() {
            params.push(PgValue::text_array(f.target_exclude_tags.clone()));
            sql.push_str(&format!(" AND NOT (pt{idx}.tags && ${})", params.len()));
        }
        sql.push(')');
    }
}

async fn load_tag_entries_by_node_tx(
    tx: &mut dyn PgTx,
    idx_tbl: &str,
    scope: &str,
    ids: &[String],
) -> Result<BTreeMap<String, Vec<NodeTagEntry>>, ReadTxFailure> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let sql = format!(
        "SELECT i.tag, i.node_id, i.source, i.created_at \
         FROM {idx_tbl} i \
         WHERE i.scope = $1 AND i.node_id = ANY($2) \
         ORDER BY i.created_at DESC, i.node_id COLLATE \"C\" DESC, i.tag COLLATE \"C\" ASC"
    );
    let rows = tx
        .query(
            &sql,
            &[PgValue::text(scope), PgValue::text_array(ids.to_vec())],
        )
        .await?;
    let mut out: BTreeMap<String, Vec<NodeTagEntry>> = BTreeMap::new();
    for r in &rows {
        let entry = NodeTagEntry {
            tag: r.get_text(0)?,
            node_id: r.get_text(1)?,
            source: r.get_text(2)?,
            created_at: r.get_i64(3)?,
        };
        out.entry(entry.node_id.clone()).or_default().push(entry);
    }
    Ok(out)
}

async fn load_out_edges_by_src_tx(
    tx: &mut dyn PgTx,
    edges_tbl: &str,
    scope: &str,
    ids: &[String],
) -> Result<BTreeMap<String, Vec<Edge>>, ReadTxFailure> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let sql = format!(
        "SELECT src, dst, kind, created_at FROM {edges_tbl} \
         WHERE scope = $1 AND src = ANY($2) \
         ORDER BY created_at ASC, src COLLATE \"C\" ASC, dst COLLATE \"C\" ASC, kind COLLATE \"C\" ASC"
    );
    let rows = tx
        .query(
            &sql,
            &[PgValue::text(scope), PgValue::text_array(ids.to_vec())],
        )
        .await?;
    let mut out: BTreeMap<String, Vec<Edge>> = BTreeMap::new();
    for r in &rows {
        let edge = Edge {
            src: r.get_text(0)?,
            dst: r.get_text(1)?,
            kind: r.get_text(2)?,
            created_at: r.get_i64(3)?,
        };
        out.entry(edge.src.clone()).or_default().push(edge);
    }
    Ok(out)
}

/// Builds the bounded `LATERAL` incoming-edge frontier SQL over `idx_edges_incoming_chrono`,
/// returning `(sql, params, inner_limit_idx, outer_limit_idx)` without fetching node `body` JSONB.
fn build_incoming_frontier_query(
    spec: &IncomingBfsSpec<'_>,
) -> (String, Vec<PgValue>, usize, usize) {
    let mut sql = format!(
        "SELECT f.ord, e.src, e.dst, e.kind, e.created_at, e.owner \
         FROM unnest($2::TEXT[]) WITH ORDINALITY AS f(dst, ord) \
         CROSS JOIN LATERAL (\
         SELECT e.src, e.dst, e.kind, e.created_at, n.owner FROM {edges} e \
         INNER JOIN {nodes} n ON n.scope = e.scope AND n.id = e.src \
         WHERE e.scope = $1 AND e.dst = f.dst AND e.kind = ANY($3) \
         AND e.dst <> 'node:' || e.src AND NOT (e.src = ANY($4)) AND NOT n.deleted",
        edges = spec.edges_tbl,
        nodes = spec.nodes_tbl,
    );
    let mut params = vec![
        PgValue::text(spec.scope),
        PgValue::text_array(Vec::new()),
        PgValue::text_array(spec.kinds.to_vec()),
        PgValue::text_array(Vec::new()),
    ];
    append_node_tag_exclusion_sql(&mut sql, &mut params, spec.exclusion);
    if spec.kinds.len() > 1 {
        sql.push_str(&format!(
            " AND NOT EXISTS (SELECT 1 FROM {edges} ep \
             WHERE ep.scope = $1 AND ep.src = e.src AND ep.dst = e.dst AND ep.kind = ANY($3) \
             AND (ep.created_at < e.created_at \
             OR (ep.created_at = e.created_at AND ep.kind COLLATE \"C\" < e.kind COLLATE \"C\")))",
            edges = spec.edges_tbl,
        ));
    }
    let inner_idx = params.len();
    params.push(PgValue::int64(0));
    let outer_idx = params.len();
    params.push(PgValue::int64(0));
    // Omit NULLS FIRST on NOT NULL columns so idx_edges_incoming_chrono stays presorted on
    // created_at ASC while COLLATE "C" enforces binary tie-breaks across database locales.
    sql.push_str(&format!(
        " ORDER BY e.created_at ASC, e.src COLLATE \"C\" ASC, e.kind COLLATE \"C\" ASC LIMIT ${}\
         ) e ORDER BY f.ord ASC, e.created_at ASC, e.src COLLATE \"C\" ASC, e.kind COLLATE \"C\" ASC LIMIT ${}",
        inner_idx + 1,
        outer_idx + 1,
    ));
    (sql, params, inner_idx, outer_idx)
}

/// Traverses the non-excluded incoming-edge subtree rooted at `root_id` in exact
/// `default_query_incoming_tree` BFS order using bounded `LATERAL` index scans over
/// `idx_edges_incoming_chrono`, returning `(edge, owner)` without fetching node `body` JSONB.
async fn collect_incoming_bfs_tx(
    tx: &mut dyn PgTx,
    spec: &IncomingBfsSpec<'_>,
    root_id: &str,
) -> Result<Vec<(Edge, String)>, ReadTxFailure> {
    if spec.kinds.is_empty() {
        return Ok(Vec::new());
    }
    let (sql, mut params, inner_idx, outer_idx) = build_incoming_frontier_query(spec);

    let mut visited = BTreeSet::new();
    visited.insert(root_id.to_string());
    let mut frontier = vec![root_id.to_string()];
    let mut out = Vec::new();

    while !frontier.is_empty() && out.len() < spec.max_nodes {
        let mut cursor = 0usize;
        let mut next_frontier = Vec::new();
        while cursor < frontier.len() && out.len() < spec.max_nodes {
            let rem = spec.max_nodes - out.len();
            let chunk_end = (cursor + INCOMING_FRONTIER_CHUNK).min(frontier.len());
            let outer_lim = rem.saturating_mul(2).clamp(rem, INCOMING_FRONTIER_MAX_ROWS);
            params[1] = PgValue::text_array(
                frontier[cursor..chunk_end]
                    .iter()
                    .map(|id| format!("node:{id}"))
                    .collect(),
            );
            params[3] = PgValue::text_array(visited.iter().cloned().collect());
            params[inner_idx] = PgValue::int64(i64::try_from(rem).unwrap_or(i64::MAX));
            params[outer_idx] = PgValue::int64(i64::try_from(outer_lim).unwrap_or(i64::MAX));

            let rows = tx.query(&sql, &params).await?;
            let row_count = rows.len();
            let mut last_ord = 0usize;
            for r in &rows {
                last_ord = usize::try_from(r.get_u64(0)?).unwrap_or(0);
                if out.len() >= spec.max_nodes {
                    break;
                }
                let src = r.get_text(1)?;
                if !visited.insert(src.clone()) {
                    continue;
                }
                let edge = Edge {
                    src: src.clone(),
                    dst: r.get_text(2)?,
                    kind: r.get_text(3)?,
                    created_at: r.get_i64(4)?,
                };
                let owner = r.get_text(5)?;
                next_frontier.push(src);
                out.push((edge, owner));
            }
            if out.len() >= spec.max_nodes {
                break;
            }
            // Each parent yields distinct srcs absent from the pre-query visited set, so hitting
            // outer_lim without reaching max_nodes implies last_ord >= 2 (same-level diamond
            // overlap); resume at last_ord with the updated visited set to guarantee progress.
            if row_count == outer_lim && last_ord >= 2 {
                cursor = (cursor + last_ord - 1).min(chunk_end);
            } else {
                cursor = chunk_end;
            }
        }
        frontier = next_frontier;
    }
    Ok(out)
}

async fn fetch_depth1_incoming_batched(
    tx: &mut dyn PgTx,
    bfs: &IncomingBfsSpec<'_>,
    active_roots: &[String],
    max_rows: usize,
) -> Result<BTreeMap<String, Vec<(Edge, String)>>, ReadTxFailure> {
    let (sql, mut params, inner_idx, outer_idx) = build_incoming_frontier_query(bfs);
    let outer_lim = max_rows.max(bfs.max_nodes);
    params[inner_idx] = PgValue::int64(i64::try_from(bfs.max_nodes).unwrap_or(i64::MAX));
    params[outer_idx] = PgValue::int64(i64::try_from(outer_lim).unwrap_or(i64::MAX));
    let mut depth1: BTreeMap<String, Vec<(Edge, String)>> = BTreeMap::new();
    let mut cursor = 0usize;
    while cursor < active_roots.len() {
        let chunk_end = (cursor + INCOMING_FRONTIER_CHUNK).min(active_roots.len());
        params[1] = PgValue::text_array(
            active_roots[cursor..chunk_end]
                .iter()
                .map(|id| format!("node:{id}"))
                .collect(),
        );
        let rows = tx.query(&sql, &params).await?;
        let row_count = rows.len();
        let last_ord = match rows.last() {
            Some(r) => usize::try_from(r.get_u64(0)?).unwrap_or(0),
            None => 0,
        };
        // If `outer_lim` cut off mid-chunk at `last_ord >= 2`, discard `last_ord`'s partial rows
        // and resume from it. When `last_ord == 1`, `outer_lim >= bfs.max_nodes` guarantees
        // root `cursor` already received all `bfs.max_nodes` depth-1 rows; advance by 1.
        let truncated_ord = (row_count == outer_lim && last_ord >= 2).then_some(last_ord);
        for r in &rows {
            let ord = usize::try_from(r.get_u64(0)?).unwrap_or(0);
            if truncated_ord == Some(ord) || ord == 0 {
                continue;
            }
            let Some(root_id) = active_roots.get(cursor + ord - 1) else {
                continue;
            };
            let edge = Edge {
                src: r.get_text(1)?,
                dst: r.get_text(2)?,
                kind: r.get_text(3)?,
                created_at: r.get_i64(4)?,
            };
            let owner = r.get_text(5)?;
            depth1
                .entry(root_id.clone())
                .or_default()
                .push((edge, owner));
        }
        if row_count == outer_lim {
            cursor = if last_ord >= 2 {
                (cursor + last_ord - 1).min(chunk_end)
            } else {
                (cursor + 1).min(chunk_end)
            };
        } else {
            cursor = chunk_end;
        }
    }
    Ok(depth1)
}

async fn load_incoming_summaries_tx(
    tx: &mut dyn PgTx,
    edges_tbl: &str,
    nodes_tbl: &str,
    scope: &str,
    picked_ids: &[String],
    summary: &NormalizedSummarySpec,
) -> Result<BTreeMap<String, IncomingSummary>, ReadTxFailure> {
    if summary.kinds.is_empty() || picked_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let dsts: Vec<String> = picked_ids.iter().map(|id| format!("node:{id}")).collect();
    let probe_sql = format!(
        "SELECT f.dst FROM unnest($2::TEXT[]) AS f(dst) \
         WHERE EXISTS (SELECT 1 FROM {edges_tbl} e \
         WHERE e.scope = $1 AND e.dst = f.dst AND e.kind = ANY($3) AND e.dst <> 'node:' || e.src)"
    );
    let probe_rows = tx
        .query(
            &probe_sql,
            &[
                PgValue::text(scope),
                PgValue::text_array(dsts),
                PgValue::text_array(summary.kinds.clone()),
            ],
        )
        .await?;
    let mut active_roots = Vec::with_capacity(probe_rows.len());
    let mut seen_roots = BTreeSet::new();
    for r in &probe_rows {
        let dst = r.get_text(0)?;
        if let Some(root_id) = dst.strip_prefix("node:") {
            if seen_roots.insert(root_id.to_string()) {
                active_roots.push(root_id.to_string());
            }
        }
    }
    if active_roots.is_empty() {
        return Ok(BTreeMap::new());
    }
    let bfs = IncomingBfsSpec {
        edges_tbl,
        nodes_tbl,
        scope,
        kinds: &summary.kinds,
        exclusion: &summary.exclusion,
        max_nodes: summary.max_descendants,
    };

    // Batch depth-1 children across all active roots (up to `max_descendants` per root), then
    // probe only unsaturated depth-1 children for depth-2 edges so flat threads avoid the
    // 2*N per-root BFS loop. Only roots with a nested child fall back to `collect_incoming_bfs_tx`.
    let depth1 =
        fetch_depth1_incoming_batched(tx, &bfs, &active_roots, INCOMING_FRONTIER_MAX_ROWS).await?;

    let mut child_ids = BTreeSet::new();
    for children in depth1.values() {
        if children.len() < summary.max_descendants {
            for (e, _) in children {
                child_ids.insert(e.src.clone());
            }
        }
    }
    let mut nested_children = BTreeSet::new();
    if !child_ids.is_empty() {
        let child_vec: Vec<String> = child_ids.into_iter().collect();
        for chunk in child_vec.chunks(INCOMING_FRONTIER_CHUNK) {
            let child_dsts: Vec<String> = chunk.iter().map(|id| format!("node:{id}")).collect();
            let hit_rows = tx
                .query(
                    &probe_sql,
                    &[
                        PgValue::text(scope),
                        PgValue::text_array(child_dsts),
                        PgValue::text_array(summary.kinds.clone()),
                    ],
                )
                .await?;
            for r in &hit_rows {
                let dst = r.get_text(0)?;
                if let Some(cid) = dst.strip_prefix("node:") {
                    nested_children.insert(cid.to_string());
                }
            }
        }
    }

    let mut out = BTreeMap::new();
    for (root_id, children) in depth1 {
        let needs_bfs = children.len() < summary.max_descendants
            && children
                .iter()
                .any(|(e, _)| nested_children.contains(&e.src));
        let mut desc = if needs_bfs {
            collect_incoming_bfs_tx(tx, &bfs, &root_id).await?
        } else {
            children
        };
        if desc.is_empty() {
            continue;
        }
        desc.sort_by(|(ea, _), (eb, _)| {
            ea.created_at
                .cmp(&eb.created_at)
                .then_with(|| ea.src.cmp(&eb.src))
        });
        let mut owners = Vec::new();
        for (_, owner) in &desc {
            if owners.len() >= summary.max_owners {
                break;
            }
            if !owner.is_empty() && !owners.contains(owner) {
                owners.push(owner.clone());
            }
        }
        let last = desc.last().map(|(e, _)| (e.created_at, e.src.clone()));
        out.insert(
            root_id,
            IncomingSummary {
                count: desc.len(),
                last_created_at: last.as_ref().map(|(ts, _)| *ts),
                last_id: last.map(|(_, id)| id),
                owners,
            },
        );
    }
    Ok(out)
}

pub(crate) async fn read_tagged_page(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    req: &TaggedPageQuery,
) -> Result<TaggedPageResult, String> {
    let (before_ts, before_id) = validate_page_cursor(req.before_ts, req.before_id.as_deref())?;
    let tag = normalize_tag(&req.tag)?;
    let mut req_tags = normalize_filter_tags(&req.require_tags)?;
    req_tags.retain(|t| t != &tag);
    let exclusion = req.exclusion.normalized()?;
    if exclusion
        .exclude_tags
        .iter()
        .any(|t| t == &tag || req_tags.contains(t))
    {
        return Ok(TaggedPageResult {
            exhausted: true,
            ..Default::default()
        });
    }
    let excl_kinds = normalize_edge_kinds(&req.exclude_out_edge_kinds)?;
    let excl_tagged: Vec<OutEdgeTargetFilter> = req
        .exclude_out_edge_to_tagged
        .iter()
        .map(OutEdgeTargetFilter::normalized)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|f| !f.kinds.is_empty() && !f.target_any_tags.is_empty())
        .collect();
    let summary = match &req.incoming_summary {
        Some(s) => Some(NormalizedSummarySpec {
            kinds: normalize_edge_kinds(&s.edge_kinds)?,
            exclusion: s.exclusion.normalized()?,
            max_owners: s.max_owners.min(16),
            max_descendants: s.max_descendants.unwrap_or(2000).clamp(1, 10_000),
        }),
        None => None,
    };
    let norm = NormalizedTaggedPage {
        tag,
        req_tags,
        exclusion,
        excl_kinds,
        excl_tagged,
        before_ts,
        before_id,
        limit: req.limit.unwrap_or(100).clamp(1, 500),
        include_out_edges: req.include_out_edges,
        include_tag_entries: req.include_tag_entries,
        summary,
    };
    let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let edges_tbl = qualify_table(pg_schema, "edges")?;

    let mut sql = format!(
        "SELECT n.id, n.tags, n.owner, n.body, n.version, n.updated_at, n.deleted, i.created_at \
         FROM {idx_tbl} i \
         INNER JOIN {nodes_tbl} n ON n.scope = i.scope AND n.id = i.node_id \
         WHERE i.scope = $1 AND i.tag = $2 AND NOT n.deleted"
    );
    let mut params = vec![PgValue::text(scope), PgValue::text(&norm.tag)];
    if let Some(bts) = norm.before_ts {
        params.push(PgValue::int64(bts));
        let ts_p = params.len();
        if let Some(ref bid) = norm.before_id {
            params.push(PgValue::text(bid));
            let id_p = params.len();
            sql.push_str(&format!(
                " AND i.created_at <= ${ts_p} \
                 AND (i.created_at < ${ts_p} OR i.node_id COLLATE \"C\" < ${id_p})"
            ));
        } else {
            sql.push_str(&format!(" AND i.created_at < ${ts_p}"));
        }
    }
    if !norm.req_tags.is_empty() {
        params.push(PgValue::text_array(norm.req_tags.clone()));
        sql.push_str(&format!(" AND n.tags @> ${}", params.len()));
    }
    append_node_tag_exclusion_sql(&mut sql, &mut params, &norm.exclusion);
    append_out_edge_exclusions_sql(
        &mut sql,
        &mut params,
        &edges_tbl,
        &nodes_tbl,
        &norm.excl_kinds,
        &norm.excl_tagged,
    );
    let want = i64::try_from(norm.limit + 1).unwrap_or(501);
    params.push(PgValue::int64(want));
    // Omit NULLS LAST on NOT NULL columns so idx_node_tag_index_feed stays presorted on
    // created_at DESC while COLLATE "C" enforces binary tie-breaks across database locales.
    sql.push_str(&format!(
        " ORDER BY i.created_at DESC, i.node_id COLLATE \"C\" DESC LIMIT ${}",
        params.len()
    ));

    retry_read_tx("query_tagged_page", || async {
        let needs_hydration =
            norm.include_out_edges || norm.include_tag_entries || norm.summary.is_some();
        if !needs_hydration {
            let mut exec = QueryExec::Driver(driver);
            let rows = exec.query(&sql, &params).await?;
            let exhausted = rows.len() <= norm.limit;
            let take = rows.len().min(norm.limit);
            let mut items = Vec::with_capacity(take);
            for r in &rows[..take] {
                items.push(TaggedPageItem {
                    created_at: r.get_i64(7)?,
                    node: row_to_node(r)?,
                    out_edges: Vec::new(),
                    tag_entries: Vec::new(),
                    incoming_summary: None,
                });
            }
            let next_before_ts = items.last().map(|it| it.created_at);
            let next_before_id = items.last().map(|it| it.node.id.clone());
            return Ok(TaggedPageResult {
                items,
                exhausted,
                next_before_ts,
                next_before_id,
            });
        }
        let mut tx = driver.begin_tx(PgIsolation::RepeatableRead).await?;
        let rows = tx.query(&sql, &params).await?;
        let exhausted = rows.len() <= norm.limit;
        let take = rows.len().min(norm.limit);
        let mut picked = Vec::with_capacity(take);
        for r in &rows[..take] {
            picked.push((r.get_i64(7)?, row_to_node(r)?));
        }
        let next_before_ts = picked.last().map(|(ts, _)| *ts);
        let next_before_id = picked.last().map(|(_, n)| n.id.clone());
        let picked_ids: Vec<String> = picked.iter().map(|(_, n)| n.id.clone()).collect();
        let mut edges_by_src = if norm.include_out_edges {
            load_out_edges_by_src_tx(tx.as_mut(), &edges_tbl, scope, &picked_ids).await?
        } else {
            BTreeMap::new()
        };
        let mut tags_by_id = if norm.include_tag_entries {
            load_tag_entries_by_node_tx(tx.as_mut(), &idx_tbl, scope, &picked_ids).await?
        } else {
            BTreeMap::new()
        };
        let mut summaries = match &norm.summary {
            Some(s) => {
                load_incoming_summaries_tx(
                    tx.as_mut(),
                    &edges_tbl,
                    &nodes_tbl,
                    scope,
                    &picked_ids,
                    s,
                )
                .await?
            }
            None => BTreeMap::new(),
        };
        tx.commit().await?;
        let items = picked
            .into_iter()
            .map(|(created_at, node)| TaggedPageItem {
                out_edges: edges_by_src.remove(&node.id).unwrap_or_default(),
                tag_entries: tags_by_id.remove(&node.id).unwrap_or_default(),
                incoming_summary: summaries.remove(&node.id),
                created_at,
                node,
            })
            .collect();
        Ok(TaggedPageResult {
            items,
            exhausted,
            next_before_ts,
            next_before_id,
        })
    })
    .await
}

pub(crate) async fn read_incoming_tree(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    req: &IncomingTreeQuery,
) -> Result<IncomingTreeResult, String> {
    let root_id = validate_id("root id", &req.root_id)?.to_string();
    let kinds = normalize_edge_kinds(&req.edge_kinds)?;
    let exclusion = req.exclusion.normalized()?;
    let (before_ts, before_id) = validate_page_cursor(req.before_ts, req.before_id.as_deref())?;
    if kinds.is_empty() && !req.include_tag_entries {
        return Ok(IncomingTreeResult::default());
    }
    let lim = req.limit.unwrap_or(100).clamp(1, 500);
    let max_nodes = req.max_nodes.unwrap_or(2000).clamp(1, 10_000);
    let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let edges_tbl = qualify_table(pg_schema, "edges")?;
    let hydrate_sql = format!(
        "SELECT id, tags, owner, body, version, updated_at, deleted \
         FROM {nodes_tbl} WHERE scope = $1 AND id = ANY($2) AND NOT deleted"
    );

    retry_read_tx("query_incoming_tree", || async {
        let mut tx = driver.begin_tx(PgIsolation::RepeatableRead).await?;
        let bfs = IncomingBfsSpec {
            edges_tbl: &edges_tbl,
            nodes_tbl: &nodes_tbl,
            scope,
            kinds: &kinds,
            exclusion: &exclusion,
            max_nodes,
        };
        let mut all = collect_incoming_bfs_tx(tx.as_mut(), &bfs, &root_id).await?;
        all.retain(|(e, _)| {
            is_before_page_cursor(e.created_at, &e.src, before_ts, before_id.as_deref())
        });
        all.sort_by(|(ea, _), (eb, _)| {
            ea.created_at
                .cmp(&eb.created_at)
                .then_with(|| ea.src.cmp(&eb.src))
        });
        let has_more = all.len() > lim;
        let start = all.len().saturating_sub(lim);
        let page_edges: Vec<Edge> = all.drain(start..).map(|(e, _)| e).collect();
        let mut items = Vec::with_capacity(page_edges.len());
        if !page_edges.is_empty() {
            let ids: Vec<String> = page_edges.iter().map(|e| e.src.clone()).collect();
            let rows = tx
                .query(
                    &hydrate_sql,
                    &[PgValue::text(scope), PgValue::text_array(ids)],
                )
                .await?;
            let mut nodes_by_id = HashMap::with_capacity(rows.len());
            for r in &rows {
                let node = row_to_node(r)?;
                nodes_by_id.insert(node.id.clone(), node);
            }
            for edge in page_edges {
                if let Some(node) = nodes_by_id.remove(&edge.src) {
                    items.push(IncomingTreeItem { edge, node });
                }
            }
        }
        let (next_before_ts, next_before_id) = if has_more {
            match items.first() {
                Some(first) => (Some(first.edge.created_at), Some(first.node.id.clone())),
                None => (None, None),
            }
        } else {
            (None, None)
        };
        let tag_entries = if req.include_tag_entries {
            let mut ids = Vec::with_capacity(items.len() + 1);
            ids.push(root_id.clone());
            ids.extend(items.iter().map(|it| it.node.id.clone()));
            load_tag_entries_by_node_tx(tx.as_mut(), &idx_tbl, scope, &ids)
                .await?
                .into_values()
                .flatten()
                .collect()
        } else {
            Vec::new()
        };
        tx.commit().await?;
        Ok(IncomingTreeResult {
            items,
            has_more,
            next_before_ts,
            next_before_id,
            tag_entries,
        })
    })
    .await
}

pub(crate) async fn read_nodes_jsonb_contains(
    driver: &dyn PgDriver,
    nodes_tbl: &str,
    scope: &str,
    filter: Value,
    req_tags: Vec<String>,
    lim: i64,
) -> Result<Vec<Node>, String> {
    let mut sql = format!(
        "SELECT id, tags, owner, body, version, updated_at, deleted \
         FROM {nodes_tbl} WHERE scope = $1 AND NOT deleted AND body @> $2"
    );
    let mut params = vec![PgValue::text(scope), PgValue::jsonb(filter)];
    if !req_tags.is_empty() {
        params.push(PgValue::text_array(req_tags));
        sql.push_str(&format!(" AND tags @> ${}", params.len()));
    }
    params.push(PgValue::int64(lim));
    sql.push_str(&format!(
        " ORDER BY updated_at DESC, id ASC LIMIT ${}",
        params.len()
    ));
    let rows = driver.query(&sql, &params).await.map_err(String::from)?;
    rows.iter().map(row_to_node).collect()
}

pub(crate) async fn try_read_table_spec_async(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    requested: &TableSpec,
    req: StoreRead,
) -> Result<Option<StoreReadResult>, String> {
    retry_read_tx("try_read_table", || {
        let req = req.clone();
        async {
            let mut exec = QueryExec::Driver(driver);
            // Always load fresh `store_tables` (never a stale local cache) so columns added or
            // tables dropped by distributed peer writers are immediately visible without masking
            // committed values as NULL/default. PostgreSQL `READ COMMITTED` already snapshots per
            // statement, so running via autocommit `PgDriver::query` preserves identical MVCC
            // semantics while avoiding explicit `BEGIN`/`COMMIT` round-trips.
            let Some((stored, _ver)) =
                load_table_spec_exec(&mut exec, pg_schema, scope, &requested.name).await?
            else {
                return Ok(None);
            };
            let res = match req {
                StoreRead::TableGet { pk, .. } => {
                    table_get_projected_exec(&mut exec, pg_schema, scope, requested, &stored, pk)
                        .await
                        .map(StoreReadResult::TableRow)
                }
                StoreRead::TableQuery { query, .. } => table_query_projected_exec(
                    &mut exec, pg_schema, scope, requested, &stored, &query,
                )
                .await
                .map(StoreReadResult::TableRows),
                _ => {
                    return Err(ReadTxFailure::Fatal(
                        "try_read_table only supports TableGet and TableQuery".into(),
                    ));
                }
            };
            match res {
                Ok(out) => Ok(Some(out)),
                Err(ReadTxFailure::Fatal(msg)) if msg.starts_with("postgres undefined table:") => {
                    // Concurrent peer `drop_table` between catalog lookup and table scan: confirm
                    // via fresh catalog read before returning `Ok(None)`.
                    if load_table_spec_exec(&mut exec, pg_schema, scope, &requested.name)
                        .await?
                        .is_none()
                    {
                        Ok(None)
                    } else {
                        Err(ReadTxFailure::Fatal(msg))
                    }
                }
                Err(err) => Err(err),
            }
        }
    })
    .await
}

pub(crate) async fn read_table_revs_async(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    tables: &[String],
) -> Result<BTreeMap<String, u64>, String> {
    if tables.is_empty() {
        return Ok(BTreeMap::new());
    }
    let catalog_tbl = qualify_table(pg_schema, "store_tables")?;
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let sql = format!(
        "SELECT t.name, m.value \
         FROM {catalog_tbl} AS t \
         LEFT JOIN {meta_tbl} AS m \
           ON m.scope = t.scope AND m.key = '{STORE_META_TABLE_REV_PREFIX}' || t.name \
         WHERE t.scope = $1 AND t.name = ANY($2::text[])"
    );
    let params = [PgValue::text(scope), PgValue::text_array(tables.to_vec())];
    retry_read_tx("table_revs", || async {
        let rows = driver.query(&sql, &params).await?;
        let mut out = BTreeMap::new();
        for row in &rows {
            let name = row.get_text(0)?;
            let raw = row.get_opt_text(1)?;
            let rev = parse_table_rev_meta(&name, raw.as_deref())?;
            out.insert(name, rev);
        }
        Ok(out)
    })
    .await
}

pub(super) async fn load_node_for_update_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    id: &str,
) -> Result<Option<Node>, CommitTxFailure> {
    let nodes_tbl = qualify_table(pg_schema, "nodes").map_err(CommitError::Validation)?;
    let sql = format!(
        "SELECT id, tags, owner, body, version, updated_at, deleted \
         FROM {nodes_tbl} WHERE scope = $1 AND id = $2 FOR UPDATE"
    );
    let rows = tx
        .query(&sql, &[PgValue::text(scope), PgValue::text(id)])
        .await?;
    rows.first()
        .map(row_to_node)
        .transpose()
        .map_err(|e| CommitTxFailure::from(CommitError::Backend(e)))
}

pub(super) async fn current_live_node_version_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    id: &str,
) -> Result<u64, CommitTxFailure> {
    let nodes_tbl = qualify_table(pg_schema, "nodes").map_err(CommitError::Validation)?;
    let sql =
        format!("SELECT version FROM {nodes_tbl} WHERE scope = $1 AND id = $2 AND NOT deleted");
    let rows = tx
        .query(&sql, &[PgValue::text(scope), PgValue::text(id)])
        .await?;
    match rows.first() {
        Some(r) => r
            .get_u64(0)
            .map_err(|e| CommitTxFailure::from(CommitError::Backend(e))),
        None => Ok(0),
    }
}

pub(super) async fn require_table_spec_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
    cache: &mut HashMap<String, TableSpec>,
) -> Result<TableSpec, CommitTxFailure> {
    if let Some(spec) = cache.get(table) {
        return Ok(spec.clone());
    }
    let loaded = load_table_spec_tx(tx, pg_schema, scope, table).await?;
    match loaded {
        Some((spec, _)) => {
            cache.insert(table.to_string(), spec.clone());
            Ok(spec)
        }
        None => Err(CommitError::Validation(format!(
            "table '{table}' is not registered; call ensure_table first"
        ))
        .into()),
    }
}

pub(crate) async fn read_active_nodes_page(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    after_id: Option<&str>,
    limit: usize,
) -> Result<Vec<Node>, String> {
    let cap = i64::try_from(limit.clamp(1, 5000)).unwrap_or(5000);
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let mut sql = format!(
        "SELECT id, tags, owner, body, version, updated_at, deleted \
         FROM {nodes_tbl} WHERE scope = $1 AND NOT deleted"
    );
    let mut params = vec![PgValue::text(scope)];
    if let Some(cur) = after_id {
        params.push(PgValue::text(cur));
        sql.push_str(&format!(" AND id COLLATE \"C\" > ${}", params.len()));
    }
    params.push(PgValue::int64(cap));
    sql.push_str(&format!(
        " ORDER BY id COLLATE \"C\" ASC LIMIT ${}",
        params.len()
    ));
    let rows = driver.query(&sql, &params).await.map_err(String::from)?;
    rows.iter().map(row_to_node).collect()
}

/// Crate-private query executor shared between autocommit single-statement reads (`PgDriver::query`,
/// zero `BEGIN`/`COMMIT` round-trips) and active transactions (`PgTx::query`).
pub(crate) enum QueryExec<'a> {
    Driver(&'a dyn PgDriver),
    Tx(&'a mut dyn PgTx),
}

impl QueryExec<'_> {
    pub(crate) async fn query(
        &mut self,
        sql: &str,
        params: &[PgValue],
    ) -> Result<Vec<PgRow>, ReadTxFailure> {
        match self {
            Self::Driver(drv) => drv.query(sql, params).await.map_err(|err| {
                if err.is_retryable_tx() || err.is_connection_closed() {
                    ReadTxFailure::Retryable(err)
                } else {
                    ReadTxFailure::Fatal(err.to_string())
                }
            }),
            Self::Tx(tx) => tx.query(sql, params).await.map_err(ReadTxFailure::from),
        }
    }
}

pub(crate) const fn is_single_statement_read(req: &StoreRead) -> bool {
    matches!(
        req,
        StoreRead::Node { .. }
            | StoreRead::Nodes { .. }
            | StoreRead::TagCounts { .. }
            | StoreRead::NodeTagEntries { .. }
            | StoreRead::Edges { .. }
            | StoreRead::EventsSince { .. }
            | StoreRead::HeadSeq
            | StoreRead::AfterCursor
            | StoreRead::SyncMeta
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EdgeBatchDir {
    Src,
    Dst,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EdgeBatchKey {
    dir: EdgeBatchDir,
    kind: Option<String>,
}

struct NodeBatch {
    slots: Vec<(usize, String)>,
    distinct_ids: Vec<String>,
}

struct EdgeBatch {
    slots: Vec<(usize, String)>,
    distinct_endpoints: Vec<String>,
}

struct TagEntryBatch {
    slots: Vec<(usize, String, usize)>,
    distinct_ids: Vec<String>,
    max_limit: usize,
}

pub(crate) struct SnapshotReadPlan {
    total: usize,
    nodes: NodeBatch,
    edges: BTreeMap<EdgeBatchKey, EdgeBatch>,
    tag_entries: BTreeMap<Option<String>, TagEntryBatch>,
    fallback: Vec<(usize, StoreRead)>,
}

fn push_unique(seen: &mut BTreeSet<String>, out: &mut Vec<String>, val: &str) {
    if !seen.contains(val) {
        let owned = val.to_owned();
        seen.insert(owned.clone());
        out.push(owned);
    }
}

#[derive(Default)]
struct EdgeBatchAcc {
    slots: Vec<(usize, String)>,
    seen: BTreeSet<String>,
    distinct_endpoints: Vec<String>,
}

#[derive(Default)]
struct TagEntryBatchAcc {
    slots: Vec<(usize, String, usize)>,
    seen: BTreeSet<String>,
    distinct_ids: Vec<String>,
    max_limit: usize,
}

fn validate_event_query_pg(query: &EventQuery) -> Result<(), String> {
    query.validate()?;
    for clause in &query.any_of {
        for kind in &clause.kinds {
            reject_nul_text(kind)?;
        }
        for target in &clause.targets {
            reject_nul_text(target)?;
        }
        if let Some(ref pk) = clause.payload_kind {
            reject_nul_text(pk)?;
        }
    }
    Ok(())
}

/// Builds a parameterized SQL statement for `StoreRead::EventsQuery`, returning
/// `(sql, params, limit_param_idx)` where `params[1]` is `lo`, `params[2]` is `hi`,
/// and `params[limit_param_idx]` is the per-page `LIMIT` updated across pages.
fn build_events_query_sql(
    events_tbl: &str,
    scope: &str,
    lo: i64,
    hi: i64,
    page_lim: usize,
    query: &EventQuery,
) -> (String, Vec<PgValue>, usize) {
    let payload_expr = if query.omit_payload_body {
        "CASE WHEN jsonb_typeof(payload) = 'object' THEN payload - 'body' ELSE payload END"
    } else {
        "payload"
    };
    let mut params = vec![PgValue::text(scope), PgValue::int64(lo), PgValue::int64(hi)];
    let mut sql = format!(
        "SELECT seq, kind, actor, target, {payload_expr}, created_at, client_op_id \
         FROM {events_tbl} WHERE scope = $1 AND seq > $2 AND seq <= $3"
    );
    if let Some(min_ts) = query.min_created_at {
        params.push(PgValue::int64(min_ts));
        sql.push_str(&format!(" AND created_at >= ${}", params.len()));
    }
    if let Some(max_ts) = query.max_created_at {
        params.push(PgValue::int64(max_ts));
        sql.push_str(&format!(" AND created_at <= ${}", params.len()));
    }
    if !query.any_of.is_empty() {
        let mut clauses = Vec::with_capacity(query.any_of.len());
        for clause in &query.any_of {
            let mut parts = Vec::new();
            // Evaluate cheap scalar columns before JSONB payload to avoid TOAST reads.
            if !clause.kinds.is_empty() {
                params.push(PgValue::text_array(clause.kinds.clone()));
                parts.push(format!("kind = ANY(${}::TEXT[])", params.len()));
            }
            if !clause.targets.is_empty() {
                params.push(PgValue::text_array(clause.targets.clone()));
                if clause.targets.len() <= INLINE_EVENT_TARGETS_LIMIT {
                    parts.push(format!("target = ANY(${}::TEXT[])", params.len()));
                } else {
                    // Use an unnest subquery so PostgreSQL plans a hashed SubPlan
                    // instead of a linear array scan on large target lists.
                    parts.push(format!(
                        "target IN (SELECT unnest(${}::TEXT[]))",
                        params.len()
                    ));
                }
            }
            if let Some(min_ts) = clause.min_created_at {
                params.push(PgValue::int64(min_ts));
                parts.push(format!("created_at >= ${}", params.len()));
            }
            if let Some(ref pk) = clause.payload_kind {
                params.push(PgValue::text(pk));
                parts.push(format!(
                    "jsonb_typeof(payload) = 'object' \
                     AND jsonb_typeof(payload->'kind') = 'string' \
                     AND payload->>'kind' = ${}",
                    params.len()
                ));
            }
            if parts.is_empty() {
                clauses.push("TRUE".to_string());
            } else {
                clauses.push(format!("({})", parts.join(" AND ")));
            }
        }
        sql.push_str(&format!(" AND ({})", clauses.join(" OR ")));
    }
    let dir = if query.descending { "DESC" } else { "ASC" };
    params.push(PgValue::int64(i64::try_from(page_lim).unwrap_or(1_000)));
    let limit_idx = params.len() - 1;
    sql.push_str(&format!(" ORDER BY seq {dir} LIMIT ${}", params.len()));
    (sql, params, limit_idx)
}

/// Validates and groups coalescable [`StoreRead::Snapshot`] sub-reads fail-closed before executing
/// any SQL inside the `REPEATABLE READ` transaction.
pub(crate) fn plan_snapshot_reads(reads: &[StoreRead]) -> Result<SnapshotReadPlan, String> {
    let mut node_slots = Vec::new();
    let mut node_seen = BTreeSet::new();
    let mut node_distinct = Vec::new();

    let mut edge_groups: BTreeMap<EdgeBatchKey, EdgeBatchAcc> = BTreeMap::new();
    let mut tag_groups: BTreeMap<Option<String>, TagEntryBatchAcc> = BTreeMap::new();
    let mut fallback = Vec::new();

    for (idx, sub) in reads.iter().enumerate() {
        match sub {
            StoreRead::Node { id } => {
                let id = validate_id("node id", id)?;
                push_unique(&mut node_seen, &mut node_distinct, id);
                node_slots.push((idx, id.to_owned()));
            }
            StoreRead::Edges { src, dst, kind } => {
                let src_f = opt_trimmed_str(src.as_deref());
                let dst_f = opt_trimmed_str(dst.as_deref());
                let kind_f = kind
                    .as_deref()
                    .map(|k| validate_edge_kind(Some(k)))
                    .transpose()?;
                match (src_f, dst_f) {
                    (Some(s), None) => {
                        reject_nul_text(s)?;
                        let key = EdgeBatchKey {
                            dir: EdgeBatchDir::Src,
                            kind: kind_f,
                        };
                        let entry = edge_groups.entry(key).or_default();
                        push_unique(&mut entry.seen, &mut entry.distinct_endpoints, s);
                        entry.slots.push((idx, s.to_owned()));
                    }
                    (None, Some(d)) => {
                        reject_nul_text(d)?;
                        let key = EdgeBatchKey {
                            dir: EdgeBatchDir::Dst,
                            kind: kind_f,
                        };
                        let entry = edge_groups.entry(key).or_default();
                        push_unique(&mut entry.seen, &mut entry.distinct_endpoints, d);
                        entry.slots.push((idx, d.to_owned()));
                    }
                    (Some(s), Some(d)) => {
                        reject_nul_text(s)?;
                        reject_nul_text(d)?;
                        fallback.push((idx, sub.clone()));
                    }
                    (None, None) => fallback.push((idx, sub.clone())),
                }
            }
            StoreRead::NodeTagEntries {
                id,
                tag,
                before_ts,
                before_id,
                limit,
            } => {
                let id_f = opt_trimmed_str(id.as_deref());
                let tag_f = opt_trimmed_str(tag.as_deref()).map(str::to_ascii_lowercase);
                let bid_f = opt_trimmed_str(before_id.as_deref());
                if before_ts.is_none() && bid_f.is_none() {
                    if let Some(nid) = id_f {
                        reject_nul_text(nid)?;
                        if let Some(ref t) = tag_f {
                            reject_nul_text(t)?;
                        }
                        let lim = limit.unwrap_or(200).clamp(1, 5000);
                        let entry = tag_groups.entry(tag_f).or_default();
                        push_unique(&mut entry.seen, &mut entry.distinct_ids, nid);
                        entry.slots.push((idx, nid.to_owned(), lim));
                        entry.max_limit = entry.max_limit.max(lim);
                        continue;
                    }
                }
                fallback.push((idx, sub.clone()));
            }
            StoreRead::EventsQuery { query } => {
                validate_event_query_pg(query)?;
                fallback.push((idx, sub.clone()));
            }
            _ => fallback.push((idx, sub.clone())),
        }
    }

    Ok(SnapshotReadPlan {
        total: reads.len(),
        nodes: NodeBatch {
            slots: node_slots,
            distinct_ids: node_distinct,
        },
        edges: edge_groups
            .into_iter()
            .map(|(k, acc)| {
                (
                    k,
                    EdgeBatch {
                        slots: acc.slots,
                        distinct_endpoints: acc.distinct_endpoints,
                    },
                )
            })
            .collect(),
        tag_entries: tag_groups
            .into_iter()
            .map(|(k, acc)| {
                (
                    k,
                    TagEntryBatch {
                        slots: acc.slots,
                        distinct_ids: acc.distinct_ids,
                        max_limit: acc.max_limit,
                    },
                )
            })
            .collect(),
        fallback,
    })
}

pub(crate) async fn read_snapshot_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    plan: &SnapshotReadPlan,
) -> Result<Vec<StoreReadResult>, ReadTxFailure> {
    if plan.total == 0 {
        return Ok(Vec::new());
    }
    let mut results: Vec<Option<StoreReadResult>> = vec![None; plan.total];

    // 1. Coalesced `StoreRead::Node`.
    if !plan.nodes.distinct_ids.is_empty() {
        let nodes_tbl = qualify_table(pg_schema, "nodes")?;
        let rows = if plan.nodes.distinct_ids.len() == 1 {
            let sql = format!(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM {nodes_tbl} WHERE scope = $1 AND id = $2 AND NOT deleted"
            );
            tx.query(
                &sql,
                &[
                    PgValue::text(scope),
                    PgValue::text(&plan.nodes.distinct_ids[0]),
                ],
            )
            .await?
        } else {
            let sql = format!(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM {nodes_tbl} WHERE scope = $1 AND id = ANY($2::TEXT[]) AND NOT deleted"
            );
            tx.query(
                &sql,
                &[
                    PgValue::text(scope),
                    PgValue::text_array(plan.nodes.distinct_ids.clone()),
                ],
            )
            .await?
        };
        let mut by_id: HashMap<String, Node> = HashMap::with_capacity(rows.len());
        for r in &rows {
            let node = row_to_node(r)?;
            by_id.insert(node.id.clone(), node);
        }
        for (slot_idx, id) in &plan.nodes.slots {
            results[*slot_idx] = Some(StoreReadResult::Node(by_id.get(id).cloned()));
        }
    }

    // 2. Coalesced single-endpoint `StoreRead::Edges` grouped by `(dir, kind)`.
    if !plan.edges.is_empty() {
        let edges_tbl = qualify_table(pg_schema, "edges")?;
        for (key, batch) in &plan.edges {
            let col = match key.dir {
                EdgeBatchDir::Src => "src",
                EdgeBatchDir::Dst => "dst",
            };
            let mut sql =
                format!("SELECT src, dst, kind, created_at FROM {edges_tbl} WHERE scope = $1");
            let mut params = vec![PgValue::text(scope)];
            if batch.distinct_endpoints.len() == 1 {
                params.push(PgValue::text(&batch.distinct_endpoints[0]));
                sql.push_str(&format!(" AND {col} = ${}", params.len()));
            } else {
                params.push(PgValue::text_array(batch.distinct_endpoints.clone()));
                sql.push_str(&format!(" AND {col} = ANY(${}::TEXT[])", params.len()));
            }
            if let Some(ref k) = key.kind {
                params.push(PgValue::text(k));
                sql.push_str(&format!(" AND kind = ${}", params.len()));
            }
            sql.push_str(" ORDER BY created_at ASC, src ASC, dst ASC, kind ASC");
            let rows = tx.query(&sql, &params).await?;
            let mut by_ep: HashMap<String, Vec<Edge>> = HashMap::new();
            for r in &rows {
                let edge = Edge {
                    src: r.get_text(0)?,
                    dst: r.get_text(1)?,
                    kind: r.get_text(2)?,
                    created_at: r.get_i64(3)?,
                };
                let ep = match key.dir {
                    EdgeBatchDir::Src => edge.src.clone(),
                    EdgeBatchDir::Dst => edge.dst.clone(),
                };
                by_ep.entry(ep).or_default().push(edge);
            }
            for (slot_idx, ep) in &batch.slots {
                results[*slot_idx] = Some(StoreReadResult::Edges(
                    by_ep.get(ep).cloned().unwrap_or_default(),
                ));
            }
        }
    }

    // 3. Coalesced uncursored `StoreRead::NodeTagEntries` (`id: Some`, grouped by `tag`).
    // `node_tag_index` contains rows exclusively for live (`NOT deleted`) nodes.
    if !plan.tag_entries.is_empty() {
        let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
        for (tag_opt, batch) in &plan.tag_entries {
            let max_lim = i64::try_from(batch.max_limit).unwrap_or(5000);
            let rows = if batch.distinct_ids.len() == 1 {
                let mut sql = format!(
                    "SELECT i.tag, i.node_id, i.source, i.created_at \
                     FROM {idx_tbl} i \
                     WHERE i.scope = $1 AND i.node_id = $2"
                );
                let mut params = vec![PgValue::text(scope), PgValue::text(&batch.distinct_ids[0])];
                if let Some(ref t) = tag_opt {
                    params.push(PgValue::text(t));
                    sql.push_str(&format!(" AND i.tag = ${}", params.len()));
                }
                params.push(PgValue::int64(max_lim));
                sql.push_str(&format!(
                    " ORDER BY i.created_at DESC, i.node_id DESC, i.tag ASC LIMIT ${}",
                    params.len()
                ));
                tx.query(&sql, &params).await?
            } else if let Some(ref t) = tag_opt {
                // `(scope, tag, node_id)` is PRIMARY KEY on `node_tag_index`, so at most 1 row
                // exists per `node_id` and every clamped slot limit is `>= 1`.
                let sql = format!(
                    "SELECT i.tag, i.node_id, i.source, i.created_at \
                     FROM {idx_tbl} i \
                     WHERE i.scope = $1 AND i.tag = $2 AND i.node_id = ANY($3::TEXT[]) \
                     ORDER BY i.created_at DESC, i.node_id DESC, i.tag ASC"
                );
                tx.query(
                    &sql,
                    &[
                        PgValue::text(scope),
                        PgValue::text(t),
                        PgValue::text_array(batch.distinct_ids.clone()),
                    ],
                )
                .await?
            } else {
                // Per-node `LATERAL ... LIMIT` prevents a single noisy node from starving siblings
                // or fetching unbounded rows while preserving exact per-slot `ORDER BY`.
                // `batch.distinct_ids` is deduplicated in `plan_snapshot_reads`.
                let sql = format!(
                    "SELECT e.tag, e.node_id, e.source, e.created_at \
                     FROM unnest($2::TEXT[]) AS u(id) \
                     CROSS JOIN LATERAL (\
                         SELECT i.tag, i.node_id, i.source, i.created_at \
                         FROM {idx_tbl} i \
                         WHERE i.scope = $1 AND i.node_id = u.id \
                         ORDER BY i.created_at DESC, i.node_id DESC, i.tag ASC \
                         LIMIT $3\
                     ) e \
                     ORDER BY e.created_at DESC, e.node_id DESC, e.tag ASC"
                );
                tx.query(
                    &sql,
                    &[
                        PgValue::text(scope),
                        PgValue::text_array(batch.distinct_ids.clone()),
                        PgValue::int64(max_lim),
                    ],
                )
                .await?
            };
            let mut by_id: HashMap<String, Vec<NodeTagEntry>> = HashMap::new();
            for r in &rows {
                let entry = NodeTagEntry {
                    tag: r.get_text(0)?,
                    node_id: r.get_text(1)?,
                    source: r.get_text(2)?,
                    created_at: r.get_i64(3)?,
                };
                by_id.entry(entry.node_id.clone()).or_default().push(entry);
            }
            for (slot_idx, nid, slot_limit) in &batch.slots {
                let slice = by_id
                    .get(nid)
                    .map(|entries| entries.iter().take(*slot_limit).cloned().collect())
                    .unwrap_or_default();
                results[*slot_idx] = Some(StoreReadResult::NodeTagEntries(slice));
            }
        }
    }

    // 4. Remaining / mixed sub-reads run in the same `REPEATABLE READ` transaction.
    for (slot_idx, sub) in &plan.fallback {
        results[*slot_idx] = Some(read_single_tx(tx, pg_schema, scope, sub.clone()).await?);
    }

    results
        .into_iter()
        .enumerate()
        .map(|(idx, slot)| {
            slot.ok_or_else(|| {
                ReadTxFailure::Fatal(format!(
                    "internal error: missing snapshot result slot {idx}"
                ))
            })
        })
        .collect()
}

pub(crate) async fn read_single_driver(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    req: StoreRead,
) -> Result<StoreReadResult, ReadTxFailure> {
    read_single_exec(&mut QueryExec::Driver(driver), pg_schema, scope, req).await
}

pub(crate) async fn read_single_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    req: StoreRead,
) -> Result<StoreReadResult, ReadTxFailure> {
    read_single_exec(&mut QueryExec::Tx(tx), pg_schema, scope, req).await
}

async fn read_single_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
    req: StoreRead,
) -> Result<StoreReadResult, ReadTxFailure> {
    use StoreReadResult as R;
    match req {
        StoreRead::Node { id } => {
            let id = validate_id("node id", &id)?;
            let nodes_tbl = qualify_table(pg_schema, "nodes")?;
            let sql = format!(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM {nodes_tbl} WHERE scope = $1 AND id = $2 AND NOT deleted"
            );
            let rows = exec
                .query(&sql, &[PgValue::text(scope), PgValue::text(id)])
                .await?;
            Ok(R::Node(rows.first().map(row_to_node).transpose()?))
        }
        StoreRead::Nodes {
            owner,
            tags,
            any_tags,
            exclude_tags,
            order_by,
            limit,
        } => {
            let owner = opt_trimmed_str(owner.as_deref());
            let req_tags = normalize_filter_tags(&tags)?;
            let any_tags = normalize_filter_tags(&any_tags)?;
            let excl_tags = normalize_filter_tags(&exclude_tags)?;
            let lim = i64::try_from(limit.unwrap_or(100).clamp(1, 500)).unwrap_or(100);
            let nodes_tbl = qualify_table(pg_schema, "nodes")?;
            let mut sql = format!(
                "SELECT id, tags, owner, body, version, updated_at, deleted \
                 FROM {nodes_tbl} WHERE scope = $1 AND NOT deleted"
            );
            let mut params = vec![PgValue::text(scope)];
            if let Some(o) = owner {
                params.push(PgValue::text(o));
                sql.push_str(&format!(" AND owner = ${}", params.len()));
            }
            if !req_tags.is_empty() {
                params.push(PgValue::text_array(req_tags));
                sql.push_str(&format!(" AND tags @> ${}", params.len()));
            }
            if !any_tags.is_empty() {
                params.push(PgValue::text_array(any_tags));
                sql.push_str(&format!(" AND tags && ${}", params.len()));
            }
            if !excl_tags.is_empty() {
                params.push(PgValue::text_array(excl_tags));
                sql.push_str(&format!(" AND NOT (tags && ${})", params.len()));
            }
            let ord = match order_by.unwrap_or_default() {
                NodeOrderBy::UpdatedAtDesc => "updated_at DESC, id COLLATE \"C\" ASC",
                NodeOrderBy::UpdatedAtAsc => "updated_at ASC, id COLLATE \"C\" ASC",
                NodeOrderBy::IdAsc => "id COLLATE \"C\" ASC",
                NodeOrderBy::IdDesc => "id COLLATE \"C\" DESC",
            };
            params.push(PgValue::int64(lim));
            sql.push_str(&format!(" ORDER BY {ord} LIMIT ${}", params.len()));
            let rows = exec.query(&sql, &params).await?;
            Ok(R::Nodes(
                rows.iter().map(row_to_node).collect::<Result<_, _>>()?,
            ))
        }
        StoreRead::TagCounts { prefix } => {
            let pfx = opt_trimmed_str(prefix.as_deref()).map(str::to_ascii_lowercase);
            let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
            let mut sql = format!(
                "SELECT i.tag, COUNT(*)::BIGINT AS cnt, MIN(i.created_at) AS min_ts \
                 FROM {idx_tbl} i \
                 WHERE i.scope = $1"
            );
            let mut params = vec![PgValue::text(scope)];
            if let Some(p) = pfx {
                reject_nul_text(&p)?;
                params.push(PgValue::text(p));
                sql.push_str(&format!(" AND starts_with(i.tag, ${})", params.len()));
            }
            sql.push_str(" GROUP BY i.tag ORDER BY cnt DESC, i.tag ASC");
            let rows = exec.query(&sql, &params).await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                out.push(TagCount {
                    tag: r.get_text(0)?,
                    count: usize::try_from(r.get_u64(1)?).unwrap_or(usize::MAX),
                    created_at: r.get_i64(2)?,
                });
            }
            Ok(R::TagCounts(out))
        }
        StoreRead::NodeTagEntries {
            id,
            tag,
            before_ts,
            before_id,
            limit,
        } => {
            let id_f = opt_trimmed_str(id.as_deref());
            let tag_f = opt_trimmed_str(tag.as_deref()).map(str::to_ascii_lowercase);
            let bid_f = opt_trimmed_str(before_id.as_deref());
            let lim = i64::try_from(limit.unwrap_or(200).clamp(1, 5000)).unwrap_or(200);
            let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
            let mut sql = format!(
                "SELECT i.tag, i.node_id, i.source, i.created_at \
                 FROM {idx_tbl} i \
                 WHERE i.scope = $1"
            );
            let mut params = vec![PgValue::text(scope)];
            if let Some(nid) = id_f {
                reject_nul_text(nid)?;
                params.push(PgValue::text(nid));
                sql.push_str(&format!(" AND i.node_id = ${}", params.len()));
            }
            if let Some(t) = tag_f {
                reject_nul_text(&t)?;
                params.push(PgValue::text(t));
                sql.push_str(&format!(" AND i.tag = ${}", params.len()));
            }
            if let Some(bts) = before_ts {
                params.push(PgValue::int64(bts));
                let ts_p = params.len();
                if let Some(bid) = bid_f {
                    reject_nul_text(bid)?;
                    params.push(PgValue::text(bid));
                    let id_p = params.len();
                    sql.push_str(&format!(
                        " AND (i.created_at < ${ts_p} OR (i.created_at = ${ts_p} AND i.node_id < ${id_p}))"
                    ));
                } else {
                    sql.push_str(&format!(" AND i.created_at < ${ts_p}"));
                }
            }
            params.push(PgValue::int64(lim));
            sql.push_str(&format!(
                " ORDER BY i.created_at DESC, i.node_id DESC, i.tag ASC LIMIT ${}",
                params.len()
            ));
            let rows = exec.query(&sql, &params).await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                out.push(NodeTagEntry {
                    tag: r.get_text(0)?,
                    node_id: r.get_text(1)?,
                    source: r.get_text(2)?,
                    created_at: r.get_i64(3)?,
                });
            }
            Ok(R::NodeTagEntries(out))
        }
        StoreRead::Edges { src, dst, kind } => {
            let src = opt_trimmed_str(src.as_deref());
            let dst = opt_trimmed_str(dst.as_deref());
            let kind_f = kind
                .as_deref()
                .map(|k| validate_edge_kind(Some(k)))
                .transpose()?;
            let edges_tbl = qualify_table(pg_schema, "edges")?;
            let mut sql =
                format!("SELECT src, dst, kind, created_at FROM {edges_tbl} WHERE scope = $1");
            let mut params = vec![PgValue::text(scope)];
            if let Some(s) = src {
                reject_nul_text(s)?;
                params.push(PgValue::text(s));
                sql.push_str(&format!(" AND src = ${}", params.len()));
            }
            if let Some(d) = dst {
                reject_nul_text(d)?;
                params.push(PgValue::text(d));
                sql.push_str(&format!(" AND dst = ${}", params.len()));
            }
            if let Some(k) = kind_f {
                params.push(PgValue::text(k));
                sql.push_str(&format!(" AND kind = ${}", params.len()));
            }
            sql.push_str(" ORDER BY created_at ASC, src ASC, dst ASC, kind ASC");
            let rows = exec.query(&sql, &params).await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                out.push(Edge {
                    src: r.get_text(0)?,
                    dst: r.get_text(1)?,
                    kind: r.get_text(2)?,
                    created_at: r.get_i64(3)?,
                });
            }
            Ok(R::Edges(out))
        }
        StoreRead::EventsSince { since_seq, limit } => {
            let lim = i64::try_from(limit.unwrap_or(500).clamp(1, 5000)).unwrap_or(500);
            let since_i64 = i64::try_from(since_seq).unwrap_or(i64::MAX);
            let events_tbl = qualify_table(pg_schema, "events")?;
            let sql = format!(
                "SELECT seq, kind, actor, target, payload, created_at, client_op_id \
                 FROM {events_tbl} WHERE scope = $1 AND seq > $2 ORDER BY seq ASC LIMIT $3"
            );
            let rows = exec
                .query(
                    &sql,
                    &[
                        PgValue::text(scope),
                        PgValue::int64(since_i64),
                        PgValue::int64(lim),
                    ],
                )
                .await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in &rows {
                out.push(row_to_event(r)?);
            }
            Ok(R::Events(out))
        }
        StoreRead::EventsQuery { query } => {
            validate_event_query_pg(&query)?;
            if query.is_empty_range() {
                return Ok(R::Events(Vec::new()));
            }
            let lim = query.clamped_limit();
            let mut lo = i64::try_from(query.since_seq).unwrap_or(i64::MAX);
            let mut hi = query
                .max_seq
                .map_or(i64::MAX, |m| i64::try_from(m).unwrap_or(i64::MAX));
            if lo >= hi {
                return Ok(R::Events(Vec::new()));
            }
            let events_tbl = qualify_table(pg_schema, "events")?;
            let (sql, mut params, limit_idx) = build_events_query_sql(
                &events_tbl,
                scope,
                lo,
                hi,
                lim.min(EVENTS_QUERY_PAGE_CAP),
                &query,
            );
            let mut out = Vec::new();
            while out.len() < lim && lo < hi {
                let page_lim = (lim - out.len()).min(EVENTS_QUERY_PAGE_CAP);
                params[1] = PgValue::int64(lo);
                params[2] = PgValue::int64(hi);
                params[limit_idx] = PgValue::int64(i64::try_from(page_lim).unwrap_or(1_000));
                let rows = exec.query(&sql, &params).await?;
                if rows.is_empty() {
                    break;
                }
                let fetched = rows.len();
                let mut last_seq = None;
                for r in &rows {
                    let ev = row_to_event(r)?;
                    last_seq = Some(i64::try_from(ev.seq).unwrap_or(i64::MAX));
                    out.push(ev);
                    if out.len() >= lim {
                        break;
                    }
                }
                if fetched < page_lim || out.len() >= lim {
                    break;
                }
                let Some(seq) = last_seq else { break };
                if query.descending {
                    if seq <= lo {
                        break;
                    }
                    hi = seq.saturating_sub(1);
                } else {
                    if seq <= lo {
                        break;
                    }
                    lo = seq;
                }
            }
            Ok(R::Events(out))
        }
        StoreRead::HeadSeq => Ok(R::HeadSeq(
            read_head_seq_exec(exec, pg_schema, scope).await?,
        )),
        StoreRead::AfterCursor => {
            let meta_tbl = qualify_table(pg_schema, "store_meta")?;
            Ok(R::AfterCursor(
                read_meta_u64_exec(exec, &meta_tbl, scope, "after_cursor", 0).await?,
            ))
        }
        StoreRead::SyncMeta => Ok(R::SyncMeta(
            read_sync_meta_exec(exec, pg_schema, scope).await?,
        )),
        StoreRead::Snapshot { .. } => Err("nested StoreRead::Snapshot is not allowed".into()),
        StoreRead::TableGet { table, pk } => {
            let (spec, _) = load_table_spec_exec(exec, pg_schema, scope, &table)
                .await?
                .ok_or_else(|| {
                    format!("table '{table}' is not registered; call ensure_table first")
                })?;
            table_get_projected_exec(exec, pg_schema, scope, &spec, &spec, pk)
                .await
                .map(R::TableRow)
        }
        StoreRead::TableQuery { table, query } => {
            let (spec, _) = load_table_spec_exec(exec, pg_schema, scope, &table)
                .await?
                .ok_or_else(|| {
                    format!("table '{table}' is not registered; call ensure_table first")
                })?;
            table_query_projected_exec(exec, pg_schema, scope, &spec, &spec, &query)
                .await
                .map(R::TableRows)
        }
    }
}

pub(crate) fn row_to_node(r: &PgRow) -> Result<Node, String> {
    Ok(Node {
        id: r.get_text(0)?,
        tags: normalize_tags(r.get_text_array(1)?)?,
        owner: r.get_text(2)?,
        body: r.get_jsonb(3)?,
        version: r.get_u64(4)?,
        updated_at: r.get_i64(5)?,
        deleted: r.get_bool(6)?,
    })
}

pub(crate) fn row_to_event(r: &PgRow) -> Result<StoreEvent, String> {
    Ok(StoreEvent {
        seq: r.get_u64(0)?,
        kind: r.get_text(1)?,
        actor: r.get_text(2)?,
        target: r.get_text(3)?,
        payload: r.get_jsonb(4)?,
        created_at: r.get_i64(5)?,
        client_op_id: r.get_opt_text(6)?.filter(|s| !s.is_empty()),
    })
}

pub(crate) fn parse_meta_u64(raw: Option<String>, default: u64) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

pub(crate) async fn read_head_seq_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
) -> Result<u64, ReadTxFailure> {
    read_head_seq_exec(&mut QueryExec::Tx(tx), pg_schema, scope).await
}

async fn read_head_seq_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
) -> Result<u64, ReadTxFailure> {
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let events_tbl = qualify_table(pg_schema, "events")?;
    let sql = format!(
        "SELECT \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'head_seq'), \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'events_floor_seq'), \
           COALESCE((SELECT MAX(seq) FROM {events_tbl} WHERE scope = $1), 0)"
    );
    let rows = exec.query(&sql, &[PgValue::text(scope)]).await?;
    let Some(r) = rows.first() else {
        return Ok(0);
    };
    let head = parse_meta_u64(r.get_opt_text(0)?, 0);
    let floor = parse_meta_u64(r.get_opt_text(1)?, 0);
    let max_ev = r.get_u64(2)?;
    Ok(head.max(floor).max(max_ev))
}

pub(crate) async fn read_sync_meta_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
) -> Result<StoreSyncMeta, ReadTxFailure> {
    read_sync_meta_exec(&mut QueryExec::Tx(tx), pg_schema, scope).await
}

async fn read_sync_meta_exec(
    exec: &mut QueryExec<'_>,
    pg_schema: &str,
    scope: &str,
) -> Result<StoreSyncMeta, ReadTxFailure> {
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let events_tbl = qualify_table(pg_schema, "events")?;
    let sql = format!(
        "SELECT \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'store_uid'), \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'schema_version'), \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'head_seq'), \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'events_floor_seq'), \
           COALESCE((SELECT MAX(seq) FROM {events_tbl} WHERE scope = $1), 0)"
    );
    let rows = exec.query(&sql, &[PgValue::text(scope)]).await?;
    let Some(r) = rows.first() else {
        return Ok(StoreSyncMeta {
            store_uid: String::new(),
            schema_version: POSTGRES_SCHEMA_VERSION,
            head_seq: 0,
            events_floor_seq: 0,
        });
    };
    let store_uid = r.get_opt_text(0)?.unwrap_or_default();
    let schema_version = parse_meta_u64(r.get_opt_text(1)?, POSTGRES_SCHEMA_VERSION).max(1);
    let head = parse_meta_u64(r.get_opt_text(2)?, 0);
    let floor = parse_meta_u64(r.get_opt_text(3)?, 0);
    let max_ev = r.get_u64(4)?;
    Ok(StoreSyncMeta {
        store_uid,
        schema_version,
        head_seq: head.max(floor).max(max_ev),
        events_floor_seq: floor,
    })
}

pub(crate) async fn read_meta_u64_tx(
    tx: &mut dyn PgTx,
    meta_tbl: &str,
    scope: &str,
    key: &str,
    default: u64,
) -> Result<u64, ReadTxFailure> {
    read_meta_u64_exec(&mut QueryExec::Tx(tx), meta_tbl, scope, key, default).await
}

async fn read_meta_u64_exec(
    exec: &mut QueryExec<'_>,
    meta_tbl: &str,
    scope: &str,
    key: &str,
    default: u64,
) -> Result<u64, ReadTxFailure> {
    let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let rows = exec
        .query(&sql, &[PgValue::text(scope), PgValue::text(key)])
        .await?;
    let raw = rows.first().map(|r| r.get_text(0)).transpose()?;
    Ok(parse_meta_u64(raw, default))
}

pub(crate) async fn read_meta_u64_for_update(
    tx: &mut dyn PgTx,
    meta_tbl: &str,
    scope: &str,
    key: &str,
    default: u64,
) -> Result<u64, ReadTxFailure> {
    let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2 FOR UPDATE");
    let rows = tx
        .query(&sql, &[PgValue::text(scope), PgValue::text(key)])
        .await?;
    let raw = rows.first().map(|r| r.get_text(0)).transpose()?;
    Ok(parse_meta_u64(raw, default))
}

pub(crate) async fn advance_meta_u64_tx(
    tx: &mut dyn PgTx,
    meta_tbl: &str,
    scope: &str,
    key: &str,
    target: u64,
) -> Result<u64, ReadTxFailure> {
    let clamped = target.min(i64::MAX as u64).to_string();
    let sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
         ON CONFLICT (scope, key) DO UPDATE SET \
           value = GREATEST({meta_tbl}.value::BIGINT, EXCLUDED.value::BIGINT)::TEXT \
         RETURNING value"
    );
    let rows = tx
        .query(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(key),
                PgValue::text(clamped),
            ],
        )
        .await?;
    let raw = rows.first().map(|r| r.get_text(0)).transpose()?;
    Ok(parse_meta_u64(raw, target))
}

pub(crate) async fn bump_schema_version_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
) -> Result<u64, ReadTxFailure> {
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, 'schema_version', '2') \
         ON CONFLICT (scope, key) DO UPDATE SET \
           value = ({meta_tbl}.value::BIGINT + 1)::TEXT \
         RETURNING value"
    );
    let rows = tx.query(&sql, &[PgValue::text(scope)]).await?;
    let raw = rows.first().map(|r| r.get_text(0)).transpose()?;
    Ok(parse_meta_u64(raw, POSTGRES_SCHEMA_VERSION + 1))
}

pub(crate) async fn lock_dedupe_key(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    caller: &str,
    client_op_id: &str,
) -> Result<(), CommitTxFailure> {
    let key = advisory_lock_key(&["op_dedupe", pg_schema, scope, caller, client_op_id]);
    tx.query("SELECT pg_advisory_xact_lock($1)", &[PgValue::int64(key)])
        .await?;
    Ok(())
}

pub(crate) async fn query_dedupe_driver(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    caller: &str,
    client_op_id: &str,
) -> Result<Option<DedupeRow>, PgError> {
    let tbl = qualify_table(pg_schema, "op_dedupe").map_err(PgError::Query)?;
    let sql = format!(
        "SELECT request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms \
         FROM {tbl} WHERE scope = $1 AND caller = $2 AND client_op_id = $3"
    );
    let rows = driver
        .query(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(caller),
                PgValue::text(client_op_id),
            ],
        )
        .await?;
    rows.first()
        .map(row_to_dedupe)
        .transpose()
        .map_err(PgError::Query)
}

pub(crate) async fn load_dedupe_tx(
    tx: &mut dyn PgTx,
    tbl: &str,
    scope: &str,
    caller: &str,
    client_op_id: &str,
) -> Result<Option<DedupeRow>, CommitTxFailure> {
    let sql = format!(
        "SELECT request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms \
         FROM {tbl} WHERE scope = $1 AND caller = $2 AND client_op_id = $3 FOR UPDATE"
    );
    let rows = tx
        .query(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(caller),
                PgValue::text(client_op_id),
            ],
        )
        .await?;
    rows.first()
        .map(row_to_dedupe)
        .transpose()
        .map_err(CommitError::Backend)
        .map_err(CommitTxFailure::from)
}

fn row_to_dedupe(r: &PgRow) -> Result<DedupeRow, String> {
    let status = OpStatusKind::parse_stored(&r.get_text(1)?)?;
    Ok(DedupeRow {
        request_hash: r.get_text(0)?,
        status,
        seq: r.get_opt_u64(2)?,
        outcome: r.get_opt_jsonb(3)?,
        error: r.get_opt_text(4)?,
        boot_id: r.get_text(5)?,
        created_at: r.get_i64(6)?,
        updated_at: r.get_i64(7)?,
        lease_expires_at_ms: r.get_opt_i64(8)?,
    })
}

pub(crate) async fn prune_op_dedupe_tx(
    tx: &mut dyn PgTx,
    tbl: &str,
    scope: &str,
    limits: OpDedupeLimits,
    now_ms: i64,
) -> Result<(), CommitTxFailure> {
    if limits.ttl_ms >= 0 {
        let cutoff = now_ms.saturating_sub(limits.ttl_ms);
        let batch = i64::try_from(OP_DEDUPE_PRUNE_BATCH).unwrap_or(64);
        let sql = format!(
            "DELETE FROM {tbl} WHERE (scope, caller, client_op_id) IN (\
               SELECT scope, caller, client_op_id FROM {tbl} \
               WHERE scope = $1 AND created_at <= $2 \
               ORDER BY created_at ASC, caller ASC, client_op_id ASC LIMIT $3\
             )"
        );
        tx.execute(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::int64(cutoff),
                PgValue::int64(batch),
            ],
        )
        .await?;
    }
    let max_rows = limits.max_rows.max(1);
    let cnt_rows = tx
        .query(
            &format!("SELECT COUNT(*) FROM {tbl} WHERE scope = $1"),
            &[PgValue::text(scope)],
        )
        .await?;
    let count = cnt_rows
        .first()
        .and_then(|r| r.get_u64(0).ok())
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0);
    if count >= max_rows {
        let need = i64::try_from(count + 1 - max_rows).unwrap_or(1);
        let sql = format!(
            "DELETE FROM {tbl} WHERE (scope, caller, client_op_id) IN (\
               SELECT scope, caller, client_op_id FROM {tbl} \
               WHERE scope = $1 \
               ORDER BY (CASE WHEN status = 'pending' THEN 1 ELSE 0 END) ASC, \
                        created_at ASC, caller ASC, client_op_id ASC \
               LIMIT $2\
             )"
        );
        tx.execute(&sql, &[PgValue::text(scope), PgValue::int64(need)])
            .await?;
    }
    Ok(())
}

pub(super) fn parse_bounded_json(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|_| json!({ "truncated": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;

    struct StubFrontierTx {
        children: BTreeMap<String, Vec<String>>,
        calls: usize,
    }

    #[async_trait]
    impl PgTx for StubFrontierTx {
        async fn query(&mut self, _sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
            self.calls += 1;
            let PgValue::TextArray(dsts) = &params[1] else {
                return Err(PgError::Query("expected dsts array".into()));
            };
            let PgValue::Int64(Some(inner)) = params[params.len() - 2] else {
                return Err(PgError::Query("expected inner limit".into()));
            };
            let PgValue::Int64(Some(outer)) = params[params.len() - 1] else {
                return Err(PgError::Query("expected outer limit".into()));
            };
            let inner_lim = usize::try_from(inner).unwrap_or(0);
            let outer_lim = usize::try_from(outer).unwrap_or(0);
            let mut out = Vec::new();
            for (idx, dst) in dsts.iter().enumerate() {
                let ord = i64::try_from(idx + 1).unwrap_or(1);
                if let Some(list) = self.children.get(dst) {
                    for (j, src) in list.iter().take(inner_lim).enumerate() {
                        if out.len() >= outer_lim {
                            return Ok(out);
                        }
                        out.push(PgRow::new(vec![
                            PgValue::int64(ord),
                            PgValue::text(src),
                            PgValue::text(dst),
                            PgValue::text("replies_to"),
                            PgValue::int64(i64::try_from(j + 1).unwrap_or(1)),
                            PgValue::text("human:alice"),
                        ]));
                    }
                }
            }
            Ok(out)
        }
        async fn execute(&mut self, _sql: &str, _params: &[PgValue]) -> Result<u64, PgError> {
            Ok(0)
        }
        async fn batch_execute(&mut self, _sql: &str) -> Result<(), PgError> {
            Ok(())
        }
        async fn commit(self: Box<Self>) -> Result<(), PgError> {
            Ok(())
        }
        async fn rollback(self: Box<Self>) -> Result<(), PgError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn fetch_depth1_incoming_batched_resumes_cleanly_at_outer_limit() {
        let mut children = BTreeMap::new();
        children.insert("node:r1".into(), vec!["a1".into(), "a2".into()]);
        children.insert(
            "node:r2".into(),
            vec!["b1".into(), "b2".into(), "b3".into()],
        );
        children.insert("node:r3".into(), vec!["c1".into()]);
        let kinds = vec!["replies_to".to_string()];
        let excl = TagExclusion::default();
        let spec = IncomingBfsSpec {
            edges_tbl: "\"edges\"",
            nodes_tbl: "\"nodes\"",
            scope: "s",
            kinds: &kinds,
            exclusion: &excl,
            max_nodes: 3,
        };
        let roots = vec!["r1".to_string(), "r2".to_string(), "r3".to_string()];

        // max_rows == 3 (== max_nodes): call 1 yields r1(2) + partial r2(1) -> last_ord=2,
        // resumes at r2; call 2 yields full r2(3) -> last_ord=1, advances to r3; call 3 yields r3(1).
        let mut tx = StubFrontierTx { children, calls: 0 };
        let got = fetch_depth1_incoming_batched(&mut tx, &spec, &roots, 3)
            .await
            .expect("batched depth-1");
        assert_eq!(tx.calls, 3);
        let ids = |k: &str| -> Vec<String> {
            got.get(k)
                .map(|v| v.iter().map(|(e, _)| e.src.clone()).collect())
                .unwrap_or_default()
        };
        assert_eq!(ids("r1"), vec!["a1", "a2"]);
        assert_eq!(ids("r2"), vec!["b1", "b2", "b3"]);
        assert_eq!(ids("r3"), vec!["c1"]);
    }
}

//! Transactional read, metadata cursor, and idempotency-dedupe SQL helpers for [`super::PostgresBackend`].

use super::*;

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

pub(crate) async fn read_single_tx(
    tx: &mut dyn PgTx,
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
            let rows = tx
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
                impromptu_store::NodeOrderBy::UpdatedAtDesc => {
                    "updated_at DESC, id COLLATE \"C\" ASC"
                }
                impromptu_store::NodeOrderBy::UpdatedAtAsc => {
                    "updated_at ASC, id COLLATE \"C\" ASC"
                }
                impromptu_store::NodeOrderBy::IdAsc => "id COLLATE \"C\" ASC",
                impromptu_store::NodeOrderBy::IdDesc => "id COLLATE \"C\" DESC",
            };
            params.push(PgValue::int64(lim));
            sql.push_str(&format!(" ORDER BY {ord} LIMIT ${}", params.len()));
            let rows = tx.query(&sql, &params).await?;
            Ok(R::Nodes(
                rows.iter().map(row_to_node).collect::<Result<_, _>>()?,
            ))
        }
        StoreRead::TagCounts { prefix } => {
            let pfx = opt_trimmed_str(prefix.as_deref()).map(str::to_ascii_lowercase);
            let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
            let nodes_tbl = qualify_table(pg_schema, "nodes")?;
            let mut sql = format!(
                "SELECT i.tag, COUNT(*)::BIGINT AS cnt, MIN(i.created_at) AS min_ts \
                 FROM {idx_tbl} i \
                 INNER JOIN {nodes_tbl} n ON n.scope = i.scope AND n.id = i.node_id \
                 WHERE i.scope = $1 AND NOT n.deleted"
            );
            let mut params = vec![PgValue::text(scope)];
            if let Some(p) = pfx {
                reject_nul_text(&p)?;
                params.push(PgValue::text(p));
                sql.push_str(&format!(" AND starts_with(i.tag, ${})", params.len()));
            }
            sql.push_str(" GROUP BY i.tag ORDER BY cnt DESC, i.tag ASC");
            let rows = tx.query(&sql, &params).await?;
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
            let nodes_tbl = qualify_table(pg_schema, "nodes")?;
            let mut sql = format!(
                "SELECT i.tag, i.node_id, i.source, i.created_at \
                 FROM {idx_tbl} i \
                 INNER JOIN {nodes_tbl} n ON n.scope = i.scope AND n.id = i.node_id \
                 WHERE i.scope = $1 AND NOT n.deleted"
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
            let rows = tx.query(&sql, &params).await?;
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
            let rows = tx.query(&sql, &params).await?;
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
            let rows = tx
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
        StoreRead::HeadSeq => Ok(R::HeadSeq(read_head_seq_tx(tx, pg_schema, scope).await?)),
        StoreRead::AfterCursor => {
            let meta_tbl = qualify_table(pg_schema, "store_meta")?;
            Ok(R::AfterCursor(
                read_meta_u64_tx(tx, &meta_tbl, scope, "after_cursor", 0).await?,
            ))
        }
        StoreRead::SyncMeta => Ok(R::SyncMeta(read_sync_meta_tx(tx, pg_schema, scope).await?)),
        StoreRead::Snapshot { .. } => Err("nested StoreRead::Snapshot is not allowed".into()),
        StoreRead::TableGet { table, pk } => {
            let (spec, _) = load_table_spec_tx(tx, pg_schema, scope, &table)
                .await?
                .ok_or_else(|| {
                    format!("table '{table}' is not registered; call ensure_table first")
                })?;
            table_get_projected_tx(tx, pg_schema, scope, &spec, &spec, pk)
                .await
                .map(R::TableRow)
        }
        StoreRead::TableQuery { table, query } => {
            let (spec, _) = load_table_spec_tx(tx, pg_schema, scope, &table)
                .await?
                .ok_or_else(|| {
                    format!("table '{table}' is not registered; call ensure_table first")
                })?;
            table_query_projected_tx(tx, pg_schema, scope, &spec, &spec, &query)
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
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let events_tbl = qualify_table(pg_schema, "events")?;
    let sql = format!(
        "SELECT \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'head_seq'), \
           (SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'events_floor_seq'), \
           COALESCE((SELECT MAX(seq) FROM {events_tbl} WHERE scope = $1), 0)"
    );
    let rows = tx.query(&sql, &[PgValue::text(scope)]).await?;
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
    let rows = tx.query(&sql, &[PgValue::text(scope)]).await?;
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
    let sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let rows = tx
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
        "SELECT request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at \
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
        "SELECT request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at \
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

//! Read-only, bounded-page PostgreSQL implementation of
//! [`impromptu_store::StoreBackend::export`] (`store/export`).

use super::queries::{read_meta_u64_tx, read_sync_meta_tx, row_to_event, row_to_node};
use super::retry_read_tx;
use crate::driver::{PgDriver, PgIsolation, PgTx, PgValue, ReadTxFailure};
use crate::orm::{
    decode_row_data, load_inferred_cols_tx, load_table_spec_tx, pg_decode_col, quote_col_ident,
    reject_nul_text, select_cols_sql, sql_val_to_pg,
};
use crate::schema::{is_core_table, qualify_table, validate_dynamic_table_name};
use impromptu_store::export::{
    approx_row_bytes, clamp_export_limit, ExportBlobMeta, ExportEdgeCursor, ExportTableInfo,
    ExportTableKey, ExportTagCursor, StoreExportManifest, StoreExportRequest, StoreExportResult,
    MAX_EXPORT_PAGE_BYTES,
};
use impromptu_store::{ColType, Edge, Node, NodeTagEntry, SqlVal, StoreEvent, TableSpec};

pub(super) async fn execute_export(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    req: StoreExportRequest,
) -> Result<StoreExportResult, String> {
    let isolation = match &req {
        StoreExportRequest::Manifest { .. } => PgIsolation::RepeatableRead,
        _ => PgIsolation::ReadCommitted,
    };
    retry_read_tx("export", || {
        let req = req.clone();
        async move {
            let mut tx = driver.begin_tx(isolation).await?;
            let out = export_tx(tx.as_mut(), pg_schema, scope, req).await?;
            tx.commit().await?;
            Ok(out)
        }
    })
    .await
}

async fn export_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    req: StoreExportRequest,
) -> Result<StoreExportResult, ReadTxFailure> {
    match req {
        StoreExportRequest::Manifest { include_blobs } => {
            export_manifest_tx(tx, pg_schema, scope, include_blobs)
                .await
                .map(StoreExportResult::Manifest)
        }
        StoreExportRequest::Nodes {
            after_id,
            min_updated_at,
            limit,
        } => {
            export_nodes_tx(
                tx,
                pg_schema,
                scope,
                after_id.as_deref(),
                min_updated_at,
                limit,
            )
            .await
        }
        StoreExportRequest::NodeTagEntries { after, limit } => {
            export_tag_entries_tx(tx, pg_schema, scope, after.as_ref(), limit).await
        }
        StoreExportRequest::Edges { after, limit } => {
            export_edges_tx(tx, pg_schema, scope, after.as_ref(), limit).await
        }
        StoreExportRequest::Events {
            after_seq,
            through_seq,
            limit,
        } => export_events_tx(tx, pg_schema, scope, after_seq, through_seq, limit).await,
        StoreExportRequest::TableRows {
            table,
            after_pk,
            min_updated_at,
            limit,
        } => {
            export_table_rows_tx(
                tx,
                pg_schema,
                scope,
                &table,
                after_pk,
                min_updated_at,
                limit,
            )
            .await
        }
        StoreExportRequest::TableKeys {
            table,
            after_pk,
            limit,
        } => export_table_keys_tx(tx, pg_schema, scope, &table, after_pk, limit).await,
        StoreExportRequest::Blobs { after_path, limit } => {
            export_blobs_tx(tx, pg_schema, scope, after_path.as_deref(), limit).await
        }
    }
}

async fn count_one_tx(tx: &mut dyn PgTx, sql: &str, scope: &str) -> Result<u64, ReadTxFailure> {
    let rows = tx.query(sql, &[PgValue::text(scope)]).await?;
    Ok(rows.first().map(|r| r.get_u64(0)).transpose()?.unwrap_or(0))
}

fn fetch_limit_i64(cap: usize) -> i64 {
    i64::try_from(cap.saturating_add(1)).unwrap_or(i64::MAX)
}

fn exceeds_page_budget(count: usize, cap: usize, used: usize, next_bytes: usize) -> bool {
    count == cap || (count > 0 && used.saturating_add(next_bytes) > MAX_EXPORT_PAGE_BYTES)
}

fn approx_node_bytes(node: &Node) -> usize {
    let tags_len: usize = node.tags.iter().map(|t| t.len().saturating_add(3)).sum();
    64usize
        .saturating_add(node.id.len())
        .saturating_add(node.owner.len())
        .saturating_add(tags_len)
        .saturating_add(node.body.to_string().len())
}

fn approx_event_bytes(ev: &StoreEvent) -> usize {
    64usize
        .saturating_add(ev.kind.len())
        .saturating_add(ev.actor.len())
        .saturating_add(ev.target.len())
        .saturating_add(ev.client_op_id.as_deref().map_or(0, str::len))
        .saturating_add(ev.payload.to_string().len())
}

fn pk_order_expr(spec: &TableSpec) -> Result<(String, String), String> {
    let pk_q = quote_col_ident("primary_key", &spec.primary_key)?;
    let expr = if spec.pk_col().ty == ColType::Text {
        format!("{pk_q} COLLATE \"C\"")
    } else {
        pk_q.clone()
    };
    Ok((pk_q, expr))
}

async fn export_manifest_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    include_blobs: bool,
) -> Result<StoreExportManifest, ReadTxFailure> {
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let tag_tbl = qualify_table(pg_schema, "node_tag_index")?;
    let edges_tbl = qualify_table(pg_schema, "edges")?;
    let events_tbl = qualify_table(pg_schema, "events")?;
    let catalog_tbl = qualify_table(pg_schema, "store_tables")?;

    let sync_meta = read_sync_meta_tx(tx, pg_schema, scope).await?;
    let after_cursor = read_meta_u64_tx(tx, &meta_tbl, scope, "after_cursor", 0).await?;
    let active_nodes = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {nodes_tbl} WHERE scope = $1 AND NOT deleted"),
        scope,
    )
    .await?;
    let deleted_nodes = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {nodes_tbl} WHERE scope = $1 AND deleted"),
        scope,
    )
    .await?;
    let max_node_rows = tx
        .query(
            &format!("SELECT MAX(updated_at) FROM {nodes_tbl} WHERE scope = $1"),
            &[PgValue::text(scope)],
        )
        .await?;
    let max_node_updated_at = max_node_rows
        .first()
        .map(|r| r.get_opt_i64(0))
        .transpose()?
        .flatten();
    let node_tag_entries = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {tag_tbl} WHERE scope = $1"),
        scope,
    )
    .await?;
    let edges = count_one_tx(
        tx,
        &format!("SELECT COUNT(*) FROM {edges_tbl} WHERE scope = $1"),
        scope,
    )
    .await?;
    let ev_rows = tx
        .query(
            &format!("SELECT COUNT(*), MIN(seq), MAX(seq) FROM {events_tbl} WHERE scope = $1"),
            &[PgValue::text(scope)],
        )
        .await?;
    let (events, min_event_seq, max_event_seq) = match ev_rows.first() {
        Some(r) => (r.get_u64(0)?, r.get_opt_u64(1)?, r.get_opt_u64(2)?),
        None => (0, None, None),
    };

    let cat_rows = tx
        .query(
            &format!(
                "SELECT name, spec_json FROM {catalog_tbl} \
                 WHERE scope = $1 ORDER BY name COLLATE \"C\" ASC"
            ),
            &[PgValue::text(scope)],
        )
        .await?;
    let mut tables = Vec::with_capacity(cat_rows.len());
    for row in &cat_rows {
        let name = row.get_text(0)?;
        if is_core_table(&name) {
            continue;
        }
        validate_dynamic_table_name(&name)?;
        let spec_json = row.get_jsonb(1)?;
        let spec: TableSpec = serde_json::from_value(spec_json)
            .map_err(|e| format!("corrupt store_tables spec for '{name}': {e}"))?;
        let qt = qualify_table(pg_schema, &spec.name)?;
        let (row_count, version_sum, max_updated_at) = if spec.versioned {
            let stats = tx
                .query(
                    &format!(
                        "SELECT COUNT(*), COALESCE(SUM(\"version\"), 0)::TEXT, MAX(\"updated_at\") \
                         FROM {qt} WHERE \"scope\" = $1"
                    ),
                    &[PgValue::text(scope)],
                )
                .await?;
            match stats.first() {
                Some(r) => (
                    r.get_u64(0)?,
                    r.get_text(1)?.trim().parse::<u64>().ok(),
                    r.get_opt_i64(2)?,
                ),
                None => (0, Some(0), None),
            }
        } else {
            let cnt = count_one_tx(
                tx,
                &format!("SELECT COUNT(*) FROM {qt} WHERE \"scope\" = $1"),
                scope,
            )
            .await?;
            (cnt, None, None)
        };
        let affinity_inferred = !load_inferred_cols_tx(tx, pg_schema, scope, &spec.name)
            .await?
            .is_empty();
        tables.push(ExportTableInfo {
            spec,
            row_count,
            version_sum,
            max_updated_at,
            affinity_inferred,
        });
    }

    let blobs = if include_blobs {
        let blobs_tbl = qualify_table(pg_schema, "blobs")?;
        Some(
            count_one_tx(
                tx,
                &format!(
                    "SELECT COUNT(*) FROM {blobs_tbl} \
                     WHERE scope = $1 AND starts_with(path, 'blobs/')"
                ),
                scope,
            )
            .await?,
        )
    } else {
        None
    };

    Ok(StoreExportManifest {
        source_kind: "postgres".to_string(),
        sync_meta,
        after_cursor,
        active_nodes,
        deleted_nodes,
        node_tag_entries,
        edges,
        events,
        min_event_seq,
        max_event_seq,
        max_node_updated_at,
        tables,
        blobs,
    })
}

async fn export_nodes_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    after_id: Option<&str>,
    min_updated_at: Option<i64>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let mut sql = format!(
        "SELECT id, tags, owner, body, version, updated_at, deleted \
         FROM {nodes_tbl} WHERE scope = $1"
    );
    let mut params = vec![PgValue::text(scope)];
    if let Some(cur) = after_id {
        reject_nul_text(cur)?;
        params.push(PgValue::text(cur));
        sql.push_str(&format!(" AND id COLLATE \"C\" > ${}", params.len()));
    }
    if let Some(ts) = min_updated_at {
        params.push(PgValue::int64(ts));
        sql.push_str(&format!(" AND updated_at >= ${}", params.len()));
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(
        " ORDER BY id COLLATE \"C\" ASC LIMIT ${}",
        params.len()
    ));

    let pg_rows = tx.query(&sql, &params).await?;
    let mut rows: Vec<Node> = Vec::with_capacity(pg_rows.len().min(cap));
    let mut used = 0usize;
    let mut has_more = false;
    for raw in &pg_rows {
        let node = row_to_node(raw)?;
        let sz = approx_node_bytes(&node);
        if exceeds_page_budget(rows.len(), cap, used, sz) {
            has_more = true;
            break;
        }
        used = used.saturating_add(sz);
        rows.push(node);
    }
    let next_cursor = has_more
        .then(|| rows.last().map(|n| n.id.clone()))
        .flatten();
    Ok(StoreExportResult::Nodes { rows, next_cursor })
}

async fn export_tag_entries_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    after: Option<&ExportTagCursor>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let tag_tbl = qualify_table(pg_schema, "node_tag_index")?;
    let mut sql =
        format!("SELECT tag, node_id, source, created_at FROM {tag_tbl} WHERE scope = $1");
    let mut params = vec![PgValue::text(scope)];
    if let Some(cur) = after {
        reject_nul_text(&cur.tag)?;
        reject_nul_text(&cur.node_id)?;
        params.push(PgValue::text(&cur.tag));
        params.push(PgValue::text(&cur.node_id));
        sql.push_str(
            " AND (tag COLLATE \"C\" > $2 \
             OR (tag COLLATE \"C\" = $2 AND node_id COLLATE \"C\" > $3))",
        );
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(
        " ORDER BY tag COLLATE \"C\" ASC, node_id COLLATE \"C\" ASC LIMIT ${}",
        params.len()
    ));

    let pg_rows = tx.query(&sql, &params).await?;
    let has_more = pg_rows.len() > cap;
    let mut rows = Vec::with_capacity(pg_rows.len().min(cap));
    for r in pg_rows.iter().take(cap) {
        rows.push(NodeTagEntry {
            tag: r.get_text(0)?,
            node_id: r.get_text(1)?,
            source: r.get_text(2)?,
            created_at: r.get_i64(3)?,
        });
    }
    let next_cursor = has_more
        .then(|| {
            rows.last().map(|e| ExportTagCursor {
                tag: e.tag.clone(),
                node_id: e.node_id.clone(),
            })
        })
        .flatten();
    Ok(StoreExportResult::NodeTagEntries { rows, next_cursor })
}

async fn export_edges_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    after: Option<&ExportEdgeCursor>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let edges_tbl = qualify_table(pg_schema, "edges")?;
    let mut sql = format!("SELECT src, dst, kind, created_at FROM {edges_tbl} WHERE scope = $1");
    let mut params = vec![PgValue::text(scope)];
    if let Some(cur) = after {
        reject_nul_text(&cur.src)?;
        reject_nul_text(&cur.dst)?;
        reject_nul_text(&cur.kind)?;
        params.push(PgValue::text(&cur.src));
        params.push(PgValue::text(&cur.dst));
        params.push(PgValue::text(&cur.kind));
        sql.push_str(
            " AND (src COLLATE \"C\" > $2 \
             OR (src COLLATE \"C\" = $2 AND dst COLLATE \"C\" > $3) \
             OR (src COLLATE \"C\" = $2 AND dst COLLATE \"C\" = $3 AND kind COLLATE \"C\" > $4))",
        );
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(
        " ORDER BY src COLLATE \"C\" ASC, dst COLLATE \"C\" ASC, kind COLLATE \"C\" ASC LIMIT ${}",
        params.len()
    ));

    let pg_rows = tx.query(&sql, &params).await?;
    let has_more = pg_rows.len() > cap;
    let mut rows = Vec::with_capacity(pg_rows.len().min(cap));
    for r in pg_rows.iter().take(cap) {
        rows.push(Edge {
            src: r.get_text(0)?,
            dst: r.get_text(1)?,
            kind: r.get_text(2)?,
            created_at: r.get_i64(3)?,
        });
    }
    let next_cursor = has_more
        .then(|| {
            rows.last().map(|e| ExportEdgeCursor {
                src: e.src.clone(),
                dst: e.dst.clone(),
                kind: e.kind.clone(),
            })
        })
        .flatten();
    Ok(StoreExportResult::Edges { rows, next_cursor })
}

async fn export_events_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    after_seq: u64,
    through_seq: Option<u64>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let events_tbl = qualify_table(pg_schema, "events")?;
    let mut sql = format!(
        "SELECT seq, kind, actor, target, payload, created_at, client_op_id \
         FROM {events_tbl} WHERE scope = $1 AND seq > $2"
    );
    let mut params = vec![
        PgValue::text(scope),
        PgValue::int64(i64::try_from(after_seq).unwrap_or(i64::MAX)),
    ];
    if let Some(hi) = through_seq {
        params.push(PgValue::int64(i64::try_from(hi).unwrap_or(i64::MAX)));
        sql.push_str(&format!(" AND seq <= ${}", params.len()));
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(" ORDER BY seq ASC LIMIT ${}", params.len()));

    let pg_rows = tx.query(&sql, &params).await?;
    let mut rows: Vec<StoreEvent> = Vec::with_capacity(pg_rows.len().min(cap));
    let mut used = 0usize;
    let mut has_more = false;
    for raw in &pg_rows {
        let ev = row_to_event(raw)?;
        let sz = approx_event_bytes(&ev);
        if exceeds_page_budget(rows.len(), cap, used, sz) {
            has_more = true;
            break;
        }
        used = used.saturating_add(sz);
        rows.push(ev);
    }
    let next_cursor = has_more.then(|| rows.last().map(|e| e.seq)).flatten();
    Ok(StoreExportResult::Events { rows, next_cursor })
}

async fn resolve_export_table_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
) -> Result<TableSpec, ReadTxFailure> {
    let clean = validate_dynamic_table_name(table)?;
    let (spec, _) = load_table_spec_tx(tx, pg_schema, scope, clean)
        .await?
        .ok_or_else(|| format!("table '{clean}' does not exist"))?;
    Ok(spec)
}

async fn export_table_rows_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
    after_pk: Option<SqlVal>,
    min_updated_at: Option<i64>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let spec = resolve_export_table_tx(tx, pg_schema, scope, table).await?;
    let qt = qualify_table(pg_schema, &spec.name)?;
    let cols = select_cols_sql(&spec)?;
    let (_pk_q, pk_expr) = pk_order_expr(&spec)?;
    let mut sql = format!("SELECT {cols} FROM {qt} WHERE \"scope\" = $1");
    let mut params = vec![PgValue::text(scope)];
    if let Some(pk) = after_pk {
        let valid = spec.validate_pk(pk)?;
        params.push(sql_val_to_pg(&valid, spec.pk_col().ty)?);
        sql.push_str(&format!(" AND {pk_expr} > ${}", params.len()));
    }
    if let Some(ts) = min_updated_at.filter(|_| spec.versioned) {
        params.push(PgValue::int64(ts));
        sql.push_str(&format!(" AND \"updated_at\" >= ${}", params.len()));
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(" ORDER BY {pk_expr} ASC LIMIT ${}", params.len()));

    let pg_rows = tx.query(&sql, &params).await?;
    let mut rows = Vec::with_capacity(pg_rows.len().min(cap));
    let mut used = 0usize;
    let mut has_more = false;
    for raw in &pg_rows {
        let row = decode_row_data(raw, &spec)?;
        let sz = approx_row_bytes(&row);
        if exceeds_page_budget(rows.len(), cap, used, sz) {
            has_more = true;
            break;
        }
        used = used.saturating_add(sz);
        rows.push(row);
    }
    let next_cursor = has_more
        .then(|| {
            rows.last()
                .and_then(|r| r.columns.get(&spec.primary_key).cloned())
        })
        .flatten();
    Ok(StoreExportResult::TableRows { rows, next_cursor })
}

async fn export_table_keys_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    table: &str,
    after_pk: Option<SqlVal>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let spec = resolve_export_table_tx(tx, pg_schema, scope, table).await?;
    let qt = qualify_table(pg_schema, &spec.name)?;
    let (pk_q, pk_expr) = pk_order_expr(&spec)?;
    let pk_ty = spec.pk_col().ty;
    let sel = if spec.versioned {
        format!("{pk_q}, \"version\", \"updated_at\"")
    } else {
        pk_q
    };
    let mut sql = format!("SELECT {sel} FROM {qt} WHERE \"scope\" = $1");
    let mut params = vec![PgValue::text(scope)];
    if let Some(pk) = after_pk {
        let valid = spec.validate_pk(pk)?;
        params.push(sql_val_to_pg(&valid, pk_ty)?);
        sql.push_str(&format!(" AND {pk_expr} > ${}", params.len()));
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(" ORDER BY {pk_expr} ASC LIMIT ${}", params.len()));

    let pg_rows = tx.query(&sql, &params).await?;
    let has_more = pg_rows.len() > cap;
    let mut rows = Vec::with_capacity(pg_rows.len().min(cap));
    for r in pg_rows.iter().take(cap) {
        let pk = pg_decode_col(r, 0, pk_ty, false)?;
        let (version, updated_at) = if spec.versioned {
            (Some(r.get_u64(1)?), Some(r.get_i64(2)?))
        } else {
            (None, None)
        };
        rows.push(ExportTableKey {
            pk,
            version,
            updated_at,
        });
    }
    let next_cursor = has_more
        .then(|| rows.last().map(|k| k.pk.clone()))
        .flatten();
    Ok(StoreExportResult::TableKeys { rows, next_cursor })
}

async fn export_blobs_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    after_path: Option<&str>,
    limit: Option<usize>,
) -> Result<StoreExportResult, ReadTxFailure> {
    let cap = clamp_export_limit(limit);
    let blobs_tbl = qualify_table(pg_schema, "blobs")?;
    let mut sql = format!(
        "SELECT path, sha256, size_bytes FROM {blobs_tbl} \
         WHERE scope = $1 AND starts_with(path, 'blobs/')"
    );
    let mut params = vec![PgValue::text(scope)];
    if let Some(cur) = after_path {
        reject_nul_text(cur)?;
        params.push(PgValue::text(cur));
        sql.push_str(&format!(" AND path COLLATE \"C\" > ${}", params.len()));
    }
    params.push(PgValue::int64(fetch_limit_i64(cap)));
    sql.push_str(&format!(
        " ORDER BY path COLLATE \"C\" ASC LIMIT ${}",
        params.len()
    ));

    let pg_rows = tx.query(&sql, &params).await?;
    let has_more = pg_rows.len() > cap;
    let mut rows = Vec::with_capacity(pg_rows.len().min(cap));
    for r in pg_rows.iter().take(cap) {
        rows.push(ExportBlobMeta {
            path: r.get_text(0)?,
            sha256: r.get_text(1)?,
            size_bytes: r.get_u64(2)?,
        });
    }
    let next_cursor = has_more
        .then(|| rows.last().map(|b| b.path.clone()))
        .flatten();
    Ok(StoreExportResult::Blobs { rows, next_cursor })
}

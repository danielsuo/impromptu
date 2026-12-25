//! Thin `/api/views/{annotations,saved-filters,rollups,triggers}` + staged-approval & selection
//! HTTP relay handlers (zero `impromptu_views` dependency; viewer-scoped weak `ETag`/`304` on GETs).

use super::*;

pub(super) fn overlay_routes() -> Router<AppState> {
    let lim = || DefaultBodyLimit::max(MAX_VIEWS_BODY_BYTES);
    Router::new()
        .route(
            "/api/views/annotations",
            get(handle_list_annotations).post(handle_save_annotation).layer(lim()),
        )
        .route("/api/views/annotations/{id}/delete", post(handle_delete_annotation).layer(lim()))
        .route(
            "/api/views/saved-filters",
            get(handle_list_saved_filters).post(handle_save_saved_filter).layer(lim()),
        )
        .route(
            "/api/views/saved-filters/{id}/delete",
            post(handle_delete_saved_filter).layer(lim()),
        )
        .route(
            "/api/views/rollups",
            get(handle_list_rollups).post(handle_save_rollup).layer(lim()),
        )
        .route("/api/views/rollups/{id}/delete", post(handle_delete_rollup).layer(lim()))
        .route(
            "/api/views/triggers",
            get(handle_list_triggers).post(handle_save_trigger).layer(lim()),
        )
        .route("/api/views/triggers/presence", post(handle_trigger_presence).layer(lim()))
        .route("/api/views/triggers/{id}/delete", post(handle_delete_trigger).layer(lim()))
}

async fn overlay_etag_ok(
    ctx: &ReqCtx<'_>,
    method: &Method,
    headers: &HeaderMap,
    auth: Option<&AuthContext>,
    mut body: Value,
) -> Result<Response, ApiErr> {
    const LIST_SPECS: &[(&str, &str, Option<&str>)] = &[
        ("annotations", "/annotation/instance_id", Some("total_class_annotations")),
        ("saved_filters", "/saved_filter/instance_id", Some("total_class_saved_filters")),
        ("rollups", "/rollup/instance_id", Some("total_class_rollups")),
        ("triggers", "/instance_id", None),
    ];
    let mut iids = std::collections::BTreeSet::new();
    for &(key, ptr, _) in LIST_SPECS {
        if let Some(arr) = body.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(iid) = item.pointer(ptr).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    iids.insert(iid.to_string());
                }
            }
        }
    }
    let scope = compute_viewer_etag_scope(&ctx.s.cfg, headers, auth);
    let st = ctx.target.store.clone();
    let viewer = ctx.vc.caller.principal.clone();
    let multi_user = ctx.vc.multi_user;
    let (uid, hidden) = blocking(move || {
        let uid = st.read_snapshot(Vec::new()).map_err(ApiErr::from)?.store_uid;
        let mut hidden = std::collections::BTreeSet::new();
        for iid in iids {
            if let Some(n) = st.node_get(&iid).map_err(ApiErr::from)? {
                if !n.deleted && n.has_tag("view_instance") {
                    let ws = n.body.pointer("/placement/workspace_scope").and_then(Value::as_str);
                    if !is_instance_visible_to_principal(&n.owner, ws, &viewer, multi_user) {
                        hidden.insert(iid);
                    }
                }
            }
        }
        Ok::<_, ApiErr>((uid, hidden))
    })
    .await?;
    if !hidden.is_empty() {
        for &(key, ptr, total_key) in LIST_SPECS {
            let removed = if let Some(arr) = body.get_mut(key).and_then(Value::as_array_mut) {
                let before = arr.len();
                arr.retain(|item| {
                    item.pointer(ptr)
                        .and_then(Value::as_str)
                        .is_none_or(|iid| !hidden.contains(iid))
                });
                before - arr.len()
            } else {
                0
            };
            if removed > 0 {
                if let Some(tk) = total_key {
                    if let Some(cur) = body.get(tk).and_then(Value::as_u64) {
                        body[tk] = json!(cur.saturating_sub(removed as u64));
                    }
                }
            }
        }
    }
    let payload = encode_json_payload(&body)?;
    let etag = weak_content_etag("views", &scope, &[&ctx.target.store_id, &uid], &payload.raw);
    Ok(build_private_weak_etag_response(method, headers, etag, payload.raw, payload.gzip))
}

fn require_q_class_id(q: &HashMap<String, String>, p: &mut Map<String, Value>) -> Result<(), ApiErr> {
    let raw = opt_trimmed(q.get("class_id").map(String::as_str))
        .ok_or_else(|| ApiErr::bad("missing required query 'class_id'"))?;
    p.insert("class_id".into(), json!(clean_id(&raw, "class_id")?));
    Ok(())
}

pub(super) async fn handle_approve_staged(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(
        &s,
        &headers,
        auth.as_ref(),
        &q,
        WriteOp {
            method: "views/class_approve_staged",
            tool: "view_class_approve_staged",
            path_field: Some(("class_id", id)),
            bytes,
        },
    )
    .await
}

pub(super) async fn handle_select_instance(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(
        &s,
        &headers,
        auth.as_ref(),
        &q,
        WriteOp {
            method: "views/instance_select",
            tool: "view_instance_select",
            path_field: Some(("instance_id", id)),
            bytes,
        },
    )
    .await
}

async fn handle_list_annotations(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let mut p = ctx.store_map();
    require_q_class_id(&q, &mut p)?;
    put_q_str(&q, &mut p, "instance_id");
    put_q_str(&q, &mut p, "target_id");
    put_q_bool(&q, &mut p, "starred_only")?;
    put_q_bool(&q, &mut p, "include_orphaned")?;
    put_q_u64(&q, &mut p, "limit")?;
    let body = ctx.call("views/annotation_list", "view_annotation_list", Value::Object(p)).await?;
    overlay_etag_ok(&ctx, &method, &headers, auth.as_ref().map(|e| &e.0), body).await
}

async fn handle_save_annotation(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/annotation_save", tool: "view_annotation_save", path_field: None, bytes }).await
}

async fn handle_delete_annotation(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/annotation_delete", tool: "view_annotation_delete", path_field: Some(("annotation_id", id)), bytes }).await
}

async fn handle_list_saved_filters(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let mut p = ctx.store_map();
    require_q_class_id(&q, &mut p)?;
    put_q_str(&q, &mut p, "instance_id");
    put_q_bool(&q, &mut p, "include_orphaned")?;
    put_q_u64(&q, &mut p, "limit")?;
    let body = ctx.call("views/saved_filter_list", "view_saved_filter_list", Value::Object(p)).await?;
    overlay_etag_ok(&ctx, &method, &headers, auth.as_ref().map(|e| &e.0), body).await
}

async fn handle_save_saved_filter(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/saved_filter_save", tool: "view_saved_filter_save", path_field: None, bytes }).await
}

async fn handle_delete_saved_filter(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/saved_filter_delete", tool: "view_saved_filter_delete", path_field: Some(("filter_id", id)), bytes }).await
}

async fn handle_list_rollups(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let mut p = ctx.store_map();
    require_q_class_id(&q, &mut p)?;
    put_q_str(&q, &mut p, "instance_id");
    put_q_bool(&q, &mut p, "include_orphaned")?;
    put_q_u64(&q, &mut p, "limit")?;
    let body = ctx.call("views/rollup_list", "view_rollup_list", Value::Object(p)).await?;
    overlay_etag_ok(&ctx, &method, &headers, auth.as_ref().map(|e| &e.0), body).await
}

async fn handle_save_rollup(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/rollup_save", tool: "view_rollup_save", path_field: None, bytes }).await
}

async fn handle_delete_rollup(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/rollup_delete", tool: "view_rollup_delete", path_field: Some(("rollup_id", id)), bytes }).await
}

async fn handle_list_triggers(
    State(s): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let Some(ctx) = ReqCtx::open_read(&s, &headers, auth.as_ref(), &q).await? else {
        return Ok(disabled_resp());
    };
    let mut p = ctx.store_map();
    put_q_str(&q, &mut p, "class_id");
    put_q_str(&q, &mut p, "instance_id");
    put_q_u64(&q, &mut p, "limit")?;
    let body = ctx.call("views/trigger_list", "view_trigger_list", Value::Object(p)).await?;
    overlay_etag_ok(&ctx, &method, &headers, auth.as_ref().map(|e| &e.0), body).await
}

async fn handle_save_trigger(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/trigger_save", tool: "view_trigger_save", path_field: None, bytes }).await
}

async fn handle_trigger_presence(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/trigger_presence", tool: "view_trigger_presence", path_field: None, bytes }).await
}

async fn handle_delete_trigger(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    run_write_op(&s, &headers, auth.as_ref(), &q, WriteOp { method: "views/trigger_delete", tool: "view_trigger_delete", path_field: Some(("trigger_id", id)), bytes }).await
}

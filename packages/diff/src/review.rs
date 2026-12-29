//! Multi-party review sync (`diff/ingest_review`), review reads & re-anchoring (`diff/review`,
//! `diff/reanchor`), `client_op_id`-idempotent human-gated `diff/submit_review`, and comment
//! thread mutations (`diff/reply`, `diff/addressed`, `diff/resolve`).

use super::*;

pub(super) fn snapshot_node_unchanged(
    existing: &Node,
    tags: &[String],
    body_map: &serde_json::Map<String, Value>,
) -> bool {
    if existing.deleted {
        return false;
    }
    let Some(old_obj) = existing.body.as_object() else {
        return false;
    };
    let old_tags: BTreeSet<String> = existing.tags.iter().cloned().collect();
    let new_tags: BTreeSet<String> =
        tags.iter().map(|t| normalize_tag(t).unwrap_or_else(|_| t.clone())).collect();
    if old_tags != new_tags {
        return false;
    }
    let old_count = old_obj.keys().filter(|k| k.as_str() != "updated_at_ms").count();
    let new_count = body_map.keys().filter(|k| k.as_str() != "updated_at_ms").count();
    if old_count != new_count {
        return false;
    }
    body_map
        .iter()
        .filter(|(k, _)| k.as_str() != "updated_at_ms")
        .all(|(k, v)| old_obj.get(k) == Some(v))
}

pub(super) fn decode_det_tour(
    node: &Node,
    snapshot_hash: &str,
    base_snapshot_hash: Option<&str>,
) -> Option<ChangeTour> {
    if node.deleted {
        return None;
    }
    let t = serde_json::from_value::<ChangeTour>(node.body.get("tour")?.clone()).ok()?;
    (t.snapshot_hash == snapshot_hash
        && t.base_snapshot_hash.as_deref() == base_snapshot_hash
        && t.coverage.verified)
        .then_some(t)
}

fn read_snapshot_chunked(
    store: &dyn StoreBackend,
    reads: Vec<StoreRead>,
) -> Result<Vec<StoreReadResult>, DiffError> {
    if reads.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(reads.len());
    for chunk in reads.chunks(MAX_SNAPSHOT_READS) {
        let snap = store.read_snapshot(chunk.to_vec()).map_err(DiffError::Internal)?;
        if snap.results.len() != chunk.len() {
            return Err(DiffError::Internal(format!(
                "store snapshot returned {} results for {} reads",
                snap.results.len(),
                chunk.len()
            )));
        }
        out.extend(snap.results);
    }
    Ok(out)
}

fn nodes_by_tags_read(tags: Vec<String>) -> StoreRead {
    StoreRead::Nodes {
        owner: None,
        tags,
        any_tags: Vec::new(),
        exclude_tags: Vec::new(),
        order_by: None,
        limit: None,
    }
}

fn expect_node(res: Option<StoreReadResult>, label: &str) -> Result<Option<Node>, DiffError> {
    match res {
        Some(StoreReadResult::Node(n)) => Ok(n.filter(|x| !x.deleted)),
        _ => Err(DiffError::Internal(format!("unexpected snapshot result for {label}"))),
    }
}

fn expect_nodes(res: Option<StoreReadResult>, label: &str) -> Result<Vec<Node>, DiffError> {
    match res {
        Some(StoreReadResult::Nodes(ns)) => Ok(ns),
        _ => Err(DiffError::Internal(format!("unexpected snapshot result for {label}"))),
    }
}

impl DiffEngine {
    // -----------------------------------------------------------------------
    // `diff/ingest_review`, `diff/review`, `diff/reanchor`
    // -----------------------------------------------------------------------

    /// Idempotently and non-destructively ingests an inbound [`ReviewSyncDelta`] into
    /// `drev:<change_key>` and `dcmt-ext-<sha256_32hex>` Store nodes (`specs/diff-mode.md` §7.1).
    ///
    /// Preserves local `derived_from` edges, `resolution_ref`, local `in_progress`/`addressed`
    /// overlays, staged `local_draft`/`local_only` replies, and any foreign tags; omits
    /// `message`/`post`/`cl` tags; reopens `resolved` threads when reopened or replied to
    /// remotely; emits `await_targets` on lifecycle events; and NEVER auto-spawns tasks.
    pub fn ingest_review(
        &self,
        caller: &Caller,
        req: &DiffIngestReviewReq,
    ) -> Result<DiffIngestReviewResp, DiffError> {
        let delta = &req.delta;
        if delta.schema_version != DIFF_SCHEMA_VERSION {
            return Err(DiffError::Invalid(format!(
                "unsupported ReviewSyncDelta.schema_version {} (expected {DIFF_SCHEMA_VERSION})",
                delta.schema_version
            )));
        }
        if delta.review.schema_version != DIFF_SCHEMA_VERSION {
            return Err(DiffError::Invalid(format!(
                "unsupported ReviewState.schema_version {} (expected {DIFF_SCHEMA_VERSION})",
                delta.review.schema_version
            )));
        }
        let cref = ChangeRef::parse(&delta.review.change_ref).map_err(DiffError::Invalid)?;
        validate_provider_id(&delta.review.provider).map_err(DiffError::Invalid)?;
        validate_rev_spec("review.latest_rev", &delta.review.latest_rev)
            .map_err(DiffError::Invalid)?;

        let provider = delta.review.provider.clone();
        let change_key = compute_change_key(&provider, cref.as_str());
        let change_tag = format!("{TAG_PREFIX_CHANGE}{change_key}");
        let rev_node_id = review_node_id(&change_key);
        let now_ms = now_unix_ms();

        let existing_comments = self
            .store
            .node_query(NodeQuery {
                tags: vec![TAG_DIFF_COMMENT.into(), change_tag.clone()],
                ..Default::default()
            })
            .map_err(DiffError::Internal)?;

        let mut by_id: BTreeMap<String, Node> = BTreeMap::new();
        let mut by_ext_id: BTreeMap<String, String> = BTreeMap::new();
        let mut root_by_ext_thread: BTreeMap<String, String> = BTreeMap::new();
        for n in existing_comments {
            if n.deleted {
                continue;
            }
            if let Some(ext_id) = n.body.pointer("/external/external_id").and_then(Value::as_str) {
                if n.body.pointer("/external/provider").and_then(Value::as_str)
                    == Some(provider.as_str())
                {
                    by_ext_id.insert(ext_id.to_string(), n.id.clone());
                }
            }
            if !has_tag(&n.tags, TAG_DIFF_REPLY) {
                if let Some(tid) =
                    n.body.pointer("/external/external_thread_id").and_then(Value::as_str)
                {
                    root_by_ext_thread.insert(tid.to_string(), n.id.clone());
                }
            }
            by_id.insert(n.id.clone(), n);
        }

        // Pre-validate all upserts and compute deterministic node IDs (matching local comments that
        // already recorded `external.external_id` from a `PublishReceipt` to avoid echo duplicates).
        let mut prepared = Vec::with_capacity(delta.upserts.len());
        let mut batch_ext_to_id = by_ext_id.clone();
        for up in &delta.upserts {
            let ext_id = up.external_id.trim();
            let ext_tid = up.external_thread_id.trim();
            if ext_id.is_empty() || ext_tid.is_empty() {
                return Err(DiffError::Invalid(
                    "ReviewCommentUpsert requires non-empty external_id and external_thread_id"
                        .into(),
                ));
            }
            let body_text = clean_comment_body(&up.body)?;
            let anchor =
                validate_and_normalize_anchor(up.anchor.clone()).map_err(DiffError::Invalid)?;
            let pub_state = up.publish_state.unwrap_or(PublishState::Published);
            if pub_state == PublishState::LocalOnly {
                return Err(DiffError::Invalid(
                    "remote ReviewCommentUpsert cannot set publish_state = local_only".into(),
                ));
            }
            let node_id = by_ext_id
                .get(ext_id)
                .cloned()
                .unwrap_or_else(|| external_comment_node_id(&provider, &change_key, ext_id));
            batch_ext_to_id.insert(ext_id.to_string(), node_id.clone());
            let is_reply = up.parent_external_id.as_deref().is_some_and(|p| !p.trim().is_empty())
                || (ext_tid != ext_id && root_by_ext_thread.contains_key(ext_tid));
            if !is_reply {
                root_by_ext_thread.entry(ext_tid.to_string()).or_insert_with(|| node_id.clone());
            }
            prepared.push((node_id, is_reply, anchor, body_text, pub_state, up));
        }

        let mut pre: Vec<Precondition> = Vec::new();
        let mut ops: Vec<CommitOp> = Vec::new();
        let mut upserted_ids: Vec<String> = Vec::new();
        let mut reopened_ids: Vec<String> = Vec::new();
        let mut resolved_ids: Vec<String> = Vec::new();
        let mut deleted_ids: Vec<String> = Vec::new();
        let mut final_root_status: BTreeMap<String, CommentStatus> = BTreeMap::new();
        for (id, node) in &by_id {
            if !has_tag(&node.tags, TAG_DIFF_REPLY) {
                final_root_status.insert(id.clone(), comment_status_of(node));
            }
        }

        // Track threads that received a new non-resolved remote reply so `resolved` roots reopen.
        let mut threads_to_reopen: BTreeSet<String> = BTreeSet::new();
        let mut seen_upsert_ids: BTreeSet<String> = BTreeSet::new();

        for (node_id, is_reply, anchor, body_text, pub_state, up) in prepared {
            if !seen_upsert_ids.insert(node_id.clone()) {
                return Err(DiffError::Invalid(format!(
                    "duplicate external_id '{}' in ReviewSyncDelta.upserts",
                    up.external_id
                )));
            }
            let ext_meta = ExternalCommentMeta {
                provider: provider.clone(),
                external_id: up.external_id.trim().to_string(),
                external_thread_id: up.external_thread_id.trim().to_string(),
                external_url: up.external_url.clone(),
                remote_resolved: up.remote_resolved,
                remote_etag: up.remote_etag.clone(),
                start_column: up.start_column,
                end_column: up.end_column,
                reply_action: up.reply_action.clone(),
                resolved_reason: up.resolved_reason.clone(),
                provider_meta: up.provider_meta.clone(),
            };
            let parent_id = if is_reply {
                up.parent_external_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .and_then(|pe| batch_ext_to_id.get(pe).cloned())
                    .or_else(|| root_by_ext_thread.get(ext_meta.external_thread_id.as_str()).cloned())
                    .filter(|pid| pid != &node_id)
            } else {
                None
            };

            if let Some(existing) = by_id.get(&node_id) {
                let prev_status = comment_status_of(existing);
                let prev_pub = comment_publish_of(existing);
                let prev_kind = comment_kind_of(existing);
                let prev_author_kind = comment_author_kind_of(existing);
                let linked_tasks = self.linked_task_ids(&node_id)?;
                let has_active_task = self.any_task_active(&linked_tasks)?;

                // Never overwrite a local `local_only` or `local_draft` comment's publish state.
                let next_pub = if matches!(prev_pub, PublishState::LocalOnly | PublishState::LocalDraft)
                {
                    prev_pub
                } else {
                    pub_state
                };

                let (next_status, remote_badge) = match up.remote_resolved {
                    Some(true) if up.status == Some(CommentStatus::Open) => {
                        if prev_status == CommentStatus::Resolved {
                            (CommentStatus::Open, true)
                        } else {
                            (prev_status, true)
                        }
                    }
                    Some(true) => {
                        if has_active_task || prev_status == CommentStatus::InProgress {
                            (prev_status, true)
                        } else {
                            let can_close = caller.is_human()
                                || caller.is_store()
                                || prev_author_kind != AuthorKind::Human
                                || !matches!(
                                    prev_kind,
                                    CommentKind::Action | CommentKind::Question
                                );
                            if can_close {
                                (CommentStatus::Resolved, false)
                            } else {
                                (prev_status, true)
                            }
                        }
                    }
                    Some(false) => {
                        if prev_status == CommentStatus::Resolved {
                            (CommentStatus::Open, false)
                        } else {
                            // Preserve `open`, `in_progress`, and `addressed` local overlays.
                            (prev_status, false)
                        }
                    }
                    None => (prev_status, false),
                };

                pre.push(Precondition::NodeVersion {
                    id: node_id.clone(),
                    expected: existing.version,
                });

                // Incremental tag updates preserve foreign tags (never replacing full tag set).
                let mut remove_tags = Vec::new();
                let mut add_tags = Vec::new();
                if next_status != prev_status {
                    remove_tags.push(format!("{TAG_PREFIX_STATUS}{}", prev_status.as_str()));
                    add_tags.push(format!("{TAG_PREFIX_STATUS}{}", next_status.as_str()));
                }
                if next_pub != prev_pub {
                    remove_tags.push(format!("{TAG_PREFIX_PUBLISH}{}", prev_pub.as_str()));
                    add_tags.push(format!("{TAG_PREFIX_PUBLISH}{}", next_pub.as_str()));
                }
                if up.kind != prev_kind
                    && (caller.is_human()
                        || caller.is_store()
                        || prev_author_kind != AuthorKind::Human)
                {
                    remove_tags.push(format!("{TAG_PREFIX_KIND}{}", prev_kind.as_str()));
                    add_tags.push(format!("{TAG_PREFIX_KIND}{}", up.kind.as_str()));
                }
                if !remove_tags.is_empty() {
                    ops.push(CommitOp::RemoveTags {
                        id: node_id.clone(),
                        tags: remove_tags,
                        actor: OMITTED_ACTOR.into(),
                    });
                }
                if !add_tags.is_empty() {
                    ops.push(CommitOp::AddTags {
                        id: node_id.clone(),
                        tags: add_tags,
                        actor: OMITTED_ACTOR.into(),
                    });
                }

                // Preserve `anchor`, `resolution_ref`, `propose_resolve`, and local fields via
                // RFC 7396 merge patch (never touching `anchor` or `resolution_ref`).
                let mut patch_map = serde_json::Map::new();
                patch_map.insert("body".into(), json!(body_text));
                patch_map.insert("status".into(), json!(next_status));
                patch_map.insert("publish_state".into(), json!(next_pub));
                patch_map.insert("remote_resolved_badge".into(), json!(remote_badge));
                patch_map.insert(
                    "external".into(),
                    serde_json::to_value(&ext_meta).map_err(|e| DiffError::Internal(e.to_string()))?,
                );
                if caller.is_human()
                    || caller.is_store()
                    || prev_author_kind != AuthorKind::Human
                    || up.author.kind == AuthorKind::Human
                {
                    patch_map.insert(
                        "author".into(),
                        serde_json::to_value(&up.author)
                            .map_err(|e| DiffError::Internal(e.to_string()))?,
                    );
                }
                if let Some(ref f) = up.finding {
                    patch_map.insert(
                        "finding".into(),
                        serde_json::to_value(f).map_err(|e| DiffError::Internal(e.to_string()))?,
                    );
                }
                if let Some(ref sf) = up.suggested_fix {
                    patch_map.insert(
                        "suggested_fix".into(),
                        serde_json::to_value(sf).map_err(|e| DiffError::Internal(e.to_string()))?,
                    );
                }
                patch_map.insert("updated_at_ms".into(), json!(up.updated_at_ms.unwrap_or(now_ms)));
                ops.push(CommitOp::PatchNode {
                    id: node_id.clone(),
                    patch: Value::Object(patch_map),
                    actor: OMITTED_ACTOR.into(),
                });

                if !has_tag(&existing.tags, TAG_DIFF_REPLY) {
                    final_root_status.insert(node_id.clone(), next_status);
                }
                if prev_status == CommentStatus::Resolved && next_status == CommentStatus::Open {
                    reopened_ids.push(node_id.clone());
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_DIFF_COMMENT_REOPENED.into(),
                        actor: OMITTED_ACTOR.into(),
                        target: format!("node:{node_id}"),
                        payload: json!({
                            "comment_id": node_id,
                            "change_ref": cref.as_str(),
                            "change_key": change_key,
                            "source": "remote_sync",
                            "await_targets": [],
                        }),
                    });
                } else if prev_status != CommentStatus::Resolved
                    && next_status == CommentStatus::Resolved
                {
                    resolved_ids.push(node_id.clone());
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_DIFF_COMMENT_RESOLVED.into(),
                        actor: OMITTED_ACTOR.into(),
                        target: format!("node:{node_id}"),
                        payload: json!({
                            "comment_id": node_id,
                            "change_ref": cref.as_str(),
                            "change_key": change_key,
                            "remote_resolved": true,
                            "await_targets": [],
                        }),
                    });
                }
                upserted_ids.push(node_id);
            } else {
                // Brand-new imported comment.
                let remote_closed =
                    up.remote_resolved == Some(true) && up.status != Some(CommentStatus::Open);
                let init_status = if (remote_closed || up.status == Some(CommentStatus::Resolved))
                    && (caller.is_human()
                        || caller.is_store()
                        || up.author.kind != AuthorKind::Human
                        || !matches!(up.kind, CommentKind::Action | CommentKind::Question))
                {
                    CommentStatus::Resolved
                } else {
                    CommentStatus::Open
                };
                let created_ms = up.created_at_ms.unwrap_or(now_ms);
                let updated_ms = up.updated_at_ms.unwrap_or(created_ms);
                let mut tags = comment_tags(
                    &change_key,
                    up.kind,
                    up.author.kind,
                    pub_state,
                    init_status,
                    parent_id.is_some(),
                );
                tags.sort();
                let mut body_map = serde_json::Map::new();
                body_map.insert("change_ref".into(), json!(cref.as_str()));
                body_map.insert("change_key".into(), json!(change_key));
                body_map.insert("kind".into(), json!(up.kind));
                body_map.insert("status".into(), json!(init_status));
                body_map.insert("publish_state".into(), json!(pub_state));
                body_map.insert(
                    "anchor".into(),
                    serde_json::to_value(&anchor).map_err(|e| DiffError::Internal(e.to_string()))?,
                );
                body_map.insert("body".into(), json!(body_text));
                body_map.insert(
                    "author".into(),
                    serde_json::to_value(&up.author)
                        .map_err(|e| DiffError::Internal(e.to_string()))?,
                );
                if let Some(ref f) = up.finding {
                    body_map.insert(
                        "finding".into(),
                        serde_json::to_value(f).map_err(|e| DiffError::Internal(e.to_string()))?,
                    );
                }
                if let Some(ref sf) = up.suggested_fix {
                    body_map.insert(
                        "suggested_fix".into(),
                        serde_json::to_value(sf).map_err(|e| DiffError::Internal(e.to_string()))?,
                    );
                }
                body_map.insert(
                    "external".into(),
                    serde_json::to_value(&ext_meta)
                        .map_err(|e| DiffError::Internal(e.to_string()))?,
                );
                if remote_closed && init_status != CommentStatus::Resolved {
                    body_map.insert("remote_resolved_badge".into(), json!(true));
                }
                if let Some(ref pid) = parent_id {
                    body_map.insert("parent_id".into(), json!(pid));
                }
                body_map.insert("created_at_ms".into(), json!(created_ms));
                body_map.insert("updated_at_ms".into(), json!(updated_ms));

                pre.push(Precondition::NodeVersion { id: node_id.clone(), expected: 0 });
                ops.push(CommitOp::PutNode {
                    id: Some(node_id.clone()),
                    tags,
                    owner: OMITTED_ACTOR.into(),
                    body: Value::Object(body_map),
                });
                if let Some(ref pid) = parent_id {
                    ops.push(CommitOp::PutEdge {
                        actor: OMITTED_ACTOR.into(),
                        src: node_id.clone(),
                        dst: Handle::Node(pid.clone()),
                        kind: Some(EDGE_KIND_REPLIES_TO.into()),
                    });
                    if up.remote_resolved != Some(true) {
                        threads_to_reopen.insert(pid.clone());
                    }
                } else {
                    final_root_status.insert(node_id.clone(), init_status);
                }
                if init_status == CommentStatus::Resolved {
                    resolved_ids.push(node_id.clone());
                } else {
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_DIFF_COMMENT_PUBLISHED.into(),
                        actor: OMITTED_ACTOR.into(),
                        target: format!("node:{node_id}"),
                        payload: json!({
                            "comment_id": node_id,
                            "change_ref": cref.as_str(),
                            "change_key": change_key,
                            "kind": up.kind,
                            "source": "remote_sync",
                            "await_targets": [],
                        }),
                    });
                }
                upserted_ids.push(node_id);
            }
        }

        // Reopen existing `resolved` root threads that received a new remote reply and weren't
        // already updated in `upserts`.
        for root_id in threads_to_reopen {
            if seen_upsert_ids.contains(&root_id) {
                continue;
            }
            if let Some(root) = by_id.get(&root_id) {
                if comment_status_of(root) == CommentStatus::Resolved {
                    pre.push(Precondition::NodeVersion {
                        id: root_id.clone(),
                        expected: root.version,
                    });
                    ops.push(CommitOp::RemoveTags {
                        id: root_id.clone(),
                        tags: vec![format!("{TAG_PREFIX_STATUS}resolved")],
                        actor: OMITTED_ACTOR.into(),
                    });
                    ops.push(CommitOp::AddTags {
                        id: root_id.clone(),
                        tags: vec![format!("{TAG_PREFIX_STATUS}open")],
                        actor: OMITTED_ACTOR.into(),
                    });
                    ops.push(CommitOp::PatchNode {
                        id: root_id.clone(),
                        patch: json!({
                            "status": "open",
                            "remote_resolved_badge": false,
                            "updated_at_ms": now_ms,
                        }),
                        actor: OMITTED_ACTOR.into(),
                    });
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_DIFF_COMMENT_REOPENED.into(),
                        actor: OMITTED_ACTOR.into(),
                        target: format!("node:{root_id}"),
                        payload: json!({
                            "comment_id": root_id,
                            "change_ref": cref.as_str(),
                            "change_key": change_key,
                            "source": "remote_reply",
                            "await_targets": [],
                        }),
                    });
                    final_root_status.insert(root_id.clone(), CommentStatus::Open);
                    reopened_ids.push(root_id);
                }
            }
        }

        // Handle `deleted_ids` conservatively: only delete unlinked imported `dcmt-ext-*` comments
        // with no local `derived_from` tasks, `resolution_ref`, or `local_draft` replies.
        for raw_del in &delta.deleted_ids {
            let ext_id = raw_del.trim();
            if ext_id.is_empty() {
                continue;
            }
            let target_id = by_ext_id
                .get(ext_id)
                .cloned()
                .unwrap_or_else(|| external_comment_node_id(&provider, &change_key, ext_id));
            if seen_upsert_ids.contains(&target_id) || !target_id.starts_with(ID_PREFIX_COMMENT_EXT)
            {
                continue;
            }
            let Some(existing) = by_id.get(&target_id) else {
                continue;
            };
            if existing.body.get("resolution_ref").is_some_and(|v| !v.is_null()) {
                continue;
            }
            if !self.linked_task_ids(&target_id)?.is_empty() {
                continue;
            }
            if self.has_local_replies(&target_id, &by_id)? {
                continue;
            }
            pre.push(Precondition::NodeVersion { id: target_id.clone(), expected: existing.version });
            ops.push(CommitOp::DeleteNode { id: target_id.clone(), actor: OMITTED_ACTOR.into() });
            final_root_status.remove(&target_id);
            deleted_ids.push(target_id);
        }

        let computed_unresolved = final_root_status
            .values()
            .filter(|st| **st != CommentStatus::Resolved)
            .count() as u32;
        let mut review_state = delta.review.clone();
        review_state.change_ref = cref.as_str().to_string();
        review_state.unresolved_count = if delta.upserts.is_empty() && final_root_status.is_empty()
        {
            delta.review.unresolved_count
        } else {
            computed_unresolved
        };
        let review_status = derive_review_status(&review_state);
        let await_targets = derive_sync_await_targets(delta)?;

        let existing_rev = self.store.node_get(&rev_node_id).map_err(DiffError::Internal)?;
        let rev_body = json!({
            "change_key": change_key,
            "review": review_state,
            "sync_cursor": delta.next_cursor,
            "etag": delta.etag,
            "synced_at_ms": now_ms,
        });
        let desired_role_tag = format!("{TAG_PREFIX_ROLE}{}", review_state.viewer_relation.as_str());
        let desired_status_tag = format!("{TAG_PREFIX_STATUS}{}", review_status.as_str());
        let desired_provider_tag = format!("{TAG_PREFIX_PROVIDER}{provider}");

        if let Some(prev_rev) = existing_rev.filter(|n| !n.deleted) {
            pre.push(Precondition::NodeVersion {
                id: rev_node_id.clone(),
                expected: prev_rev.version,
            });
            let remove: Vec<String> = prev_rev
                .tags
                .iter()
                .filter(|t| {
                    (t.starts_with(TAG_PREFIX_ROLE) && **t != desired_role_tag)
                        || (t.starts_with(TAG_PREFIX_STATUS) && **t != desired_status_tag)
                        || (t.starts_with(TAG_PREFIX_PROVIDER) && **t != desired_provider_tag)
                })
                .cloned()
                .collect();
            let mut add = Vec::new();
            for req_tag in [
                TAG_DIFF_REVIEW.to_string(),
                change_tag.clone(),
                desired_provider_tag,
                desired_role_tag,
                desired_status_tag,
            ] {
                if !prev_rev.tags.contains(&req_tag) {
                    add.push(req_tag);
                }
            }
            if !remove.is_empty() {
                ops.push(CommitOp::RemoveTags {
                    id: rev_node_id.clone(),
                    tags: remove,
                    actor: OMITTED_ACTOR.into(),
                });
            }
            if !add.is_empty() {
                ops.push(CommitOp::AddTags {
                    id: rev_node_id.clone(),
                    tags: add,
                    actor: OMITTED_ACTOR.into(),
                });
            }
            ops.push(CommitOp::PatchNode {
                id: rev_node_id.clone(),
                patch: rev_body,
                actor: OMITTED_ACTOR.into(),
            });
        } else {
            pre.push(Precondition::NodeVersion { id: rev_node_id.clone(), expected: 0 });
            ops.push(CommitOp::PutNode {
                id: Some(rev_node_id.clone()),
                tags: vec![
                    TAG_DIFF_REVIEW.into(),
                    change_tag,
                    desired_provider_tag,
                    desired_role_tag,
                    desired_status_tag,
                ],
                owner: OMITTED_ACTOR.into(),
                body: rev_body,
            });
        }

        ops.push(CommitOp::EmitEvent {
            kind: EVENT_DIFF_REVIEW_SYNCED.into(),
            actor: OMITTED_ACTOR.into(),
            target: format!("node:{rev_node_id}"),
            payload: json!({
                "review_id": rev_node_id,
                "change_ref": cref.as_str(),
                "change_key": change_key,
                "provider": provider,
                "status": review_status,
                "latest_rev": review_state.latest_rev,
                "unresolved_count": review_state.unresolved_count,
                "upserted_count": upserted_ids.len(),
                "reopened_count": reopened_ids.len(),
                "await_targets": await_targets,
                "await_reason": delta.await_reason,
                "clear_awaits": delta.clear_awaits || review_status == ReviewStatus::Closed,
            }),
        });

        commit_diff_checked(self.store.as_ref(), caller, &pre, &ops)?;

        Ok(DiffIngestReviewResp {
            review_id: rev_node_id,
            change_key,
            review_status,
            upserted_ids,
            reopened_ids,
            resolved_ids,
            deleted_ids,
            unresolved_count: review_state.unresolved_count,
            await_targets,
        })
    }

    pub fn review(&self, caller: &Caller, req: &DiffReviewReq) -> Result<DiffReviewResp, DiffError> {
        let cref = ChangeRef::parse(&req.change_ref).map_err(DiffError::Invalid)?;
        if let Some(ref sh) = req.snapshot_hash {
            validate_rev_spec("snapshot_hash", sh).map_err(DiffError::Invalid)?;
        }
        let change_key = self.resolve_change_key(&cref)?;
        let change_tag = format!("{TAG_PREFIX_CHANGE}{change_key}");
        let cached_snap =
            lock_or_recover(&self.cache).get(&change_key, req.snapshot_hash.as_deref());
        let mut head_reads = vec![
            StoreRead::Node { id: review_node_id(&change_key) },
            nodes_by_tags_read(vec![TAG_DIFF_COMMENT.into(), change_tag.clone()]),
            StoreRead::Node { id: progress_node_id(&change_key, &caller.principal) },
            nodes_by_tags_read(vec![TAG_DIFF_TOUR.into(), change_tag]),
        ];
        let had_cached_snap = match &cached_snap {
            Some((snap, _)) => {
                head_reads.push(StoreRead::Node {
                    id: tour_node_id(
                        &change_key,
                        &snap.rev.snapshot_hash,
                        None,
                        DIFF_SCHEMA_VERSION,
                        GENERATOR_DETERMINISTIC,
                    ),
                });
                true
            }
            None => {
                head_reads.push(StoreRead::Node { id: snapshot_node_id(&change_key) });
                false
            }
        };
        let mut head_res = read_snapshot_chunked(self.store.as_ref(), head_reads)?.into_iter();
        let rev_node = expect_node(head_res.next(), "diff_review")?;
        let comment_nodes = expect_nodes(head_res.next(), "diff_comment")?;
        let prog_node = expect_node(head_res.next(), "diff_progress")?;
        let tour_nodes = expect_nodes(head_res.next(), "diff_tour")?;
        let fifth_node = expect_node(head_res.next(), "diff_snapshot_or_tour")?;

        let review = rev_node.as_ref().map(node_to_review_view).transpose()?;
        let target_snap = if had_cached_snap {
            cached_snap
        } else if let Some(ref sn) = fifth_node {
            match self.decode_stored_snapshot(sn)? {
                Some((snap, diffs))
                    if req.snapshot_hash.as_deref().is_none_or(|w| snap.rev.snapshot_hash == w) =>
                {
                    lock_or_recover(&self.cache).insert(snap.clone(), diffs.clone(), false);
                    Some((snap, diffs))
                }
                _ => None,
            }
        } else {
            None
        };

        let mut target_tour = match &target_snap {
            Some((snap, _)) => self
                .select_cached_tour(&tour_nodes, &snap.rev.snapshot_hash, None)
                .or_else(|| {
                    had_cached_snap
                        .then_some(fifth_node.as_ref())
                        .flatten()
                        .and_then(|n| decode_det_tour(n, &snap.rev.snapshot_hash, None))
                }),
            None => None,
        };
        let pending_det_tour_id = match (&target_snap, &target_tour, had_cached_snap) {
            (Some((snap, _)), None, false) => Some(tour_node_id(
                &change_key,
                &snap.rev.snapshot_hash,
                None,
                DIFF_SCHEMA_VERSION,
                GENERATOR_DETERMINISTIC,
            )),
            _ => None,
        };

        let live_comments: Vec<&Node> = comment_nodes.iter().filter(|n| !n.deleted).collect();
        let mut edge_reads = Vec::with_capacity(live_comments.len() + 1);
        for node in &live_comments {
            edge_reads.push(StoreRead::Edges {
                src: None,
                dst: Some(Handle::Node(node.id.clone()).as_str()),
                kind: Some(EDGE_KIND_DERIVED_FROM.into()),
            });
        }
        let mut reply_indices = Vec::new();
        for (idx, node) in live_comments.iter().enumerate() {
            if has_tag(&node.tags, TAG_DIFF_REPLY)
                && node.body.get("parent_id").and_then(Value::as_str).is_none()
            {
                reply_indices.push(idx);
                edge_reads.push(StoreRead::Edges {
                    src: Some(node.id.clone()),
                    dst: None,
                    kind: Some(EDGE_KIND_REPLIES_TO.into()),
                });
            }
        }
        if let Some(ref det_id) = pending_det_tour_id {
            edge_reads.push(StoreRead::Node { id: det_id.clone() });
        }
        let mut edge_res = read_snapshot_chunked(self.store.as_ref(), edge_reads)?.into_iter();

        let mut derived_srcs_by_idx: Vec<Vec<String>> = Vec::with_capacity(live_comments.len());
        let mut unique_srcs: BTreeSet<String> = BTreeSet::new();
        for _ in &live_comments {
            match edge_res.next() {
                Some(StoreReadResult::Edges(edges)) => {
                    let srcs: Vec<String> = edges.into_iter().map(|e| e.src).collect();
                    for s in &srcs {
                        unique_srcs.insert(s.clone());
                    }
                    derived_srcs_by_idx.push(srcs);
                }
                _ => return Err(DiffError::Internal("unexpected snapshot result for derived_from edges".into())),
            }
        }
        let mut reply_parents: BTreeMap<usize, String> = BTreeMap::new();
        for idx in reply_indices {
            if let Some(StoreReadResult::Edges(edges)) = edge_res.next() {
                if let Some(pid) =
                    edges.into_iter().find_map(|e| e.dst.strip_prefix("node:").map(str::to_string))
                {
                    reply_parents.insert(idx, pid);
                }
            }
        }
        if pending_det_tour_id.is_some() {
            if let (Some((snap, _)), Some(det_node)) =
                (&target_snap, expect_node(edge_res.next(), "det_tour")?)
            {
                target_tour = decode_det_tour(&det_node, &snap.rev.snapshot_hash, None);
            }
        }

        let mut valid_tasks: BTreeSet<String> = BTreeSet::new();
        if !unique_srcs.is_empty() {
            let task_reads = unique_srcs.into_iter().map(|id| StoreRead::Node { id }).collect();
            for res in read_snapshot_chunked(self.store.as_ref(), task_reads)? {
                if let Some(n) = expect_node(Some(res), "linked_task")? {
                    if has_tag(&n.tags, TAG_TASK) {
                        valid_tasks.insert(n.id);
                    }
                }
            }
        }

        let mut all_views = Vec::with_capacity(live_comments.len());
        let mut unresolved_count = 0u32;
        for (idx, node) in live_comments.into_iter().enumerate() {
            let parent_id = node
                .body
                .get("parent_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| reply_parents.remove(&idx));
            let linked_task_ids: BTreeSet<String> = derived_srcs_by_idx[idx]
                .iter()
                .filter(|s| valid_tasks.contains(*s))
                .cloned()
                .collect();
            let mut view = Self::node_to_comment_view_with(
                node,
                parent_id,
                linked_task_ids.into_iter().collect(),
            )?;
            if !view.is_reply && view.status != CommentStatus::Resolved {
                unresolved_count = unresolved_count.saturating_add(1);
            }
            if let Some((ref snap, ref diffs)) = target_snap {
                view.resolved_anchor =
                    Some(reanchor_comment(&view.anchor, snap, diffs, target_tour.as_ref()));
            }
            all_views.push(view);
        }
        all_views.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then_with(|| a.id.cmp(&b.id)));

        let unresolved_roots: BTreeSet<String> = all_views
            .iter()
            .filter(|c| !c.is_reply && c.status != CommentStatus::Resolved)
            .map(|c| c.id.clone())
            .collect();

        let comments = all_views
            .into_iter()
            .filter(|c| {
                if req.unresolved_only == Some(true) {
                    if c.is_reply {
                        c.parent_id.as_ref().is_some_and(|p| unresolved_roots.contains(p))
                    } else {
                        c.status != CommentStatus::Resolved
                    }
                } else {
                    true
                }
            })
            .filter(|c| req.kind.is_none_or(|k| c.kind == k))
            .filter(|c| req.author_kind.is_none_or(|ak| c.author.kind == ak))
            .collect();

        let progress = prog_node.map(|n| node_to_progress_view(&n, &change_key, &caller.principal));

        Ok(DiffReviewResp {
            schema_version: DIFF_SCHEMA_VERSION,
            change_ref: cref.as_str().to_string(),
            change_key,
            review,
            comments,
            unresolved_count,
            progress,
        })
    }

    pub async fn reanchor(
        &self,
        caller: &Caller,
        cfg: &DiffConfig,
        req: &DiffReanchorReq,
    ) -> Result<DiffReanchorResp, DiffError> {
        let cref = ChangeRef::parse(&req.change_ref).map_err(DiffError::Invalid)?;
        if let Some(ref sh) = req.snapshot_hash {
            validate_rev_spec("snapshot_hash", sh).map_err(DiffError::Invalid)?;
        }
        let (snap, diffs) = self
            .resolve_snapshot_and_diffs(caller, cfg, &cref, req.snapshot_hash.as_deref(), None)
            .await?;
        let mut anchors: Vec<CommentAnchor> = Vec::with_capacity(
            req.anchors.len().saturating_add(req.comment_ids.len()),
        );
        for raw in &req.anchors {
            anchors.push(validate_and_normalize_anchor(raw.clone()).map_err(DiffError::Invalid)?);
        }
        let eng = self.clone();
        let comment_ids = req.comment_ids.clone();
        run_store_blocking(move || {
            let tour = eng.load_cached_tour(&snap.change_key, &snap.rev.snapshot_hash, None)?;
            for cid in &comment_ids {
                let node = eng.load_comment_node(cid)?;
                let view = eng.node_to_comment_view(&node)?;
                anchors.push(view.anchor);
            }
            let resolved = anchors
                .iter()
                .map(|a| reanchor_comment(a, &snap, &diffs, tour.as_ref()))
                .collect();

            Ok(DiffReanchorResp {
                change_ref: snap.change_ref,
                snapshot_hash: snap.rev.snapshot_hash,
                resolved,
            })
        })
        .await
    }

    // -----------------------------------------------------------------------
    // `diff/submit_review`, `diff/reply`, `diff/addressed`, `diff/resolve`
    // -----------------------------------------------------------------------

    /// Atomically publishes local review comments and spawns `derived_from`-linked task(s) with
    /// `client_op_id` idempotency (`Store::{reserve_op, complete_op}`), `smart`/`single_task`/
    /// `per_comment` grouping, `amend`/`follow_up` mode selection, strict human trust gate, and
    /// zero human chat `thread_id` propagation (`specs/diff-mode.md` §7.4).
    pub fn submit_review(
        &self,
        caller: &Caller,
        cfg: &DiffConfig,
        req: &DiffSubmitReviewReq,
    ) -> Result<DiffSubmitReviewResp, DiffError> {
        let cref = ChangeRef::parse(&req.change_ref).map_err(DiffError::Invalid)?;
        let op_id = req.client_op_id.trim();
        if op_id.is_empty() || op_id.len() > 128 || op_id.chars().any(char::is_control) {
            return Err(DiffError::Invalid("client_op_id must be 1..=128 printable chars".into()));
        }
        if req.drafts.is_empty() && req.selected_comments.is_empty() {
            return Err(DiffError::Invalid(
                "submit_review requires at least one draft or selected comment".into(),
            ));
        }
        let priority = req.priority.unwrap_or(2);
        if priority > 4 {
            return Err(DiffError::Invalid(format!("priority {priority} must be in 0..=4")));
        }
        if let Some(ref ws) = req.workspace_id {
            validate_workspace_id(ws).map_err(DiffError::Invalid)?;
        }
        let channel = match req.channel.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(ch) => {
                let norm = normalize_tag(&format!("{TAG_PREFIX_CHANNEL}{ch}"))
                    .map_err(DiffError::Invalid)?;
                Some(norm[TAG_PREFIX_CHANNEL.len()..].to_string())
            }
            None => None,
        };
        let reviewed_task = match req
            .reviewed_task_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(tid) => {
                let node = self
                    .store
                    .node_get(tid)
                    .map_err(DiffError::Internal)?
                    .filter(|n| !n.deleted && has_tag(&n.tags, TAG_TASK))
                    .ok_or_else(|| DiffError::NotFound(format!("reviewed task '{tid}' not found")))?;
                Some(node)
            }
            None => None,
        };

        // Pre-validate trust gate before reserving `client_op_id`:
        // - Non-human callers may NEVER spawn tasks on selected/external comments.
        // - Non-human callers may only spawn tasks on own drafts if explicitly opted in AND owning
        //   `reviewed_task_id`.
        let any_draft_spawns = req
            .drafts
            .iter()
            .any(|d| d.spawn_task.unwrap_or(d.kind == CommentKind::Action));
        if !caller.is_human() {
            if !req.selected_comments.is_empty() {
                return Err(DiffError::Forbidden(format!(
                    "permission denied: non-human caller '{}' cannot spawn tasks from existing/external review comments",
                    caller.principal
                )));
            }
            if any_draft_spawns {
                let self_authorized = cfg.allow_agent_self_task_spawn
                    && caller.is_agent()
                    && reviewed_task
                        .as_ref()
                        .is_some_and(|t| t.owner == caller.principal);
                if !self_authorized {
                    return Err(DiffError::Forbidden(format!(
                        "permission denied: only human callers may spawn tasks from diff comments (caller '{}')",
                        caller.principal
                    )));
                }
            }
        }

        // Validate drafts up front.
        for draft in &req.drafts {
            let ps = draft.publish_state.unwrap_or(PublishState::LocalOnly);
            if !matches!(ps, PublishState::LocalOnly | PublishState::LocalDraft) {
                return Err(DiffError::Invalid(format!(
                    "submit_review is local-only; draft publish_state '{}' requires one_way external publish",
                    ps.as_str()
                )));
            }
            clean_comment_body(&draft.body)?;
            validate_and_normalize_anchor(draft.anchor.clone()).map_err(DiffError::Invalid)?;
            sanitize_await_targets(&draft.await_targets)?;
            if let Some(ref cid) = draft.id {
                validate_local_comment_id(cid)?;
            }
        }

        // 2-phase `client_op_id` idempotency (`StoreBackend::reserve_op` + `StoreBackend::complete_op`).
        let req_hash = compute_submit_request_hash(req)?;
        let op_caller =
            canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
        match self.store.reserve_op(&op_caller, op_id, &self.boot_id, &req_hash)? {
            OpReserveResult::Existing { record } => match record.status {
                OpStatusKind::Committed => {
                    let outcome = record.outcome.ok_or_else(|| {
                        DiffError::Internal(format!(
                            "committed operation '{op_id}' missing stored outcome"
                        ))
                    })?;
                    let mut resp: DiffSubmitReviewResp = serde_json::from_value(outcome)
                        .map_err(|e| DiffError::Internal(format!("decode op outcome: {e}")))?;
                    resp.deduplicated = true;
                    return Ok(resp);
                }
                OpStatusKind::Pending => {
                    return Err(DiffError::Conflict(format!(
                        "client_op_id '{op_id}' is already in progress"
                    )));
                }
                OpStatusKind::Rejected => {
                    return Err(DiffError::Conflict(format!(
                        "client_op_id '{op_id}' was previously rejected: {}",
                        record.error.unwrap_or_default()
                    )));
                }
                OpStatusKind::Unknown => {
                    return Err(DiffError::Conflict(format!(
                        "client_op_id '{op_id}' ended in unknown state on a prior boot; probe before retrying"
                    )));
                }
            },
            OpReserveResult::Reserved => {}
        }

        let exec_res = self.execute_submit_review(
            caller,
            &cref,
            req,
            priority,
            channel.as_deref(),
            reviewed_task.as_ref(),
        );
        match exec_res {
            Ok((seq, resp)) => {
                let outcome = serde_json::to_value(&resp)
                    .map_err(|e| DiffError::Internal(format!("encode op outcome: {e}")))?;
                self.store.complete_op(
                    &op_caller,
                    op_id,
                    &self.boot_id,
                    OpCompletion::Committed { seq: Some(seq), outcome },
                )?;
                Ok(resp)
            }
            Err(err) => {
                let _ = self.store.complete_op(
                    &op_caller,
                    op_id,
                    &self.boot_id,
                    OpCompletion::Rejected { error: err.to_string(), outcome: None },
                );
                Err(err)
            }
        }
    }

    fn execute_submit_review(
        &self,
        caller: &Caller,
        cref: &ChangeRef,
        req: &DiffSubmitReviewReq,
        priority: u8,
        explicit_channel: Option<&str>,
        reviewed_task: Option<&Node>,
    ) -> Result<(u64, DiffSubmitReviewResp), DiffError> {
        let op_id = req.client_op_id.trim();
        let change_key = self.resolve_change_key(cref)?;
        let known_snap = self.lookup_cached_or_stored(&change_key, None, None)?.map(|(s, _)| s);
        let review_node = self
            .store
            .node_get(&review_node_id(&change_key))
            .map_err(DiffError::Internal)?
            .filter(|n| !n.deleted);
        let review_state =
            review_node.as_ref().and_then(|n| node_to_review_view(n).ok()).map(|v| v.review);

        let is_mutable = if cref.scheme == ChangeScheme::Patch {
            false
        } else if let Some(ref s) = known_snap {
            s.mutable && !s.state.is_terminal()
        } else if let Some(ref r) = review_state {
            !r.state.is_terminal()
        } else {
            true
        };

        let mode = match req.mode {
            Some(SubmitMode::Amend) if !is_mutable => {
                return Err(DiffError::Conflict(format!(
                    "change '{}' is immutable/landed; cannot submit in 'amend' mode (use 'follow_up')",
                    cref.as_str()
                )));
            }
            Some(m) => m,
            None => {
                if is_mutable {
                    SubmitMode::Amend
                } else {
                    SubmitMode::FollowUp
                }
            }
        };

        // Inherit channel from `reviewed_task` when not explicitly passed, NEVER inheriting any
        // human chat `thread_id`.
        let inherited_channel: Option<String> = explicit_channel.map(str::to_string).or_else(|| {
            reviewed_task.and_then(|t| {
                t.body
                    .get("channel")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or_else(|| tag_suffix(&t.tags, TAG_PREFIX_CHANNEL).map(str::to_string))
            })
        });
        let parent_container_id: Option<String> = match reviewed_task {
            Some(rt) => self
                .store
                .edge_list_kind(Some(&rt.id), None, Some(EDGE_KIND_SUBTASK_OF))
                .map_err(DiffError::Internal)?
                .into_iter()
                .find_map(|e| e.dst.strip_prefix("node:").map(str::to_string)),
            None => None,
        };

        let author = caller_to_author(caller);
        let now_ms = now_unix_ms();

        // Pre-allocate stable comment IDs for drafts across any `tasks:seq` CAS retry.
        let mut draft_ids: Vec<String> = Vec::with_capacity(req.drafts.len());
        let mut seen_ids: BTreeSet<String> = BTreeSet::new();
        for draft in &req.drafts {
            let cid = match draft.id.as_deref() {
                Some(explicit) => validate_local_comment_id(explicit)?,
                None => fresh_local_comment_id(now_ms),
            };
            if !seen_ids.insert(cid.clone()) {
                return Err(DiffError::Invalid(format!("duplicate draft comment id '{cid}'")));
            }
            draft_ids.push(cid);
        }

        let mut last_conflict = None;
        for _ in 0..MAX_CAS_RETRIES {
            let mut pre: Vec<Precondition> = Vec::new();
            let mut ops: Vec<CommitOp> = Vec::new();
            let mut actionable: Vec<ActionableComment> = Vec::new();
            let mut seen_selected: BTreeSet<String> = BTreeSet::new();

            for (draft, cid) in req.drafts.iter().zip(draft_ids.iter()) {
                let body_text = clean_comment_body(&draft.body)?;
                let anchor = validate_and_normalize_anchor(draft.anchor.clone())
                    .map_err(DiffError::Invalid)?;
                let pub_state = draft.publish_state.unwrap_or(PublishState::LocalOnly);
                if !matches!(pub_state, PublishState::LocalDraft | PublishState::LocalOnly) {
                    return Err(DiffError::Invalid(format!(
                        "diff/submit_review only writes local_draft or local_only drafts (got '{}')",
                        pub_state.as_str()
                    )));
                }
                let await_targets = sanitize_await_targets(&draft.await_targets)?;
                let spawn = draft.spawn_task.unwrap_or(draft.kind == CommentKind::Action);
                let tags = comment_tags(
                    &change_key,
                    draft.kind,
                    author.kind,
                    pub_state,
                    CommentStatus::Open,
                    false,
                );
                let body = json!({
                    "change_ref": cref.as_str(),
                    "change_key": change_key,
                    "kind": draft.kind,
                    "status": CommentStatus::Open,
                    "publish_state": pub_state,
                    "anchor": anchor,
                    "body": body_text,
                    "author": author,
                    "created_at_ms": now_ms,
                    "updated_at_ms": now_ms,
                });
                pre.push(Precondition::NodeVersion { id: cid.clone(), expected: 0 });
                ops.push(CommitOp::PutNode {
                    id: Some(cid.clone()),
                    tags,
                    owner: caller.principal.clone(),
                    body,
                });
                if let Some(rt) = reviewed_task {
                    ops.push(CommitOp::PutEdge {
                        actor: caller.principal.clone(),
                        src: cid.clone(),
                        dst: Handle::Node(rt.id.clone()),
                        kind: Some(EDGE_KIND_RELATES_TO.into()),
                    });
                }
                ops.push(CommitOp::EmitEvent {
                    kind: EVENT_DIFF_COMMENT_PUBLISHED.into(),
                    actor: caller.principal.clone(),
                    target: format!("node:{cid}"),
                    payload: json!({
                        "comment_id": cid,
                        "change_ref": cref.as_str(),
                        "change_key": change_key,
                        "kind": draft.kind,
                        "publish_state": pub_state,
                        "await_targets": if spawn { Vec::new() } else { await_targets },
                    }),
                });
                if spawn {
                    actionable.push(ActionableComment {
                        comment_id: cid.clone(),
                        external_thread_id: None,
                        author: author.clone(),
                        anchor,
                        suggested_fix: None,
                        comment_text: body_text,
                        user_intent: clean_optional_intent(draft.user_intent.as_deref()),
                    });
                }
            }

            for sel in &req.selected_comments {
                let cid = sel.comment_id.trim();
                if !seen_selected.insert(cid.to_string()) {
                    return Err(DiffError::Invalid(format!(
                        "duplicate selected comment_id '{cid}'"
                    )));
                }
                let node = self.load_comment_node(cid)?;
                let node_ck = tag_suffix(&node.tags, TAG_PREFIX_CHANGE).unwrap_or("");
                if node_ck != change_key {
                    return Err(DiffError::Invalid(format!(
                        "comment '{cid}' belongs to '{node_ck}', not '{change_key}'"
                    )));
                }
                if let Some(exp) = sel.expected_version {
                    if exp != node.version {
                        return Err(DiffError::Conflict(format!(
                            "comment '{cid}' version mismatch: expected {exp}, got {}",
                            node.version
                        )));
                    }
                }
                // Extra defense-in-depth trust check on existing comment author provenance.
                let view = self.node_to_comment_view(&node)?;
                if !caller.is_human() && (!view.author.is_self || view.external.is_some()) {
                    return Err(DiffError::Forbidden(format!(
                        "permission denied: non-human caller '{}' cannot spawn tasks on external comment '{cid}'",
                        caller.principal
                    )));
                }
                pre.push(Precondition::NodeVersion { id: node.id.clone(), expected: node.version });
                actionable.push(ActionableComment {
                    comment_id: view.id,
                    external_thread_id: view.external.map(|e| e.external_thread_id),
                    author: view.author,
                    anchor: view.anchor,
                    suggested_fix: view
                        .suggested_fix
                        .or_else(|| view.finding.and_then(|f| f.suggested_fix)),
                    comment_text: view.body,
                    user_intent: clean_optional_intent(sel.user_intent.as_deref()),
                });
            }

            let groups = group_actionable_comments(&actionable, req.grouping, mode);
            let mut spawned: Vec<SpawnedTaskSummary> = Vec::with_capacity(groups.len());

            if !groups.is_empty() {
                let (task_ids, seq_pre, seq_op) = self.allocate_task_ids(groups.len(), now_ms)?;
                pre.push(seq_pre);
                ops.push(seq_op);

                let serialize_deps = mode == SubmitMode::Amend && groups.len() > 1;
                let base_rev = known_snap
                    .as_ref()
                    .map(|s| s.rev.rev_id.clone())
                    .or_else(|| actionable.first().map(|a| a.anchor.rev_id.clone()))
                    .unwrap_or_else(|| "r1".into());
                let base_snapshot_hash = known_snap
                    .as_ref()
                    .map(|s| s.rev.snapshot_hash.clone())
                    .or_else(|| actionable.first().map(|a| a.anchor.snapshot_hash.clone()))
                    .unwrap_or_else(|| "unknown".into());

                for (g_idx, (group, task_id)) in groups.into_iter().zip(task_ids.iter()).enumerate()
                {
                    let depends_on: Vec<String> = if serialize_deps && g_idx > 0 {
                        vec![task_ids[g_idx - 1].clone()]
                    } else {
                        Vec::new()
                    };
                    let mut scope_set: BTreeSet<String> = BTreeSet::new();
                    for item in &group {
                        for p in anchor_paths(&item.anchor) {
                            scope_set.insert(p);
                        }
                    }
                    let file_scopes: Vec<String> = scope_set.into_iter().collect();
                    let protected_scope_flagged = file_scopes
                        .iter()
                        .any(|p| p.starts_with("core/") || p.starts_with("imp/"));
                    let comment_ids: Vec<String> =
                        group.iter().map(|c| c.comment_id.clone()).collect();
                    let origins: Vec<String> =
                        comment_ids.iter().map(|id| format!("node:{id}")).collect();
                    let acceptance: Vec<String> = group.iter().map(format_acceptance_item).collect();
                    let title = build_task_title(cref.as_str(), mode, &group);
                    let description = build_task_description(
                        cref.as_str(),
                        mode,
                        &base_rev,
                        protected_scope_flagged,
                        &group,
                    );
                    let diff_context = build_diff_context_value(
                        &DiffContextSpec {
                            change_ref: cref.as_str(),
                            change_key: &change_key,
                            base_rev: &base_rev,
                            base_snapshot_hash: &base_snapshot_hash,
                            workspace_id: req.workspace_id.as_deref(),
                            mode,
                            reviewed_task_id: reviewed_task.map(|t| t.id.as_str()),
                            protected_scope_flagged,
                        },
                        &group,
                    );

                    let mut task_tags = vec![
                        TAG_TASK.to_string(),
                        format!("{TAG_PREFIX_STATUS}todo"),
                        format!("{TAG_PREFIX_PRIORITY}{priority}"),
                    ];
                    if let Some(ref ch) = inherited_channel {
                        task_tags.push(format!("{TAG_PREFIX_CHANNEL}{ch}"));
                    }
                    if mode == SubmitMode::Amend {
                        task_tags.push(TAG_HOLD_PENDING.to_string());
                    }

                    // Deliberately omits any human chat `thread_id` (`specs/diff-mode.md`).
                    let mut task_body = serde_json::Map::new();
                    task_body.insert("title".into(), json!(title));
                    task_body.insert("description".into(), json!(description));
                    task_body.insert("status".into(), json!("todo"));
                    task_body.insert("priority".into(), json!(priority));
                    task_body.insert("created_by".into(), json!(caller.principal));
                    task_body.insert("created_ms".into(), json!(now_ms));
                    task_body.insert("updated_at_ms".into(), json!(now_ms));
                    task_body.insert("acceptance".into(), json!(acceptance));
                    task_body.insert("origins".into(), json!(origins));
                    task_body.insert("diff_context".into(), diff_context);
                    if !file_scopes.is_empty() {
                        task_body.insert("file_scopes".into(), json!(file_scopes));
                    }
                    if protected_scope_flagged {
                        task_body.insert("requires_owner_approval".into(), json!(true));
                    }
                    if let Some(ref ch) = inherited_channel {
                        task_body.insert("channel".into(), json!(ch));
                    }
                    if let Some(ref ws) = req.workspace_id {
                        if mode == SubmitMode::Amend {
                            task_body.insert("workspace_id".into(), json!(ws));
                        }
                    }

                    pre.push(Precondition::NodeVersion { id: task_id.clone(), expected: 0 });
                    ops.push(CommitOp::PutNode {
                        id: Some(task_id.clone()),
                        tags: task_tags,
                        owner: caller.principal.clone(),
                        body: Value::Object(task_body),
                    });

                    for cid in &comment_ids {
                        ops.push(CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: task_id.clone(),
                            dst: Handle::Node(cid.clone()),
                            kind: Some(EDGE_KIND_DERIVED_FROM.into()),
                        });
                        ops.push(CommitOp::EmitEvent {
                            kind: EVENT_DIFF_COMMENT_DISPATCHED.into(),
                            actor: caller.principal.clone(),
                            target: format!("node:{cid}"),
                            payload: json!({
                                "comment_id": cid,
                                "task_id": task_id,
                                "change_ref": cref.as_str(),
                                "change_key": change_key,
                                "mode": mode,
                                "await_targets": [],
                            }),
                        });
                    }
                    for dep in &depends_on {
                        ops.push(CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: task_id.clone(),
                            dst: Handle::Node(dep.clone()),
                            kind: Some(EDGE_KIND_DEPENDS_ON.into()),
                        });
                    }
                    if let Some(rt) = reviewed_task {
                        ops.push(CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: task_id.clone(),
                            dst: Handle::Node(rt.id.clone()),
                            kind: Some(EDGE_KIND_RELATES_TO.into()),
                        });
                    }
                    if let Some(ref pid) = parent_container_id {
                        ops.push(CommitOp::PutEdge {
                            actor: caller.principal.clone(),
                            src: task_id.clone(),
                            dst: Handle::Node(pid.clone()),
                            kind: Some(EDGE_KIND_SUBTASK_OF.into()),
                        });
                    }
                    ops.push(CommitOp::EmitEvent {
                        kind: EVENT_TASK_CREATED.into(),
                        actor: caller.principal.clone(),
                        target: format!("node:{task_id}"),
                        payload: json!({
                            "task_id": task_id,
                            "title": title,
                            "status": "todo",
                            "priority": priority,
                            "change_ref": cref.as_str(),
                            "change_key": change_key,
                            "mode": mode,
                            "comment_ids": comment_ids,
                        }),
                    });

                    spawned.push(SpawnedTaskSummary {
                        task_id: task_id.clone(),
                        title,
                        mode,
                        comment_ids,
                        file_scopes,
                        depends_on,
                        protected_scope_flagged,
                    });
                }
            }

            match commit_diff_checked(self.store.as_ref(), caller, &pre, &ops) {
                Ok(res) => {
                    let seq = res
                        .events
                        .last()
                        .map(|e| e.seq)
                        .unwrap_or_else(|| self.store.head_seq().unwrap_or(0));
                    return Ok((
                        seq,
                        DiffSubmitReviewResp {
                            client_op_id: op_id.to_string(),
                            change_ref: cref.as_str().to_string(),
                            change_key,
                            mode,
                            created_comment_ids: draft_ids,
                            tasks: spawned,
                            deduplicated: false,
                        },
                    ));
                }
                Err(CommitError::PreconditionFailed(m)) if m.contains(TASKS_SEQ_NODE_ID) => {
                    last_conflict = Some(m);
                }
                Err(e) => return Err(DiffError::from(e)),
            }
        }

        Err(DiffError::Conflict(
            last_conflict.unwrap_or_else(|| "submit_review CAS retry limit exceeded".into()),
        ))
    }

    pub fn reply(&self, caller: &Caller, req: &DiffReplyReq) -> Result<DiffReplyResp, DiffError> {
        let root = self.load_comment_node(&req.comment_id)?;
        if has_tag(&root.tags, TAG_DIFF_REPLY) {
            return Err(DiffError::Invalid(format!(
                "cannot attach reply to non-root reply '{}'; target the thread root comment",
                root.id
            )));
        }
        let body_text = redact_secrets(&clean_comment_body(&req.body)?);
        let await_targets = sanitize_await_targets(&req.await_targets)?;
        let pub_state = req.publish_state.unwrap_or_else(|| {
            if root.body.get("external").is_some_and(|v| !v.is_null()) {
                PublishState::LocalDraft
            } else {
                PublishState::LocalOnly
            }
        });
        if !matches!(pub_state, PublishState::LocalDraft | PublishState::LocalOnly) {
            return Err(DiffError::Invalid(format!(
                "diff/reply only writes local_draft or local_only replies (got '{}')",
                pub_state.as_str()
            )));
        }

        let root_view = self.node_to_comment_view(&root)?;
        let now_ms = now_unix_ms();
        let author = caller_to_author(caller);
        let mut pre = Vec::new();
        let mut ops = Vec::new();

        let reply_id = if let Some(ref existing_rid) = req.reply_id {
            let rid = validate_local_comment_id(existing_rid)?;
            if let Some(existing_reply) =
                self.store.node_get(&rid).map_err(DiffError::Internal)?.filter(|n| !n.deleted)
            {
                if !has_tag(&existing_reply.tags, TAG_DIFF_REPLY) {
                    return Err(DiffError::Invalid(format!("'{rid}' is not a diff:reply node")));
                }
                if existing_reply.body.get("parent_id").and_then(Value::as_str)
                    != Some(root.id.as_str())
                {
                    return Err(DiffError::Invalid(format!(
                        "reply '{rid}' does not belong to thread '{}'",
                        root.id
                    )));
                }
                let exp = req.expected_version.unwrap_or(existing_reply.version);
                if exp != existing_reply.version {
                    return Err(DiffError::Conflict(format!(
                        "reply '{rid}' version mismatch: expected {exp}, got {}",
                        existing_reply.version
                    )));
                }
                let prev_pub = comment_publish_of(&existing_reply);
                if prev_pub == PublishState::Published {
                    return Err(DiffError::Forbidden(format!(
                        "published reply '{rid}' cannot be overwritten locally"
                    )));
                }
                pre.push(Precondition::NodeVersion { id: rid.clone(), expected: exp });
                if pub_state != prev_pub {
                    ops.push(CommitOp::RemoveTags {
                        id: rid.clone(),
                        tags: vec![format!("{TAG_PREFIX_PUBLISH}{}", prev_pub.as_str())],
                        actor: caller.principal.clone(),
                    });
                    ops.push(CommitOp::AddTags {
                        id: rid.clone(),
                        tags: vec![format!("{TAG_PREFIX_PUBLISH}{}", pub_state.as_str())],
                        actor: caller.principal.clone(),
                    });
                }
                ops.push(CommitOp::PatchNode {
                    id: rid.clone(),
                    patch: json!({
                        "body": body_text,
                        "publish_state": pub_state,
                        "propose_resolve": req.propose_resolve,
                        "updated_at_ms": now_ms,
                    }),
                    actor: caller.principal.clone(),
                });
                rid
            } else {
                push_new_reply_ops(
                    &NewReplySpec {
                        caller,
                        reply_id: &rid,
                        root: &root_view,
                        author: &author,
                        body_text: &body_text,
                        pub_state,
                        propose_resolve: req.propose_resolve,
                        now_ms,
                    },
                    &mut pre,
                    &mut ops,
                );
                rid
            }
        } else {
            let rid = fresh_local_comment_id(now_ms);
            push_new_reply_ops(
                &NewReplySpec {
                    caller,
                    reply_id: &rid,
                    root: &root_view,
                    author: &author,
                    body_text: &body_text,
                    pub_state,
                    propose_resolve: req.propose_resolve,
                    now_ms,
                },
                &mut pre,
                &mut ops,
            );
            rid
        };

        let mut root_status = root_view.status;
        if req.reopen == Some(true)
            && matches!(root_view.status, CommentStatus::Resolved | CommentStatus::Addressed)
        {
            if req.reply_id.is_none() {
                if let Some(exp) = req.expected_version {
                    if exp != root.version {
                        return Err(DiffError::Conflict(format!(
                            "comment '{}' version mismatch: expected {exp}, got {}",
                            root.id, root.version
                        )));
                    }
                }
            }
            pre.push(Precondition::NodeVersion { id: root.id.clone(), expected: root.version });
            ops.push(CommitOp::RemoveTags {
                id: root.id.clone(),
                tags: vec![format!("{TAG_PREFIX_STATUS}{}", root_view.status.as_str())],
                actor: caller.principal.clone(),
            });
            ops.push(CommitOp::AddTags {
                id: root.id.clone(),
                tags: vec![format!("{TAG_PREFIX_STATUS}open")],
                actor: caller.principal.clone(),
            });
            ops.push(CommitOp::PatchNode {
                id: root.id.clone(),
                patch: json!({ "status": "open", "updated_at_ms": now_ms }),
                actor: caller.principal.clone(),
            });
            ops.push(CommitOp::EmitEvent {
                kind: EVENT_DIFF_COMMENT_REOPENED.into(),
                actor: caller.principal.clone(),
                target: format!("node:{}", root.id),
                payload: json!({
                    "comment_id": root.id,
                    "reply_id": reply_id,
                    "change_ref": root_view.change_ref,
                    "change_key": root_view.change_key,
                    "await_targets": await_targets,
                }),
            });
            root_status = CommentStatus::Open;
        }

        ops.push(CommitOp::EmitEvent {
            kind: EVENT_DIFF_COMMENT_REPLIED.into(),
            actor: caller.principal.clone(),
            target: format!("node:{}", root.id),
            payload: json!({
                "comment_id": root.id,
                "reply_id": reply_id,
                "change_ref": root_view.change_ref,
                "change_key": root_view.change_key,
                "publish_state": pub_state,
                "await_targets": await_targets,
            }),
        });

        commit_diff_checked(self.store.as_ref(), caller, &pre, &ops)?;
        let saved = self.load_comment_node(&reply_id)?;
        Ok(DiffReplyResp { reply: self.node_to_comment_view(&saved)?, root_status })
    }

    pub fn mark_addressed(
        &self,
        caller: &Caller,
        req: &DiffAddressedReq,
    ) -> Result<DiffAddressedResp, DiffError> {
        let node = self.load_comment_node(&req.comment_id)?;
        if has_tag(&node.tags, TAG_DIFF_REPLY) {
            return Err(DiffError::Invalid("cannot mark a reply node as addressed".into()));
        }
        if let Some(exp) = req.expected_version {
            if exp != node.version {
                return Err(DiffError::Conflict(format!(
                    "comment '{}' version mismatch: expected {exp}, got {}",
                    node.id, node.version
                )));
            }
        }
        validate_rev_spec("task_id", &req.task_id).map_err(DiffError::Invalid)?;
        validate_rev_spec("from_rev", &req.from_rev).map_err(DiffError::Invalid)?;
        validate_rev_spec("to_rev", &req.to_rev).map_err(DiffError::Invalid)?;
        validate_rev_spec("to_snapshot_hash", &req.to_snapshot_hash).map_err(DiffError::Invalid)?;

        let view = self.node_to_comment_view(&node)?;
        let baseline_hash = req
            .from_snapshot_hash
            .as_deref()
            .or_else(|| (req.from_rev == view.anchor.rev_id).then_some(view.anchor.snapshot_hash.as_str()));
        if baseline_hash.is_some_and(|bh| bh == req.to_snapshot_hash) {
            return Err(DiffError::Invalid(format!(
                "mark_addressed requires a distinct new to_snapshot_hash (unchanged '{}')",
                req.to_snapshot_hash
            )));
        }
        let summary = redact_secrets(req.summary.trim());
        if !req.touched_anchor && summary.is_empty() {
            return Err(DiffError::Invalid(
                "mark_addressed requires a non-empty summary when touched_anchor == false".into(),
            ));
        }
        if summary.chars().count() > 2048 || summary.contains('\0') {
            return Err(DiffError::Invalid("summary exceeds 2048 chars or contains NUL".into()));
        }
        let await_targets = sanitize_await_targets(&req.await_targets)?;

        let resolution = ResolutionRef {
            task_id: req.task_id.clone(),
            change_ref: view.change_ref.clone(),
            from_rev: req.from_rev.clone(),
            to_rev: req.to_rev.clone(),
            to_snapshot_hash: req.to_snapshot_hash.clone(),
            summary: summary.clone(),
            touched_anchor: req.touched_anchor,
        };

        let now_ms = now_unix_ms();
        let mut pre = vec![Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
        let mut ops = Vec::new();
        if view.status != CommentStatus::Addressed {
            ops.push(CommitOp::RemoveTags {
                id: node.id.clone(),
                tags: vec![format!("{TAG_PREFIX_STATUS}{}", view.status.as_str())],
                actor: caller.principal.clone(),
            });
            ops.push(CommitOp::AddTags {
                id: node.id.clone(),
                tags: vec![format!("{TAG_PREFIX_STATUS}addressed")],
                actor: caller.principal.clone(),
            });
        }
        let mut patch_map = serde_json::Map::new();
        patch_map.insert("status".into(), json!("addressed"));
        patch_map.insert(
            "resolution_ref".into(),
            serde_json::to_value(&resolution).map_err(|e| DiffError::Internal(e.to_string()))?,
        );
        if let Some(pr) = req.propose_resolve {
            patch_map.insert("propose_resolve".into(), json!(pr));
        }
        patch_map.insert("updated_at_ms".into(), json!(now_ms));
        ops.push(CommitOp::PatchNode {
            id: node.id.clone(),
            patch: Value::Object(patch_map),
            actor: caller.principal.clone(),
        });

        // Stage a `local_draft` reply on remote-backed threads (never auto-published; `specs/diff-mode.md`).
        let should_stage = view.external.is_some() && req.stage_draft_reply.unwrap_or(true);
        let staged_id = if should_stage {
            let rid = fresh_local_comment_id(now_ms);
            let draft_text = if summary.is_empty() {
                format!("Done in {}.", req.to_rev)
            } else {
                format!("Done in {}: {summary}", req.to_rev)
            };
            let author = caller_to_author(caller);
            push_new_reply_ops(
                &NewReplySpec {
                    caller,
                    reply_id: &rid,
                    root: &view,
                    author: &author,
                    body_text: &draft_text,
                    pub_state: PublishState::LocalDraft,
                    propose_resolve: req.propose_resolve,
                    now_ms,
                },
                &mut pre,
                &mut ops,
            );
            Some(rid)
        } else {
            None
        };

        ops.push(CommitOp::EmitEvent {
            kind: EVENT_DIFF_COMMENT_ADDRESSED.into(),
            actor: caller.principal.clone(),
            target: format!("node:{}", node.id),
            payload: json!({
                "comment_id": node.id,
                "change_ref": view.change_ref,
                "change_key": view.change_key,
                "resolution_ref": resolution,
                "staged_reply_id": staged_id,
                "await_targets": await_targets,
            }),
        });

        commit_diff_checked(self.store.as_ref(), caller, &pre, &ops)?;
        let updated = self.load_comment_node(&node.id)?;
        let staged_reply = match staged_id {
            Some(rid) => Some(self.node_to_comment_view(&self.load_comment_node(&rid)?)?),
            None => None,
        };
        Ok(DiffAddressedResp { comment: self.node_to_comment_view(&updated)?, staged_reply })
    }

    pub fn resolve(
        &self,
        caller: &Caller,
        req: &DiffResolveReq,
    ) -> Result<DiffResolveResp, DiffError> {
        let node = self.load_comment_node(&req.comment_id)?;
        if let Some(exp) = req.expected_version {
            if exp != node.version {
                return Err(DiffError::Conflict(format!(
                    "comment '{}' version mismatch: expected {exp}, got {}",
                    node.id, node.version
                )));
            }
        }
        let view = self.node_to_comment_view(&node)?;
        let await_targets = if req.resolved {
            Vec::new()
        } else {
            sanitize_await_targets(&req.await_targets)?
        };

        // Defense-in-depth enforcement matching `diff_policy` (`specs/diff-mode.md`).
        if req.resolved
            && !caller.is_human()
            && !caller.is_store()
            && view.author.kind == AuthorKind::Human
            && matches!(view.kind, CommentKind::Action | CommentKind::Question)
        {
            return Err(DiffError::Forbidden(format!(
                "permission denied: non-human caller '{}' cannot resolve human-authored '{}' comment '{}'",
                caller.principal,
                view.kind.as_str(),
                node.id
            )));
        }

        let target_status = if req.resolved { CommentStatus::Resolved } else { CommentStatus::Open };
        if view.status == target_status {
            return Ok(DiffResolveResp { comment: view });
        }

        let now_ms = now_unix_ms();
        let event_kind = if req.resolved {
            EVENT_DIFF_COMMENT_RESOLVED
        } else {
            EVENT_DIFF_COMMENT_REOPENED
        };
        let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
        let ops = [
            CommitOp::RemoveTags {
                id: node.id.clone(),
                tags: vec![format!("{TAG_PREFIX_STATUS}{}", view.status.as_str())],
                actor: caller.principal.clone(),
            },
            CommitOp::AddTags {
                id: node.id.clone(),
                tags: vec![format!("{TAG_PREFIX_STATUS}{}", target_status.as_str())],
                actor: caller.principal.clone(),
            },
            CommitOp::PatchNode {
                id: node.id.clone(),
                patch: json!({
                    "status": target_status,
                    "updated_at_ms": now_ms,
                }),
                actor: caller.principal.clone(),
            },
            CommitOp::EmitEvent {
                kind: event_kind.into(),
                actor: caller.principal.clone(),
                target: format!("node:{}", node.id),
                payload: json!({
                    "comment_id": node.id,
                    "change_ref": view.change_ref,
                    "change_key": view.change_key,
                    "status": target_status,
                    "await_targets": await_targets,
                }),
            },
        ];

        commit_diff_checked(self.store.as_ref(), caller, &pre, &ops)?;
        let updated = self.load_comment_node(&node.id)?;
        Ok(DiffResolveResp { comment: self.node_to_comment_view(&updated)? })
    }

}

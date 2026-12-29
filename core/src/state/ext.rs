//! Pure zero-I/O [`StoreBackendExt`] convenience trait layered over any [`StoreBackend`] without
//! expanding the backend conformance trait itself.

use super::backend::{validate_store_relative_path, StoreBackend};
use super::orm::{
    prepare_typed_node, validated_typed_edge_kind, EdgeBackfillReport, EdgeBackfillRule, EdgeKind,
    Filter, RowData, SqlVal, StoreRecord, TableQuery, TypedEdge, TypedEdgeRecord, TypedNode,
    VersionedNode, VersionedRow,
};
use super::seam::{is_multi_user_meta_body, is_unregistered_table_err, STORE_META_NODE_ID};
use super::watch::event_matches_handles_isolated;
use super::wire::{
    canonical_caller_principal, is_store_principal, next_node_id, normalize_tag, normalize_tags,
    validate_edge_kind, validate_id, validate_put_edge_kind, Caller, CommitError, CommitMeta,
    CommitOp, CommitResult, Edge, EventQuery, EventsPageQuery, EventsPageResult, Handle, Node,
    NodePutReq, NodeQuery, NodeTagEntry, Precondition, StoreEvent, StoreFileAction,
    StoreFileResult, StoreRead, StoreReadResult, StoreSnapshot, StoreSyncMeta, TagCount,
    DEFAULT_HUMAN_PRINCIPAL, MAX_STORE_FILE_ACTION_BYTES, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

fn merge_json_object(
    cur: Value,
    patch: impl IntoIterator<Item = (String, Option<Value>)>,
) -> Value {
    let mut obj = match cur {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for (k, v) in patch {
        match v {
            Some(val) => {
                obj.insert(k, val);
            }
            None => {
                obj.remove(&k);
            }
        }
    }
    Value::Object(obj)
}

fn decode_versioned<R: StoreRecord>(row: &RowData) -> Result<VersionedRow<R>, String> {
    Ok(VersionedRow {
        record: R::from_row(row)?,
        version: row.version.unwrap_or(0),
        updated_at: row.updated_at.unwrap_or(0),
    })
}

fn table_pre<R: StoreRecord>(
    pk: SqlVal,
    expected_version: Option<u64>,
) -> Result<Option<Precondition>, String> {
    let Some(expected) = expected_version else {
        return Ok(None);
    };
    if !R::SCHEMA.versioned {
        return Err(format!("table '{}' is not versioned", R::SCHEMA.name));
    }
    Ok(Some(Precondition::TableVersion { table: R::SCHEMA.name.into(), pk, expected }))
}

fn validate_dst_handle(dst: &Handle) -> Result<Handle, String> {
    match dst {
        Handle::Node(id) => Ok(Handle::Node(validate_id("edge dst", id)?.to_string())),
        other => Ok(other.clone()),
    }
}

/// Synchronous convenience operations layered over any [`StoreBackend`] without expanding the
/// backend conformance trait itself.
pub trait StoreBackendExt: StoreBackend {
    // ── Commits, events & metadata ────────────────────────────────────────────────────────────

    fn commit_as(
        &self,
        caller: &Caller,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let actor =
            canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
        self.commit_with_meta(&actor, preconditions, ops, &CommitMeta::default())
    }

    fn emit_event(
        &self,
        caller: &Caller,
        kind: &str,
        target: &str,
        payload: Option<Value>,
    ) -> Result<StoreEvent, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let op = CommitOp::EmitEvent {
            kind: kind.into(),
            actor: actor.clone(),
            target: target.into(),
            payload: payload.unwrap_or_else(|| json!({})),
        };
        let res = self
            .commit_with_meta(&actor, &[], &[op], &CommitMeta::default())
            .map_err(String::from)?;
        res.events.into_iter().next().ok_or_else(|| "no event".to_string())
    }

    fn head_seq(&self) -> Result<u64, String> {
        match self.read(StoreRead::HeadSeq)? {
            StoreReadResult::HeadSeq(seq) => Ok(seq),
            _ => Err("unexpected result".into()),
        }
    }

    fn sync_meta(&self) -> Result<StoreSyncMeta, String> {
        match self.read(StoreRead::SyncMeta)? {
            StoreReadResult::SyncMeta(meta) => Ok(meta),
            _ => Err("unexpected result".into()),
        }
    }

    fn is_multi_user(&self) -> Result<bool, String> {
        Ok(self
            .node_get(STORE_META_NODE_ID)?
            .filter(|n| !n.deleted)
            .is_some_and(|n| is_multi_user_meta_body(&n.body)))
    }

    fn events_since(&self, since_seq: u64, limit: Option<usize>) -> Result<Vec<StoreEvent>, String> {
        match self.read(StoreRead::EventsSince { since_seq, limit })? {
            StoreReadResult::Events(es) => Ok(es),
            _ => Err("unexpected result".into()),
        }
    }

    fn events_query(&self, query: EventQuery) -> Result<Vec<StoreEvent>, String> {
        match self.read(StoreRead::EventsQuery { query })? {
            StoreReadResult::Events(es) => Ok(es),
            _ => Err("unexpected result".into()),
        }
    }

    fn events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        self.query_events_page(req)
    }

    fn read_snapshot(&self, reads: Vec<StoreRead>) -> Result<StoreSnapshot, String> {
        match self.read(StoreRead::Snapshot { reads })? {
            StoreReadResult::Snapshot(snap) => Ok(snap),
            _ => Err("unexpected result".into()),
        }
    }

    fn event_matches_handles(&self, ev: &StoreEvent, handles: &[Handle]) -> bool {
        let isolated = self.isolated_edge_kinds();
        event_matches_handles_isolated(ev, handles, &isolated)
    }

    // ── Scoped file actions ───────────────────────────────────────────────────────────────────

    fn checked_file_action(
        &self,
        path: &str,
        action: StoreFileAction,
    ) -> Result<StoreFileResult, String> {
        let rel = validate_store_relative_path(path)?;
        if let StoreFileAction::Write { ref data, .. } = action {
            if data.len() > MAX_STORE_FILE_ACTION_BYTES {
                return Err(format!(
                    "store file_action write exceeds {MAX_STORE_FILE_ACTION_BYTES} bytes limit (got {})",
                    data.len()
                ));
            }
        }
        self.file_action(&rel, action)
    }

    fn file_write(&self, path: &str, data: &[u8], overwrite: bool) -> Result<(bool, u64), String> {
        match self.checked_file_action(
            path,
            StoreFileAction::Write { data: data.to_vec(), overwrite },
        )? {
            StoreFileResult::Written { wrote, size_bytes } => Ok((wrote, size_bytes)),
            other => Err(format!("unexpected file_write result: {other:?}")),
        }
    }

    fn file_read(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        match self.checked_file_action(path, StoreFileAction::Read)? {
            StoreFileResult::Bytes { data } => Ok(data),
            other => Err(format!("unexpected file_read result: {other:?}")),
        }
    }

    fn file_delete(&self, path: &str) -> Result<bool, String> {
        match self.checked_file_action(path, StoreFileAction::Delete)? {
            StoreFileResult::Deleted { deleted } => Ok(deleted),
            other => Err(format!("unexpected file_delete result: {other:?}")),
        }
    }

    fn file_exists(&self, path: &str) -> Result<bool, String> {
        match self.checked_file_action(path, StoreFileAction::Exists)? {
            StoreFileResult::Exists { exists } => Ok(exists),
            other => Err(format!("unexpected file_exists result: {other:?}")),
        }
    }

    // ── Nodes, tags & edges ───────────────────────────────────────────────────────────────────

    fn node_get(&self, id: &str) -> Result<Option<Node>, String> {
        match self.read(StoreRead::Node { id: id.into() })? {
            StoreReadResult::Node(n) => Ok(n),
            _ => Err("unexpected result".into()),
        }
    }

    fn node_query(&self, q: NodeQuery) -> Result<Vec<Node>, String> {
        match self.read(StoreRead::Nodes {
            owner: q.owner,
            tags: q.tags,
            any_tags: q.any_tags,
            exclude_tags: q.exclude_tags,
            order_by: None,
            limit: q.limit,
        })? {
            StoreReadResult::Nodes(ns) => Ok(ns),
            _ => Err("unexpected result".into()),
        }
    }

    fn node_list(&self, q: NodeQuery) -> Result<Vec<Node>, String> {
        self.node_query(q)
    }

    fn tag_counts(&self, prefix: Option<&str>) -> Result<Vec<TagCount>, String> {
        match self.read(StoreRead::TagCounts { prefix: prefix.map(str::to_string) })? {
            StoreReadResult::TagCounts(counts) => Ok(counts),
            _ => Err("unexpected result".into()),
        }
    }

    fn tag_entries(
        &self,
        id: Option<&str>,
        tag: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<NodeTagEntry>, String> {
        match self.read(StoreRead::NodeTagEntries {
            id: id.map(str::to_string),
            tag: tag.map(str::to_string),
            before_ts: None,
            before_id: None,
            limit,
        })? {
            StoreReadResult::NodeTagEntries(entries) => Ok(entries),
            _ => Err("unexpected result".into()),
        }
    }

    fn tag_entries_page(
        &self,
        tag: &str,
        before_ts: Option<i64>,
        before_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<NodeTagEntry>, String> {
        match self.read(StoreRead::NodeTagEntries {
            id: None,
            tag: Some(tag.to_string()),
            before_ts,
            before_id: before_id.map(str::to_string),
            limit,
        })? {
            StoreReadResult::NodeTagEntries(entries) => Ok(entries),
            _ => Err("unexpected result".into()),
        }
    }

    fn edge_list(&self, src: Option<&str>, dst: Option<&str>) -> Result<Vec<Edge>, String> {
        match self.read(StoreRead::Edges {
            src: src.map(str::to_string),
            dst: dst.map(str::to_string),
            kind: None,
        })? {
            StoreReadResult::Edges(edges) => Ok(edges),
            _ => Err("unexpected result".into()),
        }
    }

    fn edge_list_kind(
        &self,
        src: Option<&str>,
        dst: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Vec<Edge>, String> {
        match self.read(StoreRead::Edges {
            src: src.map(str::to_string),
            dst: dst.map(str::to_string),
            kind: kind.map(str::to_string),
        })? {
            StoreReadResult::Edges(edges) => Ok(edges),
            _ => Err("unexpected result".into()),
        }
    }

    fn edge_list_by_kind(
        &self,
        src: Option<&str>,
        dst: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Vec<Edge>, String> {
        self.edge_list_kind(src, dst, kind)
    }

    fn node_put(&self, caller: &Caller, r: NodePutReq) -> Result<Node, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let now = self.now_ms();
        let (id, pre, is_explicit_id) = match (&r.id, r.expected_version) {
            (Some(i), Some(e)) => {
                let id = validate_id("node id", i)?.to_string();
                (id.clone(), Some(Precondition::NodeVersion { id, expected: e }), true)
            }
            (Some(i), None) => (validate_id("node id", i)?.into(), None, true),
            (None, Some(0) | None) => (next_node_id(now), None, false),
            (None, Some(_)) => return Err("expected_version requires node id".into()),
        };
        let tags = normalize_tags(&r.tags)?;
        let owner = if is_explicit_id { OMITTED_ACTOR.to_string() } else { actor.clone() };
        let op = CommitOp::PutNode { id: Some(id), tags, owner, body: r.body };
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        res.nodes.into_iter().next().ok_or_else(|| "no node".to_string())
    }

    fn node_patch(
        &self,
        caller: &Caller,
        id: &str,
        patch: Value,
        expected_version: Option<u64>,
    ) -> Result<Node, CommitError> {
        let actor =
            canonical_caller_principal(&caller.principal).map_err(CommitError::Validation)?;
        let id = validate_id("node id", id).map_err(CommitError::Validation)?.to_string();
        let pre = expected_version
            .map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let op = CommitOp::PatchNode { id, patch, actor: actor.clone() };
        let res = self.commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())?;
        res.nodes.into_iter().next().ok_or_else(|| CommitError::Backend("no node".to_string()))
    }

    fn node_add_tags(
        &self,
        caller: &Caller,
        id: &str,
        tags: Vec<String>,
        expected_version: Option<u64>,
    ) -> Result<Node, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let id = validate_id("node id", id)?.to_string();
        let tags = normalize_tags(&tags)?;
        let pre = expected_version
            .map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let op = CommitOp::AddTags { id, tags, actor: actor.clone() };
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        res.nodes.into_iter().next().ok_or_else(|| "no node".to_string())
    }

    fn node_remove_tags(
        &self,
        caller: &Caller,
        id: &str,
        tags: Vec<String>,
        expected_version: Option<u64>,
    ) -> Result<Node, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let id = validate_id("node id", id)?.to_string();
        let tags = normalize_tags(&tags)?;
        let pre = expected_version
            .map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let op = CommitOp::RemoveTags { id, tags, actor: actor.clone() };
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        res.nodes.into_iter().next().ok_or_else(|| "no node".to_string())
    }

    fn node_delete(
        &self,
        caller: &Caller,
        id: &str,
        expected_version: Option<u64>,
    ) -> Result<bool, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let id = validate_id("node id", id)?.to_string();
        let pre = expected_version
            .map(|expected| Precondition::NodeVersion { id: id.clone(), expected });
        let op = CommitOp::DeleteNode { id, actor: actor.clone() };
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        Ok(!res.events.is_empty())
    }

    fn edge_put(&self, caller: &Caller, src: &str, dst: &Handle) -> Result<Edge, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let src = validate_id("edge src", src)?.to_string();
        let dst = validate_dst_handle(dst)?;
        let op = CommitOp::PutEdge { actor: actor.clone(), src, dst, kind: None };
        let res = self
            .commit_with_meta(&actor, &[], &[op], &CommitMeta::default())
            .map_err(String::from)?;
        res.edges.into_iter().next().ok_or_else(|| "no edge".to_string())
    }

    fn edge_put_kind(
        &self,
        caller: &Caller,
        src: &str,
        dst: &Handle,
        kind: &str,
    ) -> Result<Edge, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let src = validate_id("edge src", src)?.to_string();
        let dst = validate_dst_handle(dst)?;
        let kind = validate_put_edge_kind(Some(kind))?;
        let op = CommitOp::PutEdge { actor: actor.clone(), src, dst, kind: Some(kind) };
        let res = self
            .commit_with_meta(&actor, &[], &[op], &CommitMeta::default())
            .map_err(String::from)?;
        res.edges.into_iter().next().ok_or_else(|| "no edge".to_string())
    }

    fn edge_put_typed(
        &self,
        caller: &Caller,
        src: &str,
        dst: &Handle,
        kind: &EdgeKind,
    ) -> Result<Edge, String> {
        self.edge_put_kind(caller, src, dst, kind.as_str())
    }

    fn edge_delete(&self, caller: &Caller, src: &str, dst: &Handle) -> Result<bool, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let src = validate_id("edge src", src)?.to_string();
        let dst = validate_dst_handle(dst)?;
        let op = CommitOp::DeleteEdge { actor: actor.clone(), src, dst, kind: None };
        let res = self
            .commit_with_meta(&actor, &[], &[op], &CommitMeta::default())
            .map_err(String::from)?;
        Ok(!res.events.is_empty())
    }

    fn edge_delete_kind(
        &self,
        caller: &Caller,
        src: &str,
        dst: &Handle,
        kind: &str,
    ) -> Result<bool, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let src = validate_id("edge src", src)?.to_string();
        let dst = validate_dst_handle(dst)?;
        let kind = validate_edge_kind(Some(kind))?;
        let kind = (!kind.is_empty()).then_some(kind);
        let op = CommitOp::DeleteEdge { actor: actor.clone(), src, dst, kind };
        let res = self
            .commit_with_meta(&actor, &[], &[op], &CommitMeta::default())
            .map_err(String::from)?;
        Ok(!res.events.is_empty())
    }

    // ── Typed graph helpers ───────────────────────────────────────────────────────────────────

    fn put_typed<T: TypedNode>(
        &self,
        caller: &Caller,
        id: Option<&str>,
        value: &T,
    ) -> Result<VersionedNode<T>, String> {
        self.put_typed_cas(caller, id, value, &[], None)
    }

    fn put_typed_cas<T: TypedNode>(
        &self,
        caller: &Caller,
        id: Option<&str>,
        value: &T,
        extra_tags: &[String],
        expected_version: Option<u64>,
    ) -> Result<VersionedNode<T>, String> {
        let (tags, body) = prepare_typed_node(value, extra_tags)?;
        let node = self.node_put(
            caller,
            NodePutReq { id: id.map(str::to_string), tags, body, expected_version },
        )?;
        VersionedNode::from_node(node)
    }

    fn get_typed<T: TypedNode>(&self, id: &str) -> Result<Option<VersionedNode<T>>, String> {
        match self.node_get(id)? {
            Some(node) => VersionedNode::from_node(node).map(Some),
            None => Ok(None),
        }
    }

    fn query_typed<T: TypedNode>(
        &self,
        mut query: NodeQuery,
    ) -> Result<Vec<VersionedNode<T>>, String> {
        let kind = String::from(T::kind()?);
        if !query.tags.iter().any(|t| t == &kind) {
            query.tags.push(kind);
        }
        self.node_query(query)?.into_iter().map(VersionedNode::from_node).collect()
    }

    fn link_typed<E: TypedEdge>(
        &self,
        caller: &Caller,
        src: &str,
        dst: &Handle,
    ) -> Result<TypedEdgeRecord<E>, String> {
        let kind = validated_typed_edge_kind::<E>()?;
        let edge = self.edge_put_kind(caller, src, dst, kind.as_str())?;
        TypedEdgeRecord::try_from_edge(edge)
    }

    fn unlink_typed<E: TypedEdge>(
        &self,
        caller: &Caller,
        src: &str,
        dst: &Handle,
    ) -> Result<bool, String> {
        let kind = E::kind()?;
        self.edge_delete_kind(caller, src, dst, kind.as_str())
    }

    fn edges_typed<E: TypedEdge>(
        &self,
        src: Option<&str>,
        dst: Option<&Handle>,
    ) -> Result<Vec<TypedEdgeRecord<E>>, String> {
        let kind = E::kind()?;
        let dst_s = dst.map(Handle::as_str);
        self.edge_list_kind(src, dst_s.as_deref(), Some(kind.as_str()))?
            .into_iter()
            .map(TypedEdgeRecord::try_from_edge)
            .collect()
    }

    fn backfill_typed_edges(
        &self,
        caller: &Caller,
        rules: &[EdgeBackfillRule],
    ) -> Result<EdgeBackfillReport, String> {
        const CHUNK_EDGES: usize = 128;
        let actor = canonical_caller_principal(&caller.principal)?;
        let raw_caller = Caller::raw(actor.clone());
        if rules.is_empty() {
            return Ok(EdgeBackfillReport::default());
        }

        let mut from_kinds = BTreeSet::new();
        let mut to_kinds = BTreeSet::new();
        for r in rules {
            let fk = validate_edge_kind(Some(&r.from_kind))?;
            if fk != r.from_kind {
                return Err(format!("invalid backfill from_kind '{}'", r.from_kind));
            }
            from_kinds.insert(fk);
            to_kinds.insert(r.to_kind.as_str().to_string());
        }
        if let Some(overlap) = from_kinds.intersection(&to_kinds).next() {
            return Err(format!(
                "chained backfill edge kind '{overlap}' appears as both from_kind and to_kind; collapse rules into single-hop mappings"
            ));
        }

        let mut candidates = Vec::new();
        for fk in &from_kinds {
            candidates.extend(self.edge_list_kind(None, None, Some(fk.as_str()))?);
        }
        let mut report =
            EdgeBackfillReport { scanned: candidates.len(), ..EdgeBackfillReport::default() };
        if candidates.is_empty() {
            return Ok(report);
        }

        let mut existing_targets: HashSet<(String, String, String)> = HashSet::new();
        for tk in &to_kinds {
            for e in self.edge_list_kind(None, None, Some(tk.as_str()))? {
                existing_targets.insert((e.src, e.dst, e.kind));
            }
        }

        let mut tag_cache: HashMap<String, Option<Vec<String>>> = HashMap::new();
        let mut load_tags = |id: &str| -> Result<Option<Vec<String>>, String> {
            if let Some(cached) = tag_cache.get(id) {
                return Ok(cached.clone());
            }
            let fetched = self.node_get(id)?.map(|n| n.tags);
            tag_cache.insert(id.to_string(), fetched.clone());
            Ok(fetched)
        };

        let mut pre_batch: Vec<Precondition> = Vec::new();
        let mut op_batch: Vec<CommitOp> = Vec::new();
        let mut batched_edges = 0usize;

        for edge in candidates {
            let dst_handle = Handle::parse(&edge.dst)?;
            let needs_src =
                rules.iter().any(|r| r.from_kind == edge.kind && !r.from_node_kinds.is_empty());
            let needs_dst =
                rules.iter().any(|r| r.from_kind == edge.kind && !r.to_node_kinds.is_empty());
            let src_tags = if needs_src { load_tags(&edge.src)? } else { None };
            let dst_tags = if needs_dst {
                match &dst_handle {
                    Handle::Node(nid) => load_tags(nid)?,
                    Handle::Human(_) | Handle::Agent(_) => load_tags(&edge.dst)?,
                    Handle::Role(_) => None,
                }
            } else {
                None
            };

            let Some(rule) = rules.iter().find(|r| {
                r.matches(&edge.kind, src_tags.as_deref(), &dst_handle, dst_tags.as_deref())
            }) else {
                report.unmatched += 1;
                continue;
            };
            let target_kind = rule.to_kind.as_str();
            if edge.kind == target_kind {
                report.unmatched += 1;
                continue;
            }

            let old_kind = (!edge.kind.is_empty()).then(|| edge.kind.clone());
            pre_batch.push(Precondition::EdgeExists {
                src: edge.src.clone(),
                dst: dst_handle.clone(),
                kind: old_kind.clone(),
                exists: true,
            });
            op_batch.push(CommitOp::DeleteEdge {
                actor: actor.clone(),
                src: edge.src.clone(),
                dst: dst_handle.clone(),
                kind: old_kind,
            });

            let dst_str = dst_handle.as_str();
            existing_targets.remove(&(edge.src.clone(), dst_str.clone(), edge.kind.clone()));
            let key = (edge.src.clone(), dst_str, target_kind.to_string());
            if existing_targets.insert(key) {
                op_batch.push(CommitOp::PutEdge {
                    actor: actor.clone(),
                    src: edge.src,
                    dst: dst_handle,
                    kind: Some(target_kind.to_string()),
                });
                report.migrated += 1;
                *report.per_kind.entry(rule.to_kind.clone()).or_insert(0) += 1;
            } else {
                report.deduplicated += 1;
            }

            batched_edges += 1;
            if batched_edges >= CHUNK_EDGES {
                self.commit_as(&raw_caller, &pre_batch, &op_batch).map_err(String::from)?;
                pre_batch.clear();
                op_batch.clear();
                batched_edges = 0;
            }
        }

        if !op_batch.is_empty() {
            self.commit_as(&raw_caller, &pre_batch, &op_batch).map_err(String::from)?;
        }
        Ok(report)
    }

    fn delete_legacy_nodes(&self, tag: &str, id_prefix: &str) -> Result<(), String> {
        let norm_tag = normalize_tag(tag)?;
        let prefix = validate_id("id_prefix", id_prefix)?;
        let is_legacy_node = |n: &Node| {
            !n.deleted
                && n.id.strip_prefix(prefix).is_some_and(|rest| !rest.trim().is_empty())
                && n.tags.iter().all(|t| t == &norm_tag)
        };
        let mut by_owner: BTreeMap<String, Vec<CommitOp>> = BTreeMap::new();
        let mut seen = BTreeSet::new();
        let mut multi_user: Option<bool> = None;
        for n in self
            .node_query(NodeQuery {
                tags: vec![norm_tag.clone()],
                limit: Some(500),
                ..Default::default()
            })?
            .into_iter()
            .chain(self.node_query(NodeQuery { limit: Some(500), ..Default::default() })?)
            .filter(is_legacy_node)
        {
            if seen.insert(n.id.clone()) {
                let actor = if n.owner.trim().is_empty() || is_store_principal(&n.owner) {
                    let is_mu = match multi_user {
                        Some(v) => v,
                        None => *multi_user.insert(self.is_multi_user()?),
                    };
                    if is_mu {
                        STORE_PRINCIPAL.to_string()
                    } else {
                        DEFAULT_HUMAN_PRINCIPAL.to_string()
                    }
                } else {
                    Caller::new(&n.owner).principal
                };
                by_owner
                    .entry(actor.clone())
                    .or_default()
                    .push(CommitOp::DeleteNode { id: n.id, actor });
            }
        }
        for (actor, ops) in by_owner {
            self.commit_with_meta(&actor, &[], &ops, &CommitMeta::default())
                .map_err(String::from)?;
        }
        Ok(())
    }

    // ── Typed & raw ORM table helpers ─────────────────────────────────────────────────────────

    fn ensure_record_table<R: StoreRecord>(&self) -> Result<(), String> {
        self.ensure_table(&R::SCHEMA)
    }

    fn table_get<R: StoreRecord>(&self, pk: impl Into<SqlVal>) -> Result<Option<R>, String> {
        Ok(self.table_get_versioned::<R>(pk)?.map(|v| v.record))
    }

    fn table_get_versioned<R: StoreRecord>(
        &self,
        pk: impl Into<SqlVal>,
    ) -> Result<Option<VersionedRow<R>>, String> {
        self.ensure_record_table::<R>()?;
        let row = match self
            .read(StoreRead::TableGet { table: R::SCHEMA.name.into(), pk: pk.into() })?
        {
            StoreReadResult::TableRow(row) => row,
            _ => return Err("unexpected result".into()),
        };
        row.map(|r| decode_versioned::<R>(&r)).transpose()
    }

    fn table_query<R: StoreRecord>(&self, query: TableQuery) -> Result<Vec<R>, String> {
        Ok(self.table_query_versioned::<R>(query)?.into_iter().map(|v| v.record).collect())
    }

    fn table_query_versioned<R: StoreRecord>(
        &self,
        query: TableQuery,
    ) -> Result<Vec<VersionedRow<R>>, String> {
        self.ensure_record_table::<R>()?;
        let rows = match self.read(StoreRead::TableQuery { table: R::SCHEMA.name.into(), query })? {
            StoreReadResult::TableRows(rows) => rows,
            _ => return Err("unexpected result".into()),
        };
        rows.iter().map(decode_versioned::<R>).collect()
    }

    fn table_list<R: StoreRecord>(&self) -> Result<Vec<R>, String> {
        self.table_query(TableQuery::new())
    }

    fn table_list_versioned<R: StoreRecord>(&self) -> Result<Vec<VersionedRow<R>>, String> {
        self.table_query_versioned(TableQuery::new())
    }

    fn table_filter<R: StoreRecord>(&self, filter: Filter) -> Result<Vec<R>, String> {
        self.table_query(TableQuery::new().filter(filter))
    }

    fn try_table_get<R: StoreRecord>(&self, pk: impl Into<SqlVal>) -> Result<Option<R>, String> {
        Ok(self.try_table_get_versioned::<R>(pk)?.map(|v| v.record))
    }

    fn try_table_get_versioned<R: StoreRecord>(
        &self,
        pk: impl Into<SqlVal>,
    ) -> Result<Option<VersionedRow<R>>, String> {
        let req = StoreRead::TableGet { table: R::SCHEMA.name.into(), pk: pk.into() };
        match self.try_read_table(&R::SCHEMA, req)? {
            Some(StoreReadResult::TableRow(row)) => {
                row.map(|r| decode_versioned::<R>(&r)).transpose()
            }
            Some(_) => Err("unexpected result".into()),
            None => Ok(None),
        }
    }

    fn try_table_query<R: StoreRecord>(&self, query: TableQuery) -> Result<Vec<R>, String> {
        Ok(self.try_table_query_versioned::<R>(query)?.into_iter().map(|v| v.record).collect())
    }

    fn try_table_query_versioned<R: StoreRecord>(
        &self,
        query: TableQuery,
    ) -> Result<Vec<VersionedRow<R>>, String> {
        let req = StoreRead::TableQuery { table: R::SCHEMA.name.into(), query };
        match self.try_read_table(&R::SCHEMA, req)? {
            Some(StoreReadResult::TableRows(rows)) => {
                rows.iter().map(decode_versioned::<R>).collect()
            }
            Some(_) => Err("unexpected result".into()),
            None => Ok(Vec::new()),
        }
    }

    fn try_table_list<R: StoreRecord>(&self) -> Result<Vec<R>, String> {
        self.try_table_query(TableQuery::new())
    }

    fn try_table_list_versioned<R: StoreRecord>(&self) -> Result<Vec<VersionedRow<R>>, String> {
        self.try_table_query_versioned(TableQuery::new())
    }

    fn try_table_filter<R: StoreRecord>(&self, filter: Filter) -> Result<Vec<R>, String> {
        self.try_table_query(TableQuery::new().filter(filter))
    }

    fn table_put<R: StoreRecord>(
        &self,
        caller: &Caller,
        record: &R,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let actor = canonical_caller_principal(&caller.principal)?;
        let pre = table_pre::<R>(record.primary_key_val(), expected_version)?;
        let op = CommitOp::table_put(&actor, record, silent)?;
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        let row =
            res.table_rows.into_iter().next().ok_or_else(|| "no table row".to_string())?.row;
        decode_versioned::<R>(&row)
    }

    fn table_patch<R: StoreRecord>(
        &self,
        caller: &Caller,
        pk: impl Into<SqlVal>,
        fields: BTreeMap<String, SqlVal>,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let actor = canonical_caller_principal(&caller.principal)?;
        let pk = pk.into();
        let pre = table_pre::<R>(pk.clone(), expected_version)?;
        let op = CommitOp::table_patch::<R>(&actor, pk, fields, silent);
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        let row =
            res.table_rows.into_iter().next().ok_or_else(|| "no table row".to_string())?.row;
        decode_versioned::<R>(&row)
    }

    fn table_touch<R: StoreRecord>(
        &self,
        caller: &Caller,
        pk: impl Into<SqlVal>,
        col: &str,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.table_patch(
            caller,
            pk,
            BTreeMap::from([(col.to_owned(), self.now_ms().into())]),
            expected_version,
            silent,
        )
    }

    fn table_merge_json<R: StoreRecord>(
        &self,
        caller: &Caller,
        pk: impl Into<SqlVal>,
        col: &str,
        patch: impl IntoIterator<Item = (String, Option<Value>)>,
        silent: bool,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let pk = pk.into();
        let cur = self.table_get_versioned::<R>(pk.clone())?.ok_or_else(|| {
            format!("row '{}' in table '{}' does not exist", pk.display_key(), R::SCHEMA.name)
        })?;
        let expected = Some(cur.version);
        let cols = cur.record.to_columns()?;
        let cur_json = match cols.get(col) {
            Some(SqlVal::Json(v)) => v.clone(),
            Some(SqlVal::Null) | None => Value::Object(Default::default()),
            other => return Err(format!("column '{col}' is not Json: {other:?}")),
        };
        let merged = merge_json_object(cur_json, patch);
        self.table_patch::<R>(
            caller,
            pk,
            BTreeMap::from([(col.to_owned(), merged.into())]),
            expected,
            silent,
        )
    }

    fn table_upsert_cas<R: StoreRecord>(
        &self,
        caller: &Caller,
        pk: impl Into<SqlVal>,
        expected_version: Option<u64>,
        silent: bool,
        f: impl FnOnce(Option<R>) -> Result<R, String>,
    ) -> Result<VersionedRow<R>, String> {
        self.ensure_record_table::<R>()?;
        let pk = pk.into();
        let cur = self.table_get_versioned::<R>(pk)?;
        let ver = expected_version.or_else(|| cur.as_ref().map(|v| v.version));
        let next = f(cur.map(|v| v.record))?;
        self.table_put(caller, &next, ver, silent)
    }

    fn table_delete<R: StoreRecord>(
        &self,
        caller: &Caller,
        pk: impl Into<SqlVal>,
        expected_version: Option<u64>,
        silent: bool,
    ) -> Result<bool, String> {
        self.ensure_record_table::<R>()?;
        let actor = canonical_caller_principal(&caller.principal)?;
        let pk = pk.into();
        let pre = table_pre::<R>(pk.clone(), expected_version)?;
        let op = CommitOp::table_delete::<R>(&actor, pk, silent);
        let res = self
            .commit_with_meta(&actor, pre.as_slice(), &[op], &CommitMeta::default())
            .map_err(String::from)?;
        Ok(!res.deleted_rows.is_empty())
    }

    fn raw_table_get(&self, table: &str, pk: impl Into<SqlVal>) -> Result<Option<RowData>, String> {
        match self.read(StoreRead::TableGet { table: table.into(), pk: pk.into() }) {
            Ok(StoreReadResult::TableRow(r)) => Ok(r),
            Ok(_) => Err("unexpected result".into()),
            Err(e) if is_unregistered_table_err(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn raw_table_query(&self, table: &str, query: TableQuery) -> Result<Vec<RowData>, String> {
        match self.read(StoreRead::TableQuery { table: table.into(), query }) {
            Ok(StoreReadResult::TableRows(rs)) => Ok(rs),
            Ok(_) => Err("unexpected result".into()),
            Err(e) if is_unregistered_table_err(&e) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    fn raw_table_merge_json(
        &self,
        caller: &Caller,
        table: &str,
        pk: impl Into<SqlVal>,
        col: &str,
        patch: impl IntoIterator<Item = (String, Option<Value>)>,
        silent: bool,
    ) -> Result<RowData, String> {
        let actor = canonical_caller_principal(&caller.principal)?;
        let pk = pk.into();
        let row = self.raw_table_get(table, pk.clone())?.ok_or_else(|| {
            format!("row '{}' in table '{table}' does not exist", pk.display_key())
        })?;
        let is_text = matches!(row.columns.get(col), Some(SqlVal::Text(_)));
        let merged = merge_json_object(row.get_json(col)?, patch);
        let val = if is_text { SqlVal::Text(merged.to_string()) } else { SqlVal::Json(merged) };
        let pre: Vec<Precondition> = row
            .version
            .map(|expected| Precondition::TableVersion {
                table: table.into(),
                pk: pk.clone(),
                expected,
            })
            .into_iter()
            .collect();
        let op = CommitOp::TablePatch {
            table: table.into(),
            pk,
            fields: BTreeMap::from([(col.to_owned(), val)]),
            actor: actor.clone(),
            silent,
        };
        let res = self
            .commit_with_meta(&actor, &pre, &[op], &CommitMeta::default())
            .map_err(String::from)?;
        Ok(res.table_rows.into_iter().next().ok_or_else(|| "no table row".to_string())?.row)
    }

    fn raw_table_delete(
        &self,
        caller: &Caller,
        table: &str,
        pk: impl Into<SqlVal>,
        silent: bool,
    ) -> Result<bool, String> {
        let pk = pk.into();
        if self.raw_table_get(table, pk.clone())?.is_none() {
            return Ok(false);
        }
        let actor = canonical_caller_principal(&caller.principal)?;
        let op = CommitOp::TableDelete { table: table.into(), pk, actor: actor.clone(), silent };
        let res = self
            .commit_with_meta(&actor, &[], &[op], &CommitMeta::default())
            .map_err(String::from)?;
        Ok(!res.deleted_rows.is_empty())
    }
}

impl<T: StoreBackend + ?Sized> StoreBackendExt for T {}

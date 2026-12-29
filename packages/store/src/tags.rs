//! Tag-native mutation, indexed query, and watch lookup helpers
//! operating directly on [`Node::tags`] + `node_tag_index` (zero `tags`,
//! `node_tags`, or `edge_tags` ORM tables; zero `kind:<k>` / `effective_kind` aliases).

use crate::backend::{
    canonical_caller_principal, normalize_filter_tags, normalize_tags, opt_trimmed, validate_id,
    Caller, CommitError, CommitOp, NodeQuery, NodeTagEntry, Precondition,
};
use crate::store::Store;
use crate::watcher::NodeTagLookup;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub use impromptu_core::state::{
    format_edge_id, list_tag_summaries_backend, list_tags_snapshot_backend,
    node_tag_entries_backend, parse_edge_id, TagOpError, TagSummary, TagsSnapshot,
    EVENT_TAGS_APPLIED,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ApplyTagsReq {
    pub node_id: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyTagsResult {
    pub node_id: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub tags: Vec<String>,
    pub version: u64,
    pub changed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct QueryTagsReq {
    pub tags: Vec<String>,
    #[serde(default = "default_true")]
    pub match_all: bool,
    pub exclude_tags: Vec<String>,
    pub node_id: Option<String>,
    pub prefix: Option<String>,
    pub limit: Option<usize>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryTagsResult {
    pub tags: Vec<TagSummary>,
    pub node_ids: Vec<String>,
    pub node_tags: BTreeMap<String, Vec<String>>,
}


/// Applies `add` and `remove` tag mutations atomically to `req.node_id` via CAS-guarded
/// [`CommitOp::AddTags`] and [`CommitOp::RemoveTags`].
pub fn apply_tags(
    store: &Store,
    caller: &Caller,
    req: ApplyTagsReq,
) -> Result<ApplyTagsResult, TagOpError> {
    let actor = canonical_caller_principal(&caller.principal).map_err(TagOpError::Invalid)?;
    let nid = validate_id("node_id", &req.node_id).map_err(TagOpError::Invalid)?.to_string();
    let add_norm = normalize_tags(&req.add).map_err(TagOpError::Invalid)?;
    let rem_norm = normalize_tags(&req.remove).map_err(TagOpError::Invalid)?;
    if add_norm.is_empty() && rem_norm.is_empty() {
        return Err(TagOpError::Invalid("apply_tags requires non-empty add or remove".into()));
    }
    let add_set: BTreeSet<String> = add_norm.iter().cloned().collect();
    let rem_only: Vec<String> = rem_norm.into_iter().filter(|t| !add_set.contains(t)).collect();

    for _ in 0..8 {
        let cur = store
            .node_get(&nid)
            .map_err(TagOpError::Store)?
            .filter(|n| !n.deleted)
            .ok_or_else(|| TagOpError::NotFound(format!("node '{nid}' not found")))?;
        if let Some(exp) = req.expected_version {
            if cur.version != exp {
                return Err(TagOpError::Conflict(crate::backend::cas_conflict(
                    "node",
                    &nid,
                    exp,
                    cur.version,
                )));
            }
        }
        let to_add: Vec<String> =
            add_norm.iter().filter(|t| !cur.has_tag(t)).cloned().collect();
        let to_rem: Vec<String> =
            rem_only.iter().filter(|t| cur.has_tag(t)).cloned().collect();
        if to_add.is_empty() && to_rem.is_empty() {
            return Ok(ApplyTagsResult {
                node_id: nid,
                added: Vec::new(),
                removed: Vec::new(),
                tags: cur.tags,
                version: cur.version,
                changed: false,
            });
        }
        let mut ops = Vec::new();
        if !to_add.is_empty() {
            ops.push(CommitOp::AddTags {
                id: nid.clone(),
                tags: to_add.clone(),
                actor: actor.clone(),
            });
        }
        if !to_rem.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: nid.clone(),
                tags: to_rem.clone(),
                actor: actor.clone(),
            });
        }
        ops.push(CommitOp::EmitEvent {
            kind: EVENT_TAGS_APPLIED.into(),
            actor: actor.clone(),
            target: format!("node:{nid}"),
            payload: json!({
                "node_id": nid,
                "added": to_add,
                "removed": to_rem,
            }),
        });
        let pre = vec![Precondition::NodeVersion { id: nid.clone(), expected: cur.version }];
        match store.commit_as(&Caller::raw(actor.clone()), &pre, &ops) {
            Ok(res) => {
                let updated = res
                    .nodes
                    .into_iter()
                    .rev()
                    .find(|n| n.id == nid)
                    .unwrap_or(cur);
                return Ok(ApplyTagsResult {
                    node_id: nid,
                    added: to_add,
                    removed: to_rem,
                    tags: updated.tags,
                    version: updated.version,
                    changed: true,
                });
            }
            Err(CommitError::PreconditionFailed(_)) if req.expected_version.is_none() => {
                continue;
            }
            Err(e) => return Err(TagOpError::from(e)),
        }
    }
    Err(TagOpError::Conflict(format!("apply_tags CAS contention exceeded on '{nid}'")))
}

/// Reads per-tag source/timestamp index entries for `node_id` (or all active nodes when `None`).
pub fn node_tag_entries(
    store: &Store,
    node_id: Option<&str>,
    tag: Option<&str>,
    limit: Option<usize>,
) -> Result<Vec<NodeTagEntry>, String> {
    node_tag_entries_backend(store.backend().as_ref(), node_id, tag, limit)
}

/// Reads aggregated tag counts from `node_tag_index`, optionally filtered by prefix.
pub fn list_tag_summaries(store: &Store, prefix: Option<&str>) -> Result<Vec<TagSummary>, String> {
    list_tag_summaries_backend(store.backend().as_ref(), prefix)
}

/// Returns a complete snapshot of active tag summaries and `node_tag_index` entries.
pub fn list_tags_snapshot(store: &Store) -> Result<TagsSnapshot, String> {
    list_tags_snapshot_backend(store.backend().as_ref())
}

/// Queries tag summaries and/or matching nodes via `node_tag_index`.
pub fn query_tags(store: &Store, req: QueryTagsReq) -> Result<QueryTagsResult, TagOpError> {
    let filter_tags = normalize_filter_tags(&req.tags).map_err(TagOpError::Invalid)?;
    let exclude_tags = normalize_filter_tags(&req.exclude_tags).map_err(TagOpError::Invalid)?;
    let tags = list_tag_summaries(store, req.prefix.as_deref()).map_err(TagOpError::Store)?;

    let mut node_ids = Vec::new();
    let mut node_tags = BTreeMap::new();

    if let Some(nid) = opt_trimmed(req.node_id.as_deref()) {
        let clean = validate_id("node_id", &nid).map_err(TagOpError::Invalid)?;
        if let Some(n) =
            store.node_get(clean).map_err(TagOpError::Store)?.filter(|n| !n.deleted)
        {
            let matches = if filter_tags.is_empty() && exclude_tags.is_empty() {
                true
            } else if req.match_all {
                crate::backend::tags_match_query(&n.tags, &filter_tags, &[], &exclude_tags)
            } else {
                crate::backend::tags_match_query(&n.tags, &[], &filter_tags, &exclude_tags)
            };
            if matches {
                node_ids.push(n.id.clone());
                node_tags.insert(n.id, n.tags);
            }
        }
    } else if !filter_tags.is_empty() || !exclude_tags.is_empty() {
        let q = if req.match_all {
            NodeQuery { tags: filter_tags, exclude_tags, limit: req.limit, ..Default::default() }
        } else {
            NodeQuery {
                any_tags: filter_tags,
                exclude_tags,
                limit: req.limit,
                ..Default::default()
            }
        };
        for n in store.node_query(q).map_err(TagOpError::Store)? {
            node_ids.push(n.id.clone());
            node_tags.insert(n.id, n.tags);
        }
    }
    node_ids.sort();
    Ok(QueryTagsResult { tags, node_ids, node_tags })
}

/// Canonical `Node.tags` lookup callback for [`crate::watcher::StoreWatcher::with_tag_lookup`].
pub fn store_tag_lookup() -> NodeTagLookup {
    Arc::new(|store: &Store, node_id: &str| {
        Ok(store
            .node_get(node_id)?
            .filter(|n| !n.deleted)
            .map(|n| n.tags)
            .unwrap_or_default())
    })
}

//! Semantic tag/node deduplication (`node_merge`, `merge_tags`, `superseded_by`) and fuzzy tag /
//! node-Jaccard similarity over [`dyn StoreBackend`].

use crate::edges::EDGE_KIND_SUPERSEDED_BY;
use crate::task_dispatch::{
    task_terminal_done_resolution, RESOLUTION_SUPERSEDED, TAG_CIRCUIT_OPEN, TAG_PARKED,
    TAG_STATUS_DONE, TAG_TASK,
};
use impromptu_core::state::{
    canonical_caller_principal, is_human_principal, normalize_tag, opt_trimmed, validate_id, Caller,
    CommitOp, Handle, Node, NodeQuery, Precondition,
};
use impromptu_core::state::{list_tag_summaries_backend, StoreBackend, StoreBackendExt, TagOpError};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map};
use std::collections::BTreeSet;

pub const EVENT_TAGS_MERGED: &str = "tags.merged";
pub const EVENT_NODES_MERGED: &str = "nodes.merged";
pub const TAG_SUPERSEDED: &str = "superseded";
const DEFAULT_SIMILAR_THRESHOLD: f64 = 0.45;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct MergeTagsReq {
    pub source_tag: Option<String>,
    pub target_tag: Option<String>,
    pub source_node_id: Option<String>,
    pub target_node_id: Option<String>,
    pub expected_source_version: Option<u64>,
    pub expected_target_version: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NodeMergeReq {
    pub source_node_id: String,
    pub target_node_id: String,
    pub expected_source_version: Option<u64>,
    pub expected_target_version: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeTagsResult {
    pub mode: String,
    pub changed: bool,
    pub moved_tags: usize,
    pub repointed_edges: usize,
    pub source: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimilarTag {
    pub source: String,
    pub target: String,
    pub score: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimilarNode {
    pub node_id: String,
    pub title: String,
    pub shared_tags: Vec<String>,
    pub score: f64,
    pub version: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SimilarityReport {
    pub node_id: Option<String>,
    pub similar_tags: Vec<SimilarTag>,
    pub similar_nodes: Vec<SimilarNode>,
}

pub fn node_merge(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: NodeMergeReq,
) -> Result<MergeTagsResult, TagOpError> {
    let actor = canonical_caller_principal(&caller.principal).map_err(TagOpError::Invalid)?;
    merge_nodes(
        store,
        &actor,
        &req.source_node_id,
        &req.target_node_id,
        req.expected_source_version,
        req.expected_target_version,
    )
}

pub fn merge_tags(
    store: &dyn StoreBackend,
    caller: &Caller,
    req: MergeTagsReq,
) -> Result<MergeTagsResult, TagOpError> {
    let actor = canonical_caller_principal(&caller.principal).map_err(TagOpError::Invalid)?;
    match (&req.source_tag, &req.target_tag, &req.source_node_id, &req.target_node_id) {
        (Some(st), Some(tt), None, None) => merge_tag_rewrite(store, &actor, st, tt),
        (None, None, Some(sn), Some(tn)) => merge_nodes(
            store,
            &actor,
            sn,
            tn,
            req.expected_source_version,
            req.expected_target_version,
        ),
        _ => Err(TagOpError::Invalid(
            "specify either (source_tag, target_tag) or (source_node_id, target_node_id)".into(),
        )),
    }
}

fn merge_tag_rewrite(
    store: &dyn StoreBackend,
    actor: &str,
    raw_src: &str,
    raw_dst: &str,
) -> Result<MergeTagsResult, TagOpError> {
    crate::waiting::validate_waiting_tag(raw_src).map_err(TagOpError::Invalid)?;
    crate::waiting::validate_waiting_tag(raw_dst).map_err(TagOpError::Invalid)?;
    let src = normalize_tag(raw_src).map_err(TagOpError::Invalid)?;
    let dst = normalize_tag(raw_dst).map_err(TagOpError::Invalid)?;
    if src == dst {
        return Err(TagOpError::Invalid(
            "source_tag and target_tag resolve to the same tag".into(),
        ));
    }
    let policy =
        crate::store_rules::effective_backend_protected_writes_rules(store).map_err(TagOpError::Store)?;
    if (crate::store_rules::rules_is_protected_tag(&policy, &src)
        || crate::store_rules::rules_is_protected_tag(&policy, &dst))
        && !is_human_principal(actor)
    {
        return Err(TagOpError::PermissionDenied(format!(
            "permission denied: caller '{actor}' cannot merge protected tags ('{src}' -> '{dst}')"
        )));
    }
    let carriers: Vec<Node> = store
        .node_query(NodeQuery { tags: vec![src.clone()], ..Default::default() })
        .map_err(TagOpError::Store)?;
    let mut pre = Vec::with_capacity(carriers.len());
    let mut ops = Vec::with_capacity(carriers.len() * 2 + 1);
    let mut moved_tags = 0usize;
    for n in &carriers {
        pre.push(Precondition::NodeVersion { id: n.id.clone(), expected: n.version });
        if !n.has_tag(&dst) {
            if crate::waiting::is_waiting_tag(&dst) {
                let mut combined = crate::waiting::collect_waiting_tags(&n.tags);
                combined.remove(&src);
                combined.insert(dst.clone());
                let combined_vec: Vec<String> = combined.into_iter().collect();
                crate::waiting::validate_waiting_tags(&combined_vec)
                    .map_err(TagOpError::Invalid)?;
            }
            ops.push(CommitOp::AddTags {
                id: n.id.clone(),
                tags: vec![dst.clone()],
                actor: actor.into(),
            });
        }
        ops.push(CommitOp::RemoveTags {
            id: n.id.clone(),
            tags: vec![src.clone()],
            actor: actor.into(),
        });
        moved_tags += 1;
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_TAGS_MERGED.into(),
        actor: actor.into(),
        target: dst.clone(),
        payload: json!({ "source_tag": src, "target_tag": dst, "moved_tags": moved_tags }),
    });
    store.commit_as(&Caller::raw(actor), &pre, &ops)?;
    Ok(MergeTagsResult {
        mode: "tag_rewrite".into(),
        changed: moved_tags > 0,
        moved_tags,
        repointed_edges: 0,
        source: src,
        target: dst,
    })
}

fn merge_nodes(
    store: &dyn StoreBackend,
    actor: &str,
    raw_src: &str,
    raw_dst: &str,
    exp_src_ver: Option<u64>,
    exp_dst_ver: Option<u64>,
) -> Result<MergeTagsResult, TagOpError> {
    let src_id = validate_id("source_node_id", raw_src).map_err(TagOpError::Invalid)?;
    let dst_id = validate_id("target_node_id", raw_dst).map_err(TagOpError::Invalid)?;
    if src_id == dst_id {
        return Err(TagOpError::Invalid("source_node_id and target_node_id must differ".into()));
    }
    let src_node = store
        .node_get(src_id)
        .map_err(TagOpError::Store)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| TagOpError::NotFound(format!("source node '{src_id}' not found")))?;
    let dst_node = store
        .node_get(dst_id)
        .map_err(TagOpError::Store)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| TagOpError::NotFound(format!("target node '{dst_id}' not found")))?;

    let policy =
        crate::store_rules::effective_backend_protected_writes_rules(store).map_err(TagOpError::Store)?;
    if (crate::store_rules::rules_is_protected_node(&policy, Some(src_id), &src_node.tags)
        || crate::store_rules::rules_is_protected_node(&policy, Some(dst_id), &dst_node.tags))
        && !is_human_principal(actor)
    {
        return Err(TagOpError::PermissionDenied(format!(
            "permission denied: caller '{actor}' cannot merge protected nodes ('{src_id}' -> '{dst_id}')"
        )));
    }
    if !src_node.body["superseded_by"].is_null() {
        return Err(TagOpError::Conflict(format!(
            "source node '{src_id}' is already superseded by '{}'",
            src_node.body["superseded_by"].as_str().unwrap_or("")
        )));
    }
    if !dst_node.body["superseded_by"].is_null() {
        return Err(TagOpError::Conflict(format!(
            "target node '{dst_id}' is already superseded by '{}'",
            dst_node.body["superseded_by"].as_str().unwrap_or("")
        )));
    }
    if let Some(exp) = exp_src_ver {
        if src_node.version != exp {
            return Err(TagOpError::Conflict(format!(
                "CAS conflict on source node '{src_id}': expected v{exp}, got v{}",
                src_node.version
            )));
        }
    }
    if let Some(exp) = exp_dst_ver {
        if dst_node.version != exp {
            return Err(TagOpError::Conflict(format!(
                "CAS conflict on target node '{dst_id}': expected v{exp}, got v{}",
                dst_node.version
            )));
        }
    }

    let pre = vec![
        Precondition::NodeVersion { id: src_id.into(), expected: src_node.version },
        Precondition::NodeVersion { id: dst_id.into(), expected: dst_node.version },
    ];
    let mut ops = Vec::new();
    let src_is_task = src_node.has_tag(TAG_TASK);
    let to_copy: Vec<String> = src_node
        .tags
        .iter()
        .filter(|t| {
            let s = t.as_str();
            s != TAG_SUPERSEDED
                && !dst_node.has_tag(t)
                && !(src_is_task
                    && (s.starts_with("status:")
                        || s == TAG_PARKED
                        || s == TAG_CIRCUIT_OPEN
                        || crate::waiting::is_attention_tag(s)))
        })
        .cloned()
        .collect();
    let to_strip: Vec<String> = src_node
        .tags
        .iter()
        .filter(|t| {
            let s = t.as_str();
            s != TAG_SUPERSEDED && !(src_is_task && (s == TAG_TASK || s == TAG_STATUS_DONE))
        })
        .cloned()
        .collect();
    let moved_tags = to_strip.len();
    if !to_copy.is_empty() {
        let mut combined_waits = crate::waiting::collect_waiting_tags(&dst_node.tags);
        let added_waits = crate::waiting::collect_waiting_tags(&to_copy);
        if !added_waits.is_empty() {
            combined_waits.extend(added_waits);
            let combined: Vec<String> = combined_waits.into_iter().collect();
            crate::waiting::validate_waiting_tags(&combined).map_err(TagOpError::Invalid)?;
        }
        ops.push(CommitOp::AddTags { id: dst_id.into(), tags: to_copy, actor: actor.into() });
    }
    if !to_strip.is_empty() {
        ops.push(CommitOp::RemoveTags { id: src_id.into(), tags: to_strip, actor: actor.into() });
    }
    let mut src_add_tags = Vec::new();
    if !src_node.has_tag(TAG_SUPERSEDED) {
        src_add_tags.push(TAG_SUPERSEDED.into());
    }
    if src_is_task && !src_node.has_tag(TAG_STATUS_DONE) {
        src_add_tags.push(TAG_STATUS_DONE.into());
    }
    if !src_add_tags.is_empty() {
        ops.push(CommitOp::AddTags {
            id: src_id.into(),
            tags: src_add_tags,
            actor: actor.into(),
        });
    }

    let repointed_edges = repoint_merged_edges(store, actor, src_id, dst_id, &mut ops)?;

    let mut src_body = src_node.body.as_object().cloned().unwrap_or_else(Map::new);
    src_body.insert("superseded_by".into(), json!(dst_id));
    if src_is_task {
        src_body.insert("status".into(), json!("done"));
        if task_terminal_done_resolution(&src_node.body).is_none() {
            src_body.insert("resolution".into(), json!(RESOLUTION_SUPERSEDED));
        }
        for key in [
            "parked_reason",
            "parked_stage",
            "circuit_open",
            "needs_redispatch",
            "active_form",
            "active_form_at_ms",
            "blocked_kind",
            "blocked_reason",
        ] {
            src_body.remove(key);
        }
    }
    let src_waits = if src_is_task {
        crate::waiting::collect_waiting_tags(&src_node.tags)
    } else {
        BTreeSet::new()
    };
    let src_wait_fallback = (!src_waits.is_empty())
        .then(|| crate::waiting::node_wait_requester(&src_node))
        .flatten();
    let src_put_tags = if src_is_task {
        vec![TAG_STATUS_DONE.into(), TAG_SUPERSEDED.into(), TAG_TASK.into()]
    } else {
        Vec::new()
    };
    ops.push(CommitOp::PutNode {
        id: Some(src_id.into()),
        tags: src_put_tags,
        owner: src_node.owner,
        body: serde_json::Value::Object(src_body),
    });
    ops.push(CommitOp::PutEdge {
        actor: actor.into(),
        src: src_id.into(),
        dst: Handle::Node(dst_id.into()),
        kind: Some(EDGE_KIND_SUPERSEDED_BY.into()),
    });
    if !src_waits.is_empty() {
        let delta = crate::waiting::WaitTagDelta::from_sets(&src_waits, &BTreeSet::new())
            .map_err(TagOpError::Invalid)?;
        let tag_sources = crate::waiting::load_waiting_tag_sources(store, src_id);
        ops.extend(delta.event_ops(&crate::waiting::WaitEventCtx {
            node_id: src_id,
            actor,
            resolved_by: None,
            open_reason: None,
            resolve_reason: Some(crate::waiting::WAIT_REASON_CLOSED),
            tag_sources: Some(&tag_sources),
            fallback_requester: src_wait_fallback.as_deref(),
            wake_via_lifecycle: false,
        }));
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_NODES_MERGED.into(),
        actor: actor.into(),
        target: dst_id.into(),
        payload: json!({
            "source_node_id": src_id,
            "target_node_id": dst_id,
            "moved_tags": moved_tags,
            "repointed_edges": repointed_edges,
        }),
    });

    crate::waiting::validate_waiting_before_commit(&ops).map_err(TagOpError::Invalid)?;
    store.commit_as(&Caller::raw(actor), &pre, &ops)?;
    Ok(MergeTagsResult {
        mode: "node_merge".into(),
        changed: true,
        moved_tags,
        repointed_edges,
        source: src_id.into(),
        target: dst_id.into(),
    })
}

fn repoint_merged_edges(
    store: &dyn StoreBackend,
    actor: &str,
    src_id: &str,
    dst_id: &str,
    ops: &mut Vec<CommitOp>,
) -> Result<usize, TagOpError> {
    let mut repointed_edges = 0usize;
    let dst_node_handle = format!("node:{dst_id}");
    let src_node_handle = format!("node:{src_id}");
    for e in store.edge_list(Some(src_id), None).map_err(TagOpError::Store)? {
        let h = Handle::parse(&e.dst).map_err(TagOpError::Invalid)?;
        let put_kind = crate::schema::canonicalize_write_edge_kind(&e.kind).to_string();
        let del_kind = (!e.kind.is_empty()).then_some(e.kind);
        ops.push(CommitOp::DeleteEdge {
            actor: actor.into(),
            src: src_id.into(),
            dst: h.clone(),
            kind: del_kind,
        });
        if e.dst != dst_node_handle && e.dst != src_node_handle {
            ops.push(CommitOp::PutEdge {
                actor: actor.into(),
                src: dst_id.into(),
                dst: h,
                kind: Some(put_kind),
            });
            repointed_edges += 1;
        }
    }
    for e in store.edge_list(None, Some(&src_node_handle)).map_err(TagOpError::Store)? {
        let put_kind = crate::schema::canonicalize_write_edge_kind(&e.kind).to_string();
        let del_kind = (!e.kind.is_empty()).then_some(e.kind);
        ops.push(CommitOp::DeleteEdge {
            actor: actor.into(),
            src: e.src.clone(),
            dst: Handle::Node(src_id.into()),
            kind: del_kind,
        });
        if e.src != dst_id && e.src != src_id {
            ops.push(CommitOp::PutEdge {
                actor: actor.into(),
                src: e.src,
                dst: Handle::Node(dst_id.into()),
                kind: Some(put_kind),
            });
            repointed_edges += 1;
        }
    }
    Ok(repointed_edges)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (ab, bb): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=bb.len()).collect();
    let mut curr = vec![0usize; bb.len() + 1];
    for (i, &ca) in ab.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in bb.iter().enumerate() {
            curr[j + 1] =
                (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + usize::from(ca != cb));
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bb.len()]
}

pub fn tag_similarity_score(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let max_len = a.chars().count().max(b.chars().count());
    if max_len == 0 {
        return 0.0;
    }
    let edit_sim = 1.0 - (edit_distance(a, b) as f64 / max_len as f64);
    let (sa, sb) = (a.split(':').next_back().unwrap_or(a), b.split(':').next_back().unwrap_or(b));
    let prefix_bonus =
        if sa.len() >= 3 && sb.len() >= 3 && (sa.starts_with(sb) || sb.starts_with(sa)) {
            0.22
        } else {
            0.0
        };
    (edit_sim + prefix_bonus).min(0.99)
}

pub fn node_tag_jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> (usize, f64) {
    if a.is_empty() || b.is_empty() {
        return (0, 0.0);
    }
    let (inter, union) = (a.intersection(b).count(), a.union(b).count());
    (inter, if union == 0 { 0.0 } else { inter as f64 / union as f64 })
}

pub fn find_similar_tags_and_nodes(
    store: &dyn StoreBackend,
    node_id: Option<&str>,
    threshold: Option<f64>,
) -> Result<SimilarityReport, TagOpError> {
    let min_score = match threshold {
        Some(t) => {
            if !t.is_finite() || !(0.0..=1.0).contains(&t) {
                return Err(TagOpError::Invalid(format!(
                    "threshold must be finite and within [0.0, 1.0], got {t}"
                )));
            }
            t
        }
        None => DEFAULT_SIMILAR_THRESHOLD,
    };
    let summaries = list_tag_summaries_backend(store, None).map_err(TagOpError::Store)?;
    let names: Vec<String> = summaries.into_iter().map(|t| t.name).collect();
    let mut similar_tags = Vec::new();
    for (idx, a) in names.iter().enumerate() {
        for b in names.iter().skip(idx + 1) {
            let score = tag_similarity_score(a, b);
            if score >= min_score {
                similar_tags.push(SimilarTag {
                    source: a.clone(),
                    target: b.clone(),
                    score: (score * 1000.0).round() / 1000.0,
                });
            }
        }
    }
    similar_tags.sort_by(|x, y| y.score.partial_cmp(&x.score).unwrap_or(std::cmp::Ordering::Equal));
    similar_tags.truncate(20);

    let clean_nid = opt_trimmed(node_id)
        .map(|s| validate_id("node_id", &s).map(str::to_string))
        .transpose()
        .map_err(TagOpError::Invalid)?;

    let mut similar_nodes = Vec::new();
    if let Some(ref target_id) = clean_nid {
        if let Some(target_node) = store
            .node_get(target_id)
            .map_err(TagOpError::Store)?
            .filter(|n| !n.deleted)
        {
            let target_tags: BTreeSet<String> = target_node
                .tags
                .into_iter()
                .filter(|t| t != TAG_SUPERSEDED)
                .collect();
            if !target_tags.is_empty() {
                let candidates = store
                    .node_query(NodeQuery {
                        any_tags: target_tags.iter().cloned().collect(),
                        exclude_tags: vec![TAG_SUPERSEDED.into()],
                        limit: Some(500),
                        ..Default::default()
                    })
                    .map_err(TagOpError::Store)?;
                for n in candidates {
                    if &n.id == target_id || n.deleted || !n.body["superseded_by"].is_null() {
                        continue;
                    }
                    let other_tags: BTreeSet<String> =
                        n.tags.into_iter().filter(|t| t != TAG_SUPERSEDED).collect();
                    let (shared_count, score) = node_tag_jaccard(&target_tags, &other_tags);
                    if shared_count >= 1 && score >= min_score {
                        let shared_tags: Vec<String> =
                            target_tags.intersection(&other_tags).cloned().collect();
                        let title = n.body["title"]
                            .as_str()
                            .or_else(|| n.body["summary"].as_str())
                            .unwrap_or(&n.id)
                            .to_string();
                        similar_nodes.push(SimilarNode {
                            node_id: n.id,
                            title,
                            shared_tags,
                            score: (score * 1000.0).round() / 1000.0,
                            version: n.version,
                        });
                    }
                }
                similar_nodes.sort_by(|x, y| {
                    y.score
                        .partial_cmp(&x.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| y.shared_tags.len().cmp(&x.shared_tags.len()))
                });
                similar_nodes.truncate(10);
            }
        }
    }
    Ok(SimilarityReport { node_id: clean_nid, similar_tags, similar_nodes })
}

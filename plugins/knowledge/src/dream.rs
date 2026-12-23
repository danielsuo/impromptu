//! Offline "Dreaming" memory consolidation engine for [`KnowledgeEngine`].
//!
//! Distills observations from recent `Tape` sessions, resolved review defects, and dismissed
//! proposals into deduplicated `kb:candidate` / generalized `kb:lessons` items and maintains a
//! compact, deterministic `<= 2 KiB` `kb:index` pointer/summary document (`kn-kb-index`).

use crate::index::{
    is_node_owner_only, IndexedKnowledge, ARTIFACT_NODE_KIND, ARTIFACT_VERSION_NODE_KIND,
};
use crate::memory::{
    effective_expires_at_ms_for_parts, has_generalized_lesson_evidence, render_kb_index_markdown,
    StoredExpiry, APPLIES_WHEN_TAG_PREFIX, DREAM_DISMISSED_TAG_PREFIX, DREAM_FP_TAG_PREFIX,
    EVIDENCE_TAG_PREFIX, KB_CANDIDATE_TAG, KB_INDEX_MAX_BYTES, MIN_LESSON_EVIDENCE_SESSIONS,
};
use crate::tools::{
    CreateKnowledgeReq, KnowledgeEngine, KnowledgeId, KnowledgeLinks, ReadKnowledgeReq,
    UpdateKnowledgeReq, MAX_REVISIONS, MAX_SUMMARY_CHARS, MAX_TITLE_CHARS,
};
use impromptu_core::lock_or_recover;
use impromptu_store::{normalize_tags, CommitOp, Node, Precondition};
use impromptu_turn::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const METHOD_KNOWLEDGE_DREAM_CONSOLIDATE: &str = "knowledge/dream_consolidate";
pub const KB_INDEX_NODE_ID: &str = "kn-kb-index";
pub const DREAM_LESSON_ID_PREFIX: &str = "kn-dream-";
/// Overhead reserved for `<knowledge-base-data>` fence + header + `kb:index` item metadata so the
/// hydrated block stays strictly `<= KB_INDEX_MAX_BYTES` (`2048` bytes).
const KB_INDEX_FENCE_OVERHEAD_BYTES: usize = 320;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DreamObservationKind {
    TapeFriction,
    ResolvedDefect,
    DismissedProposal,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DreamObservation {
    pub kind: Option<DreamObservationKind>,
    pub session_id: String,
    pub fingerprint: String,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applies_when: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_id: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DreamConsolidateReq {
    pub observations: Vec<DreamObservation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_evidence_sessions: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_index_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rebuild_index: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct DreamConsolidateReport {
    pub candidates_created: usize,
    pub candidates_updated: usize,
    pub lessons_promoted: usize,
    pub suppressed_dismissed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_id: Option<String>,
    pub index_bytes: usize,
    pub affected_ids: Vec<String>,
}

/// Normalizes a fingerprint token for deterministic deduplication across sessions.
pub fn normalize_dream_fingerprint(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_sep = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Deterministic 16-hex SHA-256 digest used for bounded `dream:*` and `evidence:*` tags.
fn dream_hash16(prefix: &[u8], raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(prefix);
    hasher.update(raw.as_bytes());
    let digest = hex::encode(hasher.finalize());
    digest[..16].to_string()
}

/// Bounded collision-free dismissal tag (`dream:dismissed:<16hex>`, always 32 bytes <= 128),
/// sharing the same 16-hex digest space as [`dream_lesson_node_id`].
pub fn dream_dismissed_tag(fingerprint: &str) -> String {
    let norm = normalize_dream_fingerprint(fingerprint);
    format!("{DREAM_DISMISSED_TAG_PREFIX}{}", dream_hash16(b"dream:", &norm))
}

fn record_dismissed_tag(
    raw: &str,
    suppressed_ids: &mut BTreeSet<String>,
    dismissed_raw_fps: &mut BTreeSet<String>,
) {
    if let Some(rest) = raw.trim().to_ascii_lowercase().strip_prefix(DREAM_DISMISSED_TAG_PREFIX) {
        let norm = normalize_dream_fingerprint(rest);
        if !norm.is_empty() {
            if norm.len() == 16 && norm.bytes().all(|b| b.is_ascii_hexdigit()) {
                suppressed_ids.insert(format!("{DREAM_LESSON_ID_PREFIX}{norm}"));
            }
            suppressed_ids.insert(dream_lesson_node_id(&norm));
            dismissed_raw_fps.insert(norm);
        }
    }
}

fn dream_fp_tag(fp: &str) -> String {
    let norm = normalize_dream_fingerprint(fp);
    if norm.len() <= 40 {
        format!("{DREAM_FP_TAG_PREFIX}{norm}")
    } else {
        format!("{DREAM_FP_TAG_PREFIX}{}", dream_hash16(b"fp:", &norm))
    }
}

fn format_evidence_tag(session_id: &str) -> Option<String> {
    let norm = normalize_dream_fingerprint(session_id);
    if norm.is_empty() {
        return None;
    }
    let val = if norm.len() <= 64 {
        norm
    } else {
        format!("s_{}", dream_hash16(b"session:", &norm))
    };
    let tag = format!("{EVIDENCE_TAG_PREFIX}{val}");
    normalize_tags(&[tag]).ok().and_then(|v| v.into_iter().next())
}

fn format_applies_when_tag(raw: &str) -> Option<String> {
    let clean = sanitize_tag_value(raw);
    if clean.is_empty() {
        return None;
    }
    let clipped = clip_chars(&clean, 48);
    let tag = format!("{APPLIES_WHEN_TAG_PREFIX}{clipped}");
    normalize_tags(&[tag]).ok().and_then(|v| v.into_iter().next())
}

fn is_disallowed_obs_tag(low: &str) -> bool {
    matches!(
        low,
        "artifact"
            | "artifact_version"
            | "human"
            | "store"
            | "tool"
            | "disabled"
            | "pinned"
            | "permanent"
            | "superseded"
    ) || low.starts_with("kind:")
        || low.starts_with("scope:")
        || low.starts_with("role:")
        || low.starts_with("approval:")
        || low.starts_with("risk:")
        || low.starts_with("door:")
        || low.starts_with("tier:")
        || low.starts_with("override:")
        || low.starts_with("cap:")
        || low.starts_with("policy:")
        || low.starts_with("elevation:")
        || low.starts_with("provenance:")
        || low.starts_with("visibility:")
        || low.starts_with("kb:")
        || low.starts_with("dream:")
        || low.starts_with("evidence:")
        || low.starts_with("applies_when:")
        || low.starts_with("status:")
}

fn sanitize_observation_tags(tags: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in tags {
        let low = raw.trim().to_ascii_lowercase();
        if low.is_empty() || low.len() > 128 || is_disallowed_obs_tag(&low) {
            continue;
        }
        if let Ok(mut norm) = normalize_tags(&[low]) {
            if let Some(clean) = norm.pop() {
                if !is_disallowed_obs_tag(&clean) {
                    out.insert(clean);
                }
            }
        }
    }
    out
}

/// Deterministic Store Knowledge ID (`kn-dream-<16hex>`) for a consolidated lesson fingerprint.
pub fn dream_lesson_node_id(fingerprint: &str) -> String {
    let norm = normalize_dream_fingerprint(fingerprint);
    format!("{DREAM_LESSON_ID_PREFIX}{}", dream_hash16(b"dream:", &norm))
}

/// Deterministic SHA-256 digest of a [`DreamConsolidateReq`] for idempotent scheduling watermarks.
pub fn dream_observations_digest(req: &DreamConsolidateReq) -> String {
    let mut lines: BTreeSet<String> = BTreeSet::new();
    for obs in &req.observations {
        let kind = match obs.kind.unwrap_or(DreamObservationKind::TapeFriction) {
            DreamObservationKind::TapeFriction => "tape",
            DreamObservationKind::ResolvedDefect => "defect",
            DreamObservationKind::DismissedProposal => "dismissed",
        };
        let fp = normalize_dream_fingerprint(&obs.fingerprint);
        let sess = normalize_dream_fingerprint(&obs.session_id);
        let aw = obs.applies_when.as_deref().map(sanitize_tag_value).unwrap_or_default();
        let ref_id = obs.ref_id.as_deref().unwrap_or("").trim();
        let mut tags: Vec<String> = obs
            .tags
            .iter()
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        tags.sort();
        tags.dedup();
        lines.insert(format!(
            "{kind}|{fp}|{sess}|{}|{}|{aw}|{ref_id}|{}",
            obs.title.trim(),
            obs.summary.trim(),
            tags.join(",")
        ));
    }
    let mut hasher = Sha256::new();
    hasher.update(format!(
        "min={};max={};rebuild={};",
        req.min_evidence_sessions.unwrap_or(MIN_LESSON_EVIDENCE_SESSIONS),
        req.max_index_bytes.unwrap_or(KB_INDEX_MAX_BYTES),
        req.rebuild_index.unwrap_or(true)
    ).as_bytes());
    for line in lines {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

/// Pure, Store-scope Dream consolidation planner used by `SpareQuota` (`StoreAfterCommit`) so
/// background `cron.tick` consolidation executes the exact same `>=2`-session generalization gate,
/// dismissal suppression, and `<= 2 KiB` `kb:index` builder without direct SQLite access.
pub fn plan_dream_consolidation(
    existing_nodes: &[Node],
    now_ms: i64,
    owner: &str,
    req: &DreamConsolidateReq,
) -> Result<(Vec<Precondition>, Vec<CommitOp>, DreamConsolidateReport), String> {
    let min_sessions = req
        .min_evidence_sessions
        .unwrap_or(MIN_LESSON_EVIDENCE_SESSIONS)
        .max(MIN_LESSON_EVIDENCE_SESSIONS);
    let mut by_id: BTreeMap<String, &Node> = BTreeMap::new();
    let mut suppressed_ids: BTreeSet<String> = BTreeSet::new();
    let mut dismissed_raw_fps: BTreeSet<String> = BTreeSet::new();

    for node in existing_nodes {
        if node.deleted || !node.has_tag(ARTIFACT_NODE_KIND) {
            continue;
        }
        by_id.insert(node.id.clone(), node);
        let body_tags = extract_body_tags(node);
        let is_superseded = node.has_tag("kb:superseded") || body_tags.iter().any(|t| t == "kb:superseded");
        if node.id.starts_with(DREAM_LESSON_ID_PREFIX) && is_superseded {
            suppressed_ids.insert(node.id.clone());
        }
        for raw in node.tags.iter().chain(body_tags.iter()) {
            record_dismissed_tag(raw, &mut suppressed_ids, &mut dismissed_raw_fps);
        }
    }

    let (dismissed_meta, grouped) = group_dream_observations(&req.observations);
    for (fp, meta) in &dismissed_meta {
        let id = dream_lesson_node_id(fp);
        suppressed_ids.insert(id);
        dismissed_raw_fps.insert(fp.clone());
        let _ = meta;
    }

    let mut pre = Vec::new();
    let mut ops = Vec::new();
    let mut report = DreamConsolidateReport::default();
    let mut virtual_docs: BTreeMap<String, IndexedKnowledge> = by_id
        .values()
        .map(|n| (n.id.clone(), IndexedKnowledge::from_parts(n, String::new())))
        .collect();

    for (fp, meta) in &dismissed_meta {
        let id = dream_lesson_node_id(fp);
        let dismissed_tag = dream_dismissed_tag(fp);
        if let Some(node) = by_id.get(&id).copied() {
            if is_node_owner_only(node) {
                continue;
            }
            let existing_tags = extract_body_tags(node);
            let already_superseded = (node.has_tag("kb:superseded")
                || existing_tags.iter().any(|t| t == "kb:superseded"))
                && (node.has_tag(&dismissed_tag)
                    || existing_tags.iter().any(|t| t == &dismissed_tag));
            if already_superseded {
                continue;
            }
            let mut next_tags: BTreeSet<String> = existing_tags.into_iter().collect();
            next_tags.remove("kb:lessons");
            next_tags.insert(dream_fp_tag(fp));
            next_tags.insert(KB_CANDIDATE_TAG.to_string());
            next_tags.insert("kb:superseded".to_string());
            next_tags.insert(dismissed_tag);
            let next_tag_vec: Vec<String> = next_tags.into_iter().collect();
            let cur_ver = node.body.get("artifact_version").and_then(Value::as_u64).unwrap_or(1);
            let title = node.body.get("title").and_then(Value::as_str).unwrap_or(&id).to_string();
            let summary = node.body.get("summary").and_then(Value::as_str).unwrap_or("").to_string();
            let body_text = format!(
                "# {title}\n\n{summary}\n\n- **Status:** Superseded (dismissed `{fp}`)\n"
            );
            let mut out = DreamPlanOut {
                pre: &mut pre,
                ops: &mut ops,
                virtual_docs: &mut virtual_docs,
            };
            push_planned_artifact_update(
                node,
                cur_ver,
                PlannedArtifactSpec {
                    owner,
                    now_ms,
                    title: &title,
                    summary: &summary,
                    body_text: &body_text,
                    tags: &next_tag_vec,
                    links: None,
                },
                &mut out,
            )?;
            report.suppressed_dismissed += 1;
            report.affected_ids.push(id);
        } else {
            let title = if meta.title.is_empty() {
                format!("Dismissed dream proposal ({})", clip_chars(fp, 32))
            } else {
                meta.title.clone()
            };
            let summary = clip_chars(
                if meta.summary.is_empty() { &title } else { &meta.summary },
                MAX_SUMMARY_CHARS,
            );
            let body_text = format!(
                "# {title}\n\n{summary}\n\n- **Status:** Superseded (dismissed `{fp}`)\n"
            );
            let tomb_tags = vec![
                dream_fp_tag(fp),
                KB_CANDIDATE_TAG.to_string(),
                "kb:superseded".to_string(),
                dismissed_tag,
            ];
            let mut out = DreamPlanOut {
                pre: &mut pre,
                ops: &mut ops,
                virtual_docs: &mut virtual_docs,
            };
            push_planned_artifact_create(
                &id,
                PlannedArtifactSpec {
                    owner,
                    now_ms,
                    title: &title,
                    summary: &summary,
                    body_text: &body_text,
                    tags: &tomb_tags,
                    links: None,
                },
                &mut out,
            )?;
            report.suppressed_dismissed += 1;
            report.affected_ids.push(id);
        }
    }

    for (fp, group) in grouped {
        let id = dream_lesson_node_id(&fp);
        if dismissed_raw_fps.contains(&fp) || suppressed_ids.contains(&id) {
            report.suppressed_dismissed += 1;
            continue;
        }
        if group.sessions.is_empty() {
            continue;
        }
        let existing = by_id.get(&id).copied();
        if existing.is_some_and(is_node_owner_only) {
            continue;
        }
        let existing_body_tags = existing.map(extract_body_tags).unwrap_or_default();
        let existing_title = existing
            .and_then(|n| n.body.get("title").and_then(Value::as_str))
            .unwrap_or("");
        let existing_summary = existing
            .and_then(|n| n.body.get("summary").and_then(Value::as_str))
            .unwrap_or("");
        let merged = merge_dream_lesson_state(
            &fp,
            &group,
            &existing_body_tags,
            existing_title,
            existing_summary,
            min_sessions,
        );

        if let Some(cur_node) = existing {
            let cur_tags: BTreeSet<String> = existing_body_tags.into_iter().collect();
            let mut links = serde_json::from_value::<KnowledgeLinks>(
                cur_node.body.get("links").cloned().unwrap_or_else(|| json!({})),
            )
            .unwrap_or_default();
            let mut links_changed = false;
            for tr in &group.task_refs {
                if !links.tasks.contains(tr) {
                    links.tasks.push(tr.clone());
                    links_changed = true;
                }
            }
            if cur_tags == merged.tags
                && existing_summary == merged.summary
                && existing_title == merged.title
                && !links_changed
            {
                continue;
            }
            let cur_ver =
                cur_node.body.get("artifact_version").and_then(Value::as_u64).unwrap_or(1);
            let mut out = DreamPlanOut {
                pre: &mut pre,
                ops: &mut ops,
                virtual_docs: &mut virtual_docs,
            };
            push_planned_artifact_update(
                cur_node,
                cur_ver,
                PlannedArtifactSpec {
                    owner,
                    now_ms,
                    title: &merged.title,
                    summary: &merged.summary,
                    body_text: &merged.body_text,
                    tags: &merged.tag_vec,
                    links: Some(links),
                },
                &mut out,
            )?;
            if merged.ready_to_promote && !merged.was_lessons {
                report.lessons_promoted += 1;
            } else {
                report.candidates_updated += 1;
            }
            report.affected_ids.push(id);
        } else {
            let links = KnowledgeLinks {
                tasks: group.task_refs.into_iter().collect(),
                ..Default::default()
            };
            let mut out = DreamPlanOut {
                pre: &mut pre,
                ops: &mut ops,
                virtual_docs: &mut virtual_docs,
            };
            push_planned_artifact_create(
                &id,
                PlannedArtifactSpec {
                    owner,
                    now_ms,
                    title: &merged.title,
                    summary: &merged.summary,
                    body_text: &merged.body_text,
                    tags: &merged.tag_vec,
                    links: Some(links),
                },
                &mut out,
            )?;
            if merged.ready_to_promote {
                report.lessons_promoted += 1;
            } else {
                report.candidates_created += 1;
            }
            report.affected_ids.push(id);
        }
    }

    if req.rebuild_index.unwrap_or(true) {
        let max_body_bytes = req
            .max_index_bytes
            .unwrap_or(KB_INDEX_MAX_BYTES.saturating_sub(KB_INDEX_FENCE_OVERHEAD_BYTES))
            .min(KB_INDEX_MAX_BYTES);
        let docs: Vec<IndexedKnowledge> = virtual_docs.into_values().collect();
        let doc_refs: Vec<&IndexedKnowledge> = docs.iter().collect();
        let index_md = render_kb_index_markdown(&doc_refs, max_body_bytes);
        report.index_bytes = index_md.len();
        report.index_id = Some(KB_INDEX_NODE_ID.to_string());
        let index_sha = short_sha256_hex(index_md.as_bytes());
        let index_summary = format!(
            "Compact KB index ({} bytes; <= {KB_INDEX_MAX_BYTES} B; sha256:{index_sha})",
            index_md.len()
        );
        let existing_idx = by_id.get(KB_INDEX_NODE_ID).copied();
        if let Some(cur_node) = existing_idx {
            let cur_summary = cur_node.body.get("summary").and_then(Value::as_str).unwrap_or("");
            if cur_summary != index_summary {
                let cur_ver =
                    cur_node.body.get("artifact_version").and_then(Value::as_u64).unwrap_or(1);
                let mut tmp_virtual = BTreeMap::new();
                let mut out = DreamPlanOut {
                    pre: &mut pre,
                    ops: &mut ops,
                    virtual_docs: &mut tmp_virtual,
                };
                push_planned_artifact_update(
                    cur_node,
                    cur_ver,
                    PlannedArtifactSpec {
                        owner,
                        now_ms,
                        title: "Board Knowledge Index",
                        summary: &index_summary,
                        body_text: &index_md,
                        tags: &["kb:index".to_string()],
                        links: None,
                    },
                    &mut out,
                )?;
                report.affected_ids.push(KB_INDEX_NODE_ID.to_string());
            }
        } else if !index_md.is_empty() {
            let mut tmp_virtual = BTreeMap::new();
            let mut out = DreamPlanOut {
                pre: &mut pre,
                ops: &mut ops,
                virtual_docs: &mut tmp_virtual,
            };
            push_planned_artifact_create(
                KB_INDEX_NODE_ID,
                PlannedArtifactSpec {
                    owner,
                    now_ms,
                    title: "Board Knowledge Index",
                    summary: &index_summary,
                    body_text: &index_md,
                    tags: &["kb:index".to_string()],
                    links: None,
                },
                &mut out,
            )?;
            report.affected_ids.push(KB_INDEX_NODE_ID.to_string());
        }
    }

    Ok((pre, ops, report))
}

fn short_sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex::encode(h.finalize())[..8].to_string()
}

struct PlannedArtifactSpec<'a> {
    owner: &'a str,
    now_ms: i64,
    title: &'a str,
    summary: &'a str,
    body_text: &'a str,
    tags: &'a [String],
    links: Option<KnowledgeLinks>,
}

struct DreamPlanOut<'a> {
    pre: &'a mut Vec<Precondition>,
    ops: &'a mut Vec<CommitOp>,
    virtual_docs: &'a mut BTreeMap<String, IndexedKnowledge>,
}

fn push_planned_artifact_create(
    id: &str,
    spec: PlannedArtifactSpec<'_>,
    out: &mut DreamPlanOut<'_>,
) -> Result<(), String> {
    let PlannedArtifactSpec {
        owner,
        now_ms,
        title,
        summary,
        body_text,
        tags,
        links,
    } = spec;
    let links = links.unwrap_or_default();
    let pre = &mut out.pre;
    let ops = &mut out.ops;
    let virtual_docs = &mut out.virtual_docs;
    let mut raw_tags = vec![ARTIFACT_NODE_KIND.into(), "kind:doc".into(), "scope:board".into()];
    raw_tags.extend(tags.iter().cloned());
    let node_tags = normalize_tags(&raw_tags)?;
    let expires_at_ms = effective_expires_at_ms_for_parts(
        StoredExpiry::Absent,
        "doc",
        false,
        now_ms,
        tags.iter().map(String::as_str),
    );
    let rev_meta = vec![json!({
        "version": 1,
        "title": title,
        "summary": summary,
        "format": "markdown",
        "author": owner,
        "created_ms": now_ms,
        "updated_ms": now_ms,
        "body_len": body_text.len(),
    })];
    let links_val = serde_json::to_value(&links).unwrap_or_else(|_| json!({}));
    let header_body = json!({
        "artifact_kind": "doc",
        "format": "markdown",
        "scope": "board",
        "title": title,
        "summary": summary,
        "artifact_version": 1,
        "author": owner,
        "tags": tags,
        "links": links_val,
        "blob_id": Value::Null,
        "user_facing": false,
        "created_ms": now_ms,
        "updated_ms": now_ms,
        "expires_at_ms": expires_at_ms,
        "versions_meta": rev_meta,
    });
    pre.push(Precondition::NodeVersion { id: id.to_string(), expected: 0 });
    let header_node = Node {
        id: id.to_string(),
        tags: node_tags.clone(),
        owner: owner.to_string(),
        version: 1,
        updated_at: now_ms,
        deleted: false,
        body: header_body.clone(),
    };
    ops.push(CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: node_tags,
        owner: owner.to_string(),
        body: header_body,
    });
    let rev_id = KnowledgeId::parse(id)?.rev_node_id(1);
    ops.push(CommitOp::PutNode {
        id: Some(rev_id),
        tags: vec![ARTIFACT_VERSION_NODE_KIND.into(), format!("parent:{id}")],
        owner: owner.to_string(),
        body: json!({
            "artifact_id": id,
            "parent_id": id,
            "version": 1,
            "title": title,
            "summary": summary,
            "format": "markdown",
            "body": body_text,
            "blob_id": Value::Null,
            "author": owner,
            "created_ms": now_ms,
            "updated_ms": now_ms,
        }),
    });
    virtual_docs.insert(
        id.to_string(),
        IndexedKnowledge::from_parts(&header_node, body_text.to_string()),
    );
    Ok(())
}

fn push_planned_artifact_update(
    cur_node: &Node,
    cur_ver: u64,
    spec: PlannedArtifactSpec<'_>,
    out: &mut DreamPlanOut<'_>,
) -> Result<(), String> {
    let PlannedArtifactSpec {
        owner,
        now_ms,
        title,
        summary,
        body_text,
        tags,
        links: links_override,
    } = spec;
    let pre = &mut out.pre;
    let ops = &mut out.ops;
    let virtual_docs = &mut out.virtual_docs;
    let next_ver = cur_ver.saturating_add(1);
    let mut raw_tags = vec![ARTIFACT_NODE_KIND.into(), "kind:doc".into(), "scope:board".into()];
    raw_tags.extend(tags.iter().cloned());
    let node_tags = normalize_tags(&raw_tags)?;
    let created_ms = cur_node.body.get("created_ms").and_then(Value::as_i64).unwrap_or(now_ms);
    let expires_at_ms = effective_expires_at_ms_for_parts(
        StoredExpiry::from_body(&cur_node.body),
        "doc",
        false,
        now_ms,
        tags.iter().map(String::as_str),
    );
    let mut rev_meta: Vec<Value> = cur_node
        .body
        .get("versions_meta")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    rev_meta.push(json!({
        "version": next_ver,
        "title": title,
        "summary": summary,
        "format": "markdown",
        "author": owner,
        "created_ms": now_ms,
        "updated_ms": now_ms,
        "body_len": body_text.len(),
    }));
    if rev_meta.len() > MAX_REVISIONS {
        let drop_n = rev_meta.len() - MAX_REVISIONS;
        rev_meta.drain(0..drop_n);
    }
    let links_val = match links_override {
        Some(l) => serde_json::to_value(&l).unwrap_or_else(|_| json!({})),
        None => cur_node.body.get("links").cloned().unwrap_or_else(|| json!({})),
    };
    let header_body = json!({
        "artifact_kind": "doc",
        "format": "markdown",
        "scope": "board",
        "title": title,
        "summary": summary,
        "artifact_version": next_ver,
        "author": owner,
        "tags": tags,
        "links": links_val,
        "blob_id": Value::Null,
        "user_facing": false,
        "created_ms": created_ms,
        "updated_ms": now_ms,
        "expires_at_ms": expires_at_ms,
        "versions_meta": rev_meta,
    });
    pre.push(Precondition::NodeVersion {
        id: cur_node.id.clone(),
        expected: cur_node.version,
    });
    let header_node = Node {
        id: cur_node.id.clone(),
        tags: node_tags.clone(),
        owner: cur_node.owner.clone(),
        version: cur_node.version + 1,
        updated_at: now_ms,
        deleted: false,
        body: header_body.clone(),
    };
    ops.push(CommitOp::PutNode {
        id: Some(cur_node.id.clone()),
        tags: node_tags,
        owner: cur_node.owner.clone(),
        body: header_body,
    });
    let rev_id = KnowledgeId::parse(&cur_node.id)?.rev_node_id(next_ver);
    ops.push(CommitOp::PutNode {
        id: Some(rev_id),
        tags: vec![
            ARTIFACT_VERSION_NODE_KIND.into(),
            format!("parent:{}", cur_node.id),
        ],
        owner: owner.to_string(),
        body: json!({
            "artifact_id": cur_node.id,
            "parent_id": cur_node.id,
            "version": next_ver,
            "title": title,
            "summary": summary,
            "format": "markdown",
            "body": body_text,
            "blob_id": Value::Null,
            "author": owner,
            "created_ms": now_ms,
            "updated_ms": now_ms,
        }),
    });
    virtual_docs.insert(
        cur_node.id.clone(),
        IndexedKnowledge::from_parts(&header_node, body_text.to_string()),
    );
    Ok(())
}

#[derive(Default)]
struct GroupedObservation {
    title: String,
    summaries: BTreeSet<String>,
    sessions: BTreeSet<String>,
    applies_when: BTreeSet<String>,
    topic_tags: BTreeSet<String>,
    task_refs: BTreeSet<String>,
}

#[derive(Default)]
struct DismissedMeta {
    title: String,
    summary: String,
}

fn group_dream_observations(
    observations: &[DreamObservation],
) -> (BTreeMap<String, DismissedMeta>, BTreeMap<String, GroupedObservation>) {
    let mut dismissed: BTreeMap<String, DismissedMeta> = BTreeMap::new();
    let mut grouped: BTreeMap<String, GroupedObservation> = BTreeMap::new();
    for obs in observations {
        let fp = normalize_dream_fingerprint(&obs.fingerprint);
        if fp.is_empty() {
            continue;
        }
        let kind = obs.kind.unwrap_or(DreamObservationKind::TapeFriction);
        if kind == DreamObservationKind::DismissedProposal {
            let meta = dismissed.entry(fp).or_default();
            if meta.title.is_empty() && !obs.title.trim().is_empty() {
                meta.title = clip_chars(obs.title.trim(), MAX_TITLE_CHARS);
            }
            if meta.summary.is_empty() && !obs.summary.trim().is_empty() {
                meta.summary = clip_chars(obs.summary.trim(), MAX_SUMMARY_CHARS);
            }
            continue;
        }
        let session = normalize_dream_fingerprint(&obs.session_id);
        let entry = grouped.entry(fp).or_default();
        if entry.title.is_empty() && !obs.title.trim().is_empty() {
            entry.title = clip_chars(obs.title.trim(), MAX_TITLE_CHARS);
        }
        if !obs.summary.trim().is_empty() {
            entry.summaries.insert(obs.summary.trim().to_string());
        }
        if !session.is_empty() {
            entry.sessions.insert(session);
        }
        if let Some(ref aw) = obs.applies_when {
            if let Some(tag) = format_applies_when_tag(aw) {
                if let Some(val) = tag.strip_prefix(APPLIES_WHEN_TAG_PREFIX) {
                    entry.applies_when.insert(val.to_string());
                }
            }
        }
        entry.topic_tags.extend(sanitize_observation_tags(&obs.tags));
        if let Some(ref r) = obs.ref_id {
            let rt = r.trim();
            if !rt.is_empty() {
                entry.task_refs.insert(rt.to_string());
            }
        }
    }
    (dismissed, grouped)
}

struct MergedDreamLesson {
    tags: BTreeSet<String>,
    tag_vec: Vec<String>,
    title: String,
    summary: String,
    body_text: String,
    was_lessons: bool,
    ready_to_promote: bool,
}

fn merge_dream_lesson_state(
    fp: &str,
    group: &GroupedObservation,
    existing_body_tags: &[String],
    existing_title: &str,
    existing_summary: &str,
    min_sessions: usize,
) -> MergedDreamLesson {
    let mut merged_tags: BTreeSet<String> = existing_body_tags.iter().cloned().collect();
    let was_lessons = merged_tags.contains("kb:lessons");
    merged_tags.insert(dream_fp_tag(fp));
    for s in &group.sessions {
        if let Some(tag) = format_evidence_tag(s) {
            merged_tags.insert(tag);
        }
    }
    for aw in &group.applies_when {
        if let Some(tag) = format_applies_when_tag(aw) {
            merged_tags.insert(tag);
        }
    }
    for t in &group.topic_tags {
        merged_tags.insert(t.clone());
    }

    let tag_vec_pre: Vec<String> = merged_tags.iter().cloned().collect();
    let evidence_count =
        crate::memory::independent_evidence_ids(tag_vec_pre.iter().map(String::as_str)).len();
    // Owner approval override is ONLY honored if already present on the existing Store record (never
    // from untrusted observation tags).
    let owner_approved =
        crate::memory::has_owner_approved_tag(existing_body_tags.iter().map(String::as_str));
    let ready_to_promote = owner_approved
        || (evidence_count >= min_sessions
            && has_generalized_lesson_evidence(tag_vec_pre.iter().map(String::as_str)));

    if ready_to_promote {
        merged_tags.remove(KB_CANDIDATE_TAG);
        merged_tags.insert("kb:lessons".to_string());
    } else {
        merged_tags.remove("kb:lessons");
        merged_tags.insert(KB_CANDIDATE_TAG.to_string());
    }

    let title = if !group.title.is_empty() {
        group.title.clone()
    } else if !existing_title.trim().is_empty() {
        clip_chars(existing_title.trim(), MAX_TITLE_CHARS)
    } else {
        format!("Dream lesson ({})", clip_chars(fp, 32))
    };

    // Preserve prior non-trivial summary clauses across incremental merges when new observations
    // arrive from additional sessions without repeating earlier phrasing.
    let mut summary_clauses: BTreeSet<String> = BTreeSet::new();
    let trimmed_existing_summary = existing_summary.trim();
    if !trimmed_existing_summary.is_empty() && trimmed_existing_summary != existing_title.trim() {
        for part in trimmed_existing_summary.split("; ") {
            let clean = part.trim();
            if !clean.is_empty() {
                summary_clauses.insert(clean.to_string());
            }
        }
    }
    for s in &group.summaries {
        let clean = s.trim();
        if !clean.is_empty() {
            summary_clauses.insert(clean.to_string());
        }
    }
    let summary_raw = summary_clauses.into_iter().collect::<Vec<_>>().join("; ");
    let summary = clip_chars(
        if summary_raw.is_empty() { &title } else { &summary_raw },
        MAX_SUMMARY_CHARS,
    );
    let body_text = format_dream_lesson_body(&title, &summary, group, &merged_tags);
    let tag_vec: Vec<String> = merged_tags.iter().cloned().collect();
    MergedDreamLesson {
        tags: merged_tags,
        tag_vec,
        title,
        summary,
        body_text,
        was_lessons,
        ready_to_promote,
    }
}

impl KnowledgeEngine {
    /// Consolidates distilled observations from `Tape` sessions, resolved review defects, and
    /// dismissed proposals into deduplicated `kb:candidate` / generalized `kb:lessons` records and
    /// maintains a `<= 2 KiB` deterministic `kb:index` pointer/summary document (`kn-kb-index`).
    pub fn consolidate_dream(
        &self,
        req: DreamConsolidateReq,
    ) -> Result<DreamConsolidateReport, String> {
        let min_sessions = req
            .min_evidence_sessions
            .unwrap_or(MIN_LESSON_EVIDENCE_SESSIONS)
            .max(MIN_LESSON_EVIDENCE_SESSIONS);
        let mut suppressed_ids: BTreeSet<String> = BTreeSet::new();
        let mut dismissed_raw_fps: BTreeSet<String> = BTreeSet::new();

        // Discover previously suppressed dismissed fingerprints/tombstones stored on knowledge nodes.
        {
            let mut idx = lock_or_recover(&self.index);
            idx.ensure_synced(self.store())?;
            for doc in idx.docs() {
                let is_superseded = doc.node_tags.iter().any(|t| t == "kb:superseded")
                    || doc.tags.iter().any(|t| t == "kb:superseded");
                if doc.id.starts_with(DREAM_LESSON_ID_PREFIX) && is_superseded {
                    suppressed_ids.insert(doc.id.clone());
                }
                for raw in doc.node_tags.iter().chain(doc.tags.iter()) {
                    record_dismissed_tag(raw, &mut suppressed_ids, &mut dismissed_raw_fps);
                }
            }
        }

        let (dismissed_meta, grouped) = group_dream_observations(&req.observations);
        for fp in dismissed_meta.keys() {
            suppressed_ids.insert(dream_lesson_node_id(fp));
            dismissed_raw_fps.insert(fp.clone());
        }

        let mut report = DreamConsolidateReport::default();

        // Suppress any existing candidate (or create a persistent tombstone) when dismissed.
        for (fp, meta) in &dismissed_meta {
            let id = dream_lesson_node_id(fp);
            let dismissed_tag = dream_dismissed_tag(fp);
            if let Some(node) = self
                .store()
                .node_get(&id)?
                .filter(|n| !n.deleted && n.has_tag(ARTIFACT_NODE_KIND))
            {
                if is_node_owner_only(&node) {
                    continue;
                }
                {
                    let existing_tags = extract_body_tags(&node);
                    let already_superseded = (node.has_tag("kb:superseded")
                        || existing_tags.iter().any(|t| t == "kb:superseded"))
                        && (node.has_tag(&dismissed_tag)
                            || existing_tags.iter().any(|t| t == &dismissed_tag));
                    if !already_superseded {
                        let mut next_tags: BTreeSet<String> = existing_tags.into_iter().collect();
                        next_tags.remove("kb:lessons");
                        next_tags.insert(dream_fp_tag(fp));
                        next_tags.insert(KB_CANDIDATE_TAG.to_string());
                        next_tags.insert("kb:superseded".to_string());
                        next_tags.insert(dismissed_tag);
                        let ver = node
                            .body
                            .get("artifact_version")
                            .and_then(Value::as_u64)
                            .unwrap_or(1);
                        self.update(UpdateKnowledgeReq {
                            id: id.clone(),
                            expected_version: Some(ver),
                            tags: Some(next_tags.into_iter().collect()),
                            ..Default::default()
                        })?;
                        report.suppressed_dismissed += 1;
                        report.affected_ids.push(id);
                    }
                }
            } else {
                let title = if meta.title.is_empty() {
                    format!("Dismissed dream proposal ({})", clip_chars(fp, 32))
                } else {
                    meta.title.clone()
                };
                let summary = clip_chars(
                    if meta.summary.is_empty() { &title } else { &meta.summary },
                    MAX_SUMMARY_CHARS,
                );
                let body_text = format!(
                    "# {title}\n\n{summary}\n\n- **Status:** Superseded (dismissed `{fp}`)\n"
                );
                self.create(CreateKnowledgeReq {
                    id: Some(id.clone()),
                    kind: Some("doc".into()),
                    title,
                    summary: Some(summary),
                    body: Some(Value::String(body_text)),
                    scope: Some("board".into()),
                    tags: vec![
                        dream_fp_tag(fp),
                        KB_CANDIDATE_TAG.to_string(),
                        "kb:superseded".to_string(),
                        dismissed_tag,
                    ],
                    user_facing: Some(false),
                    ..Default::default()
                })?;
                report.suppressed_dismissed += 1;
                report.affected_ids.push(id);
            }
        }

        // Create or merge grouped candidates/lessons.
        for (fp, group) in grouped {
            let id = dream_lesson_node_id(&fp);
            if dismissed_raw_fps.contains(&fp) || suppressed_ids.contains(&id) {
                report.suppressed_dismissed += 1;
                continue;
            }
            if group.sessions.is_empty() {
                continue;
            }
            let existing = self
                .store()
                .node_get(&id)?
                .filter(|n| !n.deleted && n.has_tag(ARTIFACT_NODE_KIND));
            if existing.as_ref().is_some_and(|n| {
                n.has_tag("kb:superseded")
                    || extract_body_tags(n).iter().any(|t| t == "kb:superseded")
            }) {
                report.suppressed_dismissed += 1;
                continue;
            }

            let existing_body_tags = existing.as_ref().map(extract_body_tags).unwrap_or_default();
            let existing_title = existing
                .as_ref()
                .and_then(|n| n.body.get("title").and_then(Value::as_str))
                .unwrap_or("");
            let existing_summary = existing
                .as_ref()
                .and_then(|n| n.body.get("summary").and_then(Value::as_str))
                .unwrap_or("");
            let merged = merge_dream_lesson_state(
                &fp,
                &group,
                &existing_body_tags,
                existing_title,
                existing_summary,
                min_sessions,
            );

            if let Some(ref cur_node) = existing {
                let cur_tags: BTreeSet<String> = existing_body_tags.into_iter().collect();
                let cur_ver = cur_node
                    .body
                    .get("artifact_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                let cur_body = self
                    .read(ReadKnowledgeReq {
                        id: id.clone(),
                        version: Some(cur_ver),
                        offset_chars: Some(0),
                        max_chars: Some(64_000),
                    })
                    .map(|r| r.body)
                    .unwrap_or_default();
                let mut links = serde_json::from_value::<KnowledgeLinks>(
                    cur_node.body.get("links").cloned().unwrap_or_else(|| json!({})),
                )
                .unwrap_or_default();
                let mut links_changed = false;
                for tr in &group.task_refs {
                    if !links.tasks.contains(tr) {
                        links.tasks.push(tr.clone());
                        links_changed = true;
                    }
                }
                if cur_tags == merged.tags
                    && existing_summary == merged.summary
                    && existing_title == merged.title
                    && cur_body == merged.body_text
                    && !links_changed
                {
                    continue;
                }
                self.update(UpdateKnowledgeReq {
                    id: id.clone(),
                    expected_version: Some(cur_ver),
                    title: Some(merged.title),
                    summary: Some(merged.summary),
                    body: Some(Value::String(merged.body_text)),
                    tags: Some(merged.tag_vec),
                    links: Some(links),
                    ..Default::default()
                })?;
                if merged.ready_to_promote && !merged.was_lessons {
                    report.lessons_promoted += 1;
                } else {
                    report.candidates_updated += 1;
                }
                report.affected_ids.push(id);
            } else {
                let links = KnowledgeLinks {
                    tasks: group.task_refs.into_iter().collect(),
                    ..Default::default()
                };
                self.create(CreateKnowledgeReq {
                    id: Some(id.clone()),
                    kind: Some("doc".into()),
                    title: merged.title,
                    summary: Some(merged.summary),
                    body: Some(Value::String(merged.body_text)),
                    scope: Some("board".into()),
                    tags: merged.tag_vec,
                    links: Some(links),
                    user_facing: Some(false),
                    ..Default::default()
                })?;
                if merged.ready_to_promote {
                    report.lessons_promoted += 1;
                } else {
                    report.candidates_created += 1;
                }
                report.affected_ids.push(id);
            }
        }

        if req.rebuild_index.unwrap_or(true) {
            let max_body_bytes = req
                .max_index_bytes
                .unwrap_or(KB_INDEX_MAX_BYTES.saturating_sub(KB_INDEX_FENCE_OVERHEAD_BYTES))
                .min(KB_INDEX_MAX_BYTES);
            let index_md = {
                let mut idx = lock_or_recover(&self.index);
                idx.ensure_synced(self.store())?;
                let docs: Vec<_> = idx.docs().collect();
                render_kb_index_markdown(&docs, max_body_bytes)
            };
            report.index_bytes = index_md.len();
            report.index_id = Some(KB_INDEX_NODE_ID.to_string());
            let index_sha = short_sha256_hex(index_md.as_bytes());
            let index_summary = format!(
                "Compact KB index ({} bytes; <= {KB_INDEX_MAX_BYTES} B; sha256:{index_sha})",
                index_md.len()
            );

            let existing_idx = self
                .store()
                .node_get(KB_INDEX_NODE_ID)?
                .filter(|n| !n.deleted && n.has_tag(ARTIFACT_NODE_KIND));
            if let Some(cur_node) = existing_idx {
                let cur_ver = cur_node
                    .body
                    .get("artifact_version")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                let cur_body = self
                    .read(ReadKnowledgeReq {
                        id: KB_INDEX_NODE_ID.to_string(),
                        version: Some(cur_ver),
                        offset_chars: Some(0),
                        max_chars: Some(64_000),
                    })
                    .map(|r| r.body)
                    .unwrap_or_default();
                if cur_body != index_md {
                    self.update(UpdateKnowledgeReq {
                        id: KB_INDEX_NODE_ID.to_string(),
                        expected_version: Some(cur_ver),
                        summary: Some(index_summary),
                        body: Some(Value::String(index_md)),
                        tags: Some(vec!["kb:index".into()]),
                        ..Default::default()
                    })?;
                    report.affected_ids.push(KB_INDEX_NODE_ID.to_string());
                }
            } else if !index_md.is_empty() {
                self.create(CreateKnowledgeReq {
                    id: Some(KB_INDEX_NODE_ID.to_string()),
                    kind: Some("doc".into()),
                    title: "Board Knowledge Index".into(),
                    summary: Some(index_summary),
                    body: Some(Value::String(index_md)),
                    scope: Some("board".into()),
                    tags: vec!["kb:index".into()],
                    user_facing: Some(false),
                    ..Default::default()
                })?;
                report.affected_ids.push(KB_INDEX_NODE_ID.to_string());
            }
        }

        Ok(report)
    }
}

fn format_dream_lesson_body(
    title: &str,
    summary: &str,
    group: &GroupedObservation,
    tags: &BTreeSet<String>,
) -> String {
    let evidence: Vec<&str> = tags
        .iter()
        .filter_map(|t| t.strip_prefix(EVIDENCE_TAG_PREFIX))
        .collect();
    let applies: Vec<&str> = tags
        .iter()
        .filter_map(|t| t.strip_prefix(APPLIES_WHEN_TAG_PREFIX))
        .collect();
    let mut out = format!("# {title}\n\n{summary}\n");
    if !applies.is_empty() {
        out.push_str(&format!("\n- **Applies when:** {}", applies.join(", ")));
    }
    if !evidence.is_empty() {
        out.push_str(&format!("\n- **Evidence sessions ({}):** {}", evidence.len(), evidence.join(", ")));
    }
    if !group.task_refs.is_empty() {
        let refs: Vec<&str> = group.task_refs.iter().map(String::as_str).collect();
        out.push_str(&format!("\n- **Refs:** {}", refs.join(", ")));
    }
    out
}

fn extract_body_tags(node: &impromptu_store::Node) -> Vec<String> {
    node.body
        .get("tags")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn sanitize_tag_value(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_slash = false;
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            out.push(ch);
            prev_slash = false;
        } else if ch == '/' && !out.is_empty() && !prev_slash {
            out.push('/');
            prev_slash = true;
        } else if (ch.is_whitespace() || ch == ':') && !out.ends_with('_') {
            out.push('_');
            prev_slash = false;
        }
    }
    out.trim_matches(|c| matches!(c, '_' | '-' | '.' | '/')).to_string()
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        s.chars().take(max_chars).collect()
    }
}

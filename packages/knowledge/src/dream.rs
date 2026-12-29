//! Offline "Dreaming" memory consolidation engine for [`KnowledgeEngine`].
//!
//! Distills observations from recent `Tape` sessions, resolved review defects, and dismissed
//! proposals into deduplicated `kb:candidate` / generalized `kb:lessons` items and maintains a
//! compact, deterministic `<= 2 KiB` `kb:index` pointer/summary document (`kn-kb-index`).

use crate::index::{
    is_node_owner_only, IndexedKnowledge, ARTIFACT_NODE_KIND, ARTIFACT_VERSION_NODE_KIND,
    VISIBILITY_OWNER_ONLY_TAG,
};
use crate::memory::{
    effective_expires_at_ms_for_parts, has_generalized_lesson_evidence,
    is_privileged_provenance_tag, is_reserved_user_tag, render_kb_index_markdown,
    truncate_utf8_with_ellipsis, StoredExpiry, APPLIES_WHEN_TAG_PREFIX, DREAM_DISMISSED_TAG_PREFIX,
    DREAM_FP_TAG_PREFIX, EVIDENCE_TAG_PREFIX, KB_CANDIDATE_TAG, KB_INDEX_MAX_BYTES,
    MIN_LESSON_EVIDENCE_SESSIONS,
};
use crate::tools::{
    CreateKnowledgeReq, KnowledgeEngine, KnowledgeId, KnowledgeLinks, ReadKnowledgeReq,
    UpdateKnowledgeReq, MAX_REVISIONS, MAX_SUMMARY_CHARS, MAX_TITLE_CHARS,
};
use impromptu_core::agent::{
    validate_compaction_output, CompactionBudget, CompactionDecision, CompactionError,
    CompactionOutput, CompactionProbe, CompactionTrigger, Compactor, NodeSpan, PinnedSlots,
    SpanItem,
};
use impromptu_core::state::{
    normalize_tag, normalize_tags, CommitOp, Node, Precondition, StoreBackendExt, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use impromptu_core::{lock_or_recover, IfcLabel, RecordClass, RefFut, TrustClass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const METHOD_KNOWLEDGE_DREAM_CONSOLIDATE: &str = "knowledge/dream_consolidate";
pub const KB_INDEX_NODE_ID: &str = "kn-kb-index";
pub const DREAM_LESSON_ID_PREFIX: &str = "kn-dream-";
/// Stable [`Compactor::id`] for [`DreamCompactor`].
pub const DREAM_COMPACTOR_ID: &str = "knowledge.dream";
/// Static non-empty lifecycle hooks subscribed by [`DreamCompactor`] (`specs/packages.md` §2.3).
pub const DREAM_COMPACTOR_TRIGGERS: &[CompactionTrigger] =
    &[CompactionTrigger::ScopeClosed, CompactionTrigger::IdleTick];
/// `SpanItem::kind` emitted for consolidated knowledge index summaries (`ac.rosetta`).
pub const DREAM_COMPACTION_KIND: &str = "ac.rosetta";
/// `SpanItem::kind` identifying a serialized [`DreamObservation`] input to [`DreamCompactor`].
pub const DREAM_OBSERVATION_SPAN_KIND: &str = "dream.observation";
/// Tag attached to [`DreamCompactionPayload::tags`] whenever `sources_elided > 0` (`INV-AC-18`).
pub const AC_LINEAGE_PARTIAL_TAG: &str = "ac_lineage:partial";
/// Target byte budget for `ac.rosetta` consolidation outputs (`specs/packages.md` §2.3).
pub const ROSETTA_TARGET_BYTES: u64 = 8_192;
/// Hard serialized byte ceiling for `ac.rosetta` consolidation outputs (`INV-AC-18`).
pub const ROSETTA_HARD_CAP_BYTES: u64 = 12_288;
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
    is_reserved_user_tag(low)
        || low == "superseded"
        || low.starts_with("visibility:")
        || low.starts_with("kb:")
        || low.starts_with("dream:")
        || low.starts_with(APPLIES_WHEN_TAG_PREFIX)
        || low.starts_with("status:")
}

fn collect_existing_system_tags(existing_body_tags: &[String]) -> Vec<String> {
    existing_body_tags
        .iter()
        .filter_map(|t| {
            let low = t.trim().to_ascii_lowercase();
            let clean = normalize_tag(&low).ok()?;
            (clean == low && is_privileged_provenance_tag(&clean)).then_some(clean)
        })
        .collect()
}

fn sanitize_observation_tags(tags: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in tags {
        let low = raw.trim().to_ascii_lowercase();
        if low.is_empty()
            || low.len() > 128
            || is_disallowed_obs_tag(&low)
            || is_disallowed_obs_tag(low.trim_matches('-'))
        {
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
    let (pre, ops, report, _index_md) =
        plan_dream_consolidation_with_index(existing_nodes, now_ms, owner, req)?;
    Ok((pre, ops, report))
}

type DreamPlanWithIndex = (Vec<Precondition>, Vec<CommitOp>, DreamConsolidateReport, Option<String>);

fn plan_dream_consolidation_with_index(
    existing_nodes: &[Node],
    now_ms: i64,
    owner: &str,
    req: &DreamConsolidateReq,
) -> Result<DreamPlanWithIndex, String> {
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
            let system_tags = collect_existing_system_tags(&existing_tags);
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
                    system_tags: &system_tags,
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
                    system_tags: &[],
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
                    system_tags: &merged.system_tags,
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
                    system_tags: &merged.system_tags,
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

    let mut rendered_index = None;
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
                        system_tags: &[],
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
                    system_tags: &[],
                    links: None,
                },
                &mut out,
            )?;
            report.affected_ids.push(KB_INDEX_NODE_ID.to_string());
        }
        rendered_index = Some(index_md);
    }

    Ok((pre, ops, report, rendered_index))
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
    system_tags: &'a [String],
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
        system_tags,
        links,
    } = spec;
    let links = links.unwrap_or_default();
    let pre = &mut out.pre;
    let ops = &mut out.ops;
    let virtual_docs = &mut out.virtual_docs;
    let node_tags = crate::tools::build_dream_node_tags(tags, system_tags)?;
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
        system_tags,
        links: links_override,
    } = spec;
    let pre = &mut out.pre;
    let ops = &mut out.ops;
    let virtual_docs = &mut out.virtual_docs;
    let next_ver = cur_ver.saturating_add(1);
    let node_tags = crate::tools::build_dream_node_tags(tags, system_tags)?;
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
    // Emit `OMITTED_ACTOR` whenever a caller updates a cross-owner live artifact or `kn-kb-index`
    // (including legacy `store`-owned records over `RpcStoreBackend`/`HttpStoreBackend` and
    // `human:*`/foreign-agent records over `BridgeStoreBackend`): both `ops_claim_reserved_store`
    // and the Store bridge anti-spoofing guard pass, while existing live `cur_node.owner` is
    // preserved under the version CAS precondition above.
    let put_owner = if cur_node.owner != owner {
        OMITTED_ACTOR.to_string()
    } else {
        cur_node.owner.clone()
    };
    ops.push(CommitOp::PutNode {
        id: Some(cur_node.id.clone()),
        tags: node_tags,
        owner: put_owner,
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
    system_tags: Vec<String>,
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
    let mut system_tags: BTreeSet<String> =
        collect_existing_system_tags(existing_body_tags).into_iter().collect();
    let mut merged_tags: BTreeSet<String> = existing_body_tags.iter().cloned().collect();
    let was_lessons = merged_tags.contains("kb:lessons");
    merged_tags.insert(dream_fp_tag(fp));
    for s in &group.sessions {
        if let Some(tag) = format_evidence_tag(s) {
            system_tags.insert(tag.clone());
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
        system_tags: system_tags.into_iter().collect(),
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
                        let system_tags = collect_existing_system_tags(&existing_tags);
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
                        self.update_with_system_tags(
                            UpdateKnowledgeReq {
                                id: id.clone(),
                                expected_version: Some(ver),
                                tags: Some(next_tags.into_iter().collect()),
                                ..Default::default()
                            },
                            &system_tags,
                        )?;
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
                        ..Default::default()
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
                self.update_with_system_tags(
                    UpdateKnowledgeReq {
                        id: id.clone(),
                        expected_version: Some(cur_ver),
                        title: Some(merged.title),
                        summary: Some(merged.summary),
                        body: Some(Value::String(merged.body_text)),
                        tags: Some(merged.tag_vec),
                        links: Some(links),
                        ..Default::default()
                    },
                    &merged.system_tags,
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
                self.create_with_system_tags(
                    CreateKnowledgeReq {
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
                    },
                    &merged.system_tags,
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
                        ..Default::default()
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

fn extract_body_tags(node: &Node) -> Vec<String> {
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

/// Typed `ac.rosetta` payload emitted inside [`CompactionOutput::compressed`] by
/// [`DreamCompactor`] (`specs/packages.md` §2.3, `INV-PKG-05`, `INV-AC-05`, `INV-AC-18`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DreamCompactionPayload {
    pub scope_id: String,
    pub epoch: u64,
    pub record_class: RecordClass,
    pub ifc_label: IfcLabel,
    pub tags: Vec<String>,
    pub folded_count: u64,
    pub sources_elided: u64,
    pub candidates_created: usize,
    pub candidates_updated: usize,
    pub lessons_promoted: usize,
    pub suppressed_dismissed: usize,
    pub observations_digest: String,
    pub index_markdown: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// Pure, zero-I/O, deterministic [`Compactor`] consolidating completed scope/thread `artifact`
/// nodes and [`DreamObservation`] items into a budgeted, lineage-preserving `ac.rosetta` index
/// summary on `scope.closed` and `idle.tick` (`specs/packages.md` §2.3, `INV-PKG-05`, `T-PKG-04`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DreamCompactor {
    /// Minimum elapsed idle milliseconds required before firing on `idle.tick`.
    pub min_idle_ms: u64,
    /// Minimum independent evidence sessions required to promote a `kb:lessons` entry
    /// (clamped to `>= MIN_LESSON_EVIDENCE_SESSIONS`).
    pub min_evidence_sessions: usize,
    /// Deterministic owner principal stamped on planned consolidation artifacts.
    pub owner: String,
    /// Maximum IFC compartments permitted on the joined `ac.rosetta` label
    /// (clamped to `<= IfcLabel::MAX_ROSETTA_COMPARTMENTS`).
    pub max_compartments: usize,
}

impl Default for DreamCompactor {
    fn default() -> Self {
        Self {
            min_idle_ms: 0,
            min_evidence_sessions: MIN_LESSON_EVIDENCE_SESSIONS,
            owner: STORE_PRINCIPAL.to_string(),
            max_compartments: IfcLabel::MAX_ROSETTA_COMPARTMENTS,
        }
    }
}

impl DreamCompactor {
    /// Synchronous, zero-I/O compaction entrypoint backing [`Compactor::compact`].
    pub fn compact_span(
        &self,
        span: &NodeSpan,
        pinned: &PinnedSlots,
        budget: &CompactionBudget,
    ) -> Result<CompactionOutput, CompactionError> {
        let cut = compute_compaction_cut(span, pinned, budget.min_kept_tail_items)?;
        let (folded, kept) = span.items.split_at(cut);
        let kept_tail: Vec<String> = kept.iter().map(|item| item.id.clone()).collect();

        if folded.is_empty() {
            let out = CompactionOutput {
                compressed: Vec::new(),
                kept_tail,
                derived_from: Vec::new(),
                sources_elided: 0,
            };
            validate_compaction_output(span, pinned, budget, &out)?;
            return Ok(out);
        }

        let mut seen_ids = BTreeSet::new();
        let mut derived_from = Vec::with_capacity(folded.len().min(budget.max_derived_from));
        for item in folded {
            if derived_from.len() >= budget.max_derived_from {
                break;
            }
            if seen_ids.insert(item.id.as_str()) {
                derived_from.push(item.id.clone());
            }
        }
        let sources_elided = (folded.len() as u64).saturating_sub(derived_from.len() as u64);

        let max_compartments = self.max_compartments.min(IfcLabel::MAX_ROSETTA_COMPARTMENTS);
        let ifc_label = join_span_ifc_labels(folded, max_compartments, sources_elided)?;

        let mut existing_nodes = Vec::new();
        let mut observations = Vec::new();
        for item in folded {
            if item.kind == DREAM_OBSERVATION_SPAN_KIND
                || (item.kind != ARTIFACT_NODE_KIND && item.payload.get("observation").is_some())
            {
                let raw = item.payload.get("observation").unwrap_or(&item.payload);
                let obs: DreamObservation =
                    serde_json::from_value(raw.clone()).map_err(|e| {
                        CompactionError::new(
                            "E_COMPACT_INPUT",
                            format!("invalid dream observation in span item '{}': {e}", item.id),
                        )
                    })?;
                // Never fold owner-only observation text into the shared KB index summary; its
                // IFC label and lineage are still accounted for above.
                if !observation_is_owner_only(&obs) && !payload_is_owner_only(item) {
                    observations.push(obs);
                }
            } else if item.kind == ARTIFACT_NODE_KIND || item.payload.get("node").is_some() {
                let raw = item.payload.get("node").unwrap_or(&item.payload);
                let node: Node = serde_json::from_value(raw.clone()).map_err(|e| {
                    CompactionError::new(
                        "E_COMPACT_INPUT",
                        format!("invalid artifact node in span item '{}': {e}", item.id),
                    )
                })?;
                if !is_node_owner_only(&node) && !payload_is_owner_only(item) {
                    existing_nodes.push(node);
                }
            }
        }

        let now_ms = existing_nodes.iter().map(|n| n.updated_at).max().unwrap_or(0);
        let owner = if self.owner.trim().is_empty() {
            STORE_PRINCIPAL
        } else {
            self.owner.trim()
        };
        let req = DreamConsolidateReq {
            observations,
            min_evidence_sessions: Some(
                self.min_evidence_sessions.max(MIN_LESSON_EVIDENCE_SESSIONS),
            ),
            max_index_bytes: Some(KB_INDEX_MAX_BYTES),
            rebuild_index: Some(true),
        };
        let observations_digest = dream_observations_digest(&req);
        let (_pre, _ops, report, rendered_index) =
            plan_dream_consolidation_with_index(&existing_nodes, now_ms, owner, &req)
                .map_err(|e| CompactionError::new("E_COMPACT_PLAN", e))?;
        let full_index = rendered_index.unwrap_or_default();

        let mut tags = vec!["kb:index".to_string()];
        if sources_elided > 0 {
            tags.push(AC_LINEAGE_PARTIAL_TAG.to_string());
        }

        let summary_id = dream_compaction_item_id(&span.scope_id, span.epoch, folded);
        let base_payload = DreamCompactionPayload {
            scope_id: span.scope_id.clone(),
            epoch: span.epoch,
            record_class: RecordClass::AdvisoryMemory,
            ifc_label,
            tags,
            folded_count: folded.len() as u64,
            sources_elided,
            candidates_created: report.candidates_created,
            candidates_updated: report.candidates_updated,
            lessons_promoted: report.lessons_promoted,
            suppressed_dismissed: report.suppressed_dismissed,
            observations_digest,
            index_markdown: String::new(),
            truncated: false,
        };

        let effective_max_bytes = budget.max_output_bytes.min(ROSETTA_HARD_CAP_BYTES);
        let summary_item = fit_summary_span_item(
            &summary_id,
            base_payload,
            &full_index,
            effective_max_bytes,
            budget.max_output_tokens,
        )?;

        let out = CompactionOutput {
            compressed: vec![summary_item],
            kept_tail,
            derived_from,
            sources_elided,
        };
        validate_compaction_output(span, pinned, budget, &out)?;
        Ok(out)
    }
}

impl Compactor for DreamCompactor {
    fn id(&self) -> &str {
        DREAM_COMPACTOR_ID
    }

    fn triggers(&self) -> &[CompactionTrigger] {
        DREAM_COMPACTOR_TRIGGERS
    }

    fn should_run(&self, probe: &CompactionProbe) -> CompactionDecision {
        if probe.in_compaction
            || probe.item_count <= probe.budget.min_kept_tail_items
            || probe.budget.max_output_bytes < 2
            || probe.budget.max_output_tokens == 0
        {
            return CompactionDecision::Skip;
        }
        match probe.trigger {
            CompactionTrigger::ScopeClosed => CompactionDecision::RunBackground,
            CompactionTrigger::IdleTick => {
                if probe.idle_ms.unwrap_or(0) >= self.min_idle_ms {
                    CompactionDecision::RunBackground
                } else {
                    CompactionDecision::Skip
                }
            }
            CompactionTrigger::ToolDone
            | CompactionTrigger::TurnDone
            | CompactionTrigger::HighWater => CompactionDecision::Skip,
        }
    }

    fn compact(
        &self,
        span: NodeSpan,
        pinned: PinnedSlots,
        budget: CompactionBudget,
    ) -> RefFut<'_, Result<CompactionOutput, CompactionError>> {
        Box::pin(async move { self.compact_span(&span, &pinned, &budget) })
    }
}

/// Monotonically joins [`IfcLabel`]s across all `items` (`INV-PKG-05`, `INV-AC-05`, `INV-AC-18`).
///
/// - Missing `ifc_label` fields fail closed to `TrustClass::UntrustedExternal` (plus the
///   `visibility:owner_only` compartment when the item is marked owner-only).
/// - When both envelope and nested `body.ifc_label` are present, all are joined so an outer field
///   cannot downgrade an inner label.
/// - Malformed labels, empty `audience` intersections, and compartment counts above
///   `max_compartments.min(IfcLabel::MAX_ROSETTA_COMPARTMENTS)` fail closed with `E_COMPACT_IFC`.
/// - When `sources_elided > 0`, `trust_class` is monotonically raised to `UntrustedExternal`.
pub fn join_span_ifc_labels(
    items: &[SpanItem],
    max_compartments: usize,
    sources_elided: u64,
) -> Result<IfcLabel, CompactionError> {
    let cap = max_compartments.min(IfcLabel::MAX_ROSETTA_COMPARTMENTS);
    let mut joined: Option<IfcLabel> = None;
    for item in items {
        let label = extract_span_ifc_label(item, cap)?;
        joined = Some(match joined {
            None => label,
            Some(acc) => acc.try_join(&label, cap, false).map_err(|e| {
                CompactionError::new(
                    "E_COMPACT_IFC",
                    format!("IFC label join failed at span item '{}': {e}", item.id),
                )
            })?,
        });
    }
    let mut out =
        joined.unwrap_or_else(|| IfcLabel::workspace_wide(TrustClass::UntrustedExternal));
    if sources_elided > 0 {
        out.trust_class = out.trust_class.join(TrustClass::UntrustedExternal);
    }
    out.validate(cap, false)
        .map_err(|e| CompactionError::new("E_COMPACT_IFC", e))?;
    Ok(out)
}

fn extract_span_ifc_label(
    item: &SpanItem,
    max_compartments: usize,
) -> Result<IfcLabel, CompactionError> {
    let candidates = [
        item.payload.get("ifc_label"),
        item.payload.get("body").and_then(|b| b.get("ifc_label")),
        item.payload
            .get("node")
            .and_then(|n| n.get("body"))
            .and_then(|b| b.get("ifc_label")),
    ];
    let mut combined: Option<IfcLabel> = None;
    for raw in candidates.into_iter().flatten().filter(|v| !v.is_null()) {
        let parsed: IfcLabel = serde_json::from_value(raw.clone()).map_err(|e| {
            CompactionError::new(
                "E_COMPACT_IFC",
                format!("malformed ifc_label on span item '{}': {e}", item.id),
            )
        })?;
        parsed.validate(max_compartments, false).map_err(|e| {
            CompactionError::new(
                "E_COMPACT_IFC",
                format!("invalid ifc_label on span item '{}': {e}", item.id),
            )
        })?;
        combined = Some(match combined {
            None => parsed,
            Some(acc) => acc.try_join(&parsed, max_compartments, false).map_err(|e| {
                CompactionError::new(
                    "E_COMPACT_IFC",
                    format!("conflicting ifc_label on span item '{}': {e}", item.id),
                )
            })?,
        });
    }
    if let Some(label) = combined {
        return Ok(label);
    }
    let mut fallback = IfcLabel::workspace_wide(TrustClass::UntrustedExternal);
    if payload_is_owner_only(item) {
        fallback.compartments.insert(VISIBILITY_OWNER_ONLY_TAG.to_string());
    }
    fallback.validate(max_compartments, false).map_err(|e| {
        CompactionError::new(
            "E_COMPACT_IFC",
            format!("invalid default ifc_label on span item '{}': {e}", item.id),
        )
    })?;
    Ok(fallback)
}

fn value_has_owner_only_marker(val: &Value) -> bool {
    let tag_hit = val
        .get("tags")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|t| {
                t.as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case(VISIBILITY_OWNER_ONLY_TAG))
            })
        });
    let vis_hit = val.get("visibility").and_then(Value::as_str).is_some_and(|s| {
        let trimmed = s.trim();
        trimmed.eq_ignore_ascii_case("owner_only")
            || trimmed.eq_ignore_ascii_case(VISIBILITY_OWNER_ONLY_TAG)
    });
    tag_hit || vis_hit
}

fn payload_is_owner_only(item: &SpanItem) -> bool {
    if value_has_owner_only_marker(&item.payload)
        || item.payload.get("body").is_some_and(value_has_owner_only_marker)
        || item.payload.get("observation").is_some_and(value_has_owner_only_marker)
    {
        return true;
    }
    if let Some(node_val) = item.payload.get("node") {
        if value_has_owner_only_marker(node_val)
            || node_val.get("body").is_some_and(value_has_owner_only_marker)
        {
            return true;
        }
    }
    false
}

fn observation_is_owner_only(obs: &DreamObservation) -> bool {
    obs.tags
        .iter()
        .any(|t| t.trim().eq_ignore_ascii_case(VISIBILITY_OWNER_ONLY_TAG))
}

fn item_is_normative_policy(item: &SpanItem) -> Result<bool, CompactionError> {
    let candidates = [
        item.payload.get("record_class"),
        item.payload.get("body").and_then(|b| b.get("record_class")),
        item.payload
            .get("node")
            .and_then(|n| n.get("body"))
            .and_then(|b| b.get("record_class")),
    ];
    let mut is_normative = false;
    for raw in candidates.into_iter().flatten().filter(|v| !v.is_null()) {
        let rc: RecordClass = serde_json::from_value(raw.clone()).map_err(|e| {
            CompactionError::new(
                "E_COMPACT_INPUT",
                format!("malformed record_class on span item '{}': {e}", item.id),
            )
        })?;
        if rc == RecordClass::NormativePolicy {
            is_normative = true;
        }
    }
    Ok(is_normative)
}

fn compute_compaction_cut(
    span: &NodeSpan,
    pinned: &PinnedSlots,
    min_kept_tail_items: usize,
) -> Result<usize, CompactionError> {
    let mut cut = span
        .items
        .len()
        .saturating_sub(min_kept_tail_items.min(span.items.len()));
    let pinned_ids: BTreeSet<&str> = pinned.pinned_item_ids.iter().map(String::as_str).collect();
    for (idx, item) in span.items[..cut].iter().enumerate() {
        if pinned_ids.contains(item.id.as_str()) || item_is_normative_policy(item)? {
            cut = idx;
            break;
        }
    }
    // Repeat to a fixed point so non-adjacent and interleaved `pair_group`s are never split.
    loop {
        let kept_groups: BTreeSet<&str> = span.items[cut..]
            .iter()
            .filter_map(|i| i.pair_group.as_deref())
            .collect();
        if kept_groups.is_empty() {
            break;
        }
        match span.items[..cut]
            .iter()
            .position(|i| i.pair_group.as_deref().is_some_and(|pg| kept_groups.contains(pg)))
        {
            Some(earlier) => cut = earlier,
            None => break,
        }
    }
    Ok(cut)
}

fn dream_compaction_item_id(scope_id: &str, epoch: u64, folded: &[SpanItem]) -> String {
    let mut h = Sha256::new();
    h.update((scope_id.len() as u64).to_le_bytes());
    h.update(scope_id.as_bytes());
    h.update(epoch.to_le_bytes());
    for item in folded {
        h.update((item.id.len() as u64).to_le_bytes());
        h.update(item.id.as_bytes());
    }
    let digest = hex::encode(h.finalize());
    format!("{KB_INDEX_NODE_ID}-e{epoch}-{}", &digest[..16])
}

fn build_summary_span_item(
    id: &str,
    payload: &DreamCompactionPayload,
) -> Result<(SpanItem, u64), CompactionError> {
    let payload_val = serde_json::to_value(payload)
        .map_err(|e| CompactionError::new("E_COMPACT_ENCODE", format!("encode payload: {e}")))?;
    let payload_bytes = serde_json::to_vec(&payload_val)
        .map_err(|e| CompactionError::new("E_COMPACT_ENCODE", format!("encode payload: {e}")))?
        .len() as u64;
    let item = SpanItem {
        id: id.to_string(),
        kind: DREAM_COMPACTION_KIND.to_string(),
        est_tokens: payload_bytes.div_ceil(4),
        bytes: payload_bytes,
        pair_group: None,
        payload: payload_val,
    };
    let wire_bytes = serde_json::to_vec(std::slice::from_ref(&item))
        .map_err(|e| CompactionError::new("E_COMPACT_ENCODE", format!("encode summary: {e}")))?
        .len() as u64;
    Ok((item, wire_bytes))
}

fn fit_summary_span_item(
    id: &str,
    mut payload: DreamCompactionPayload,
    full_index: &str,
    max_bytes: u64,
    max_tokens: u64,
) -> Result<SpanItem, CompactionError> {
    let fits = |item: &SpanItem, wire_bytes: u64| {
        wire_bytes <= max_bytes && item.est_tokens <= max_tokens
    };

    payload.index_markdown = full_index.to_string();
    payload.truncated = false;
    let (full_item, full_wire) = build_summary_span_item(id, &payload)?;
    if fits(&full_item, full_wire) {
        return Ok(full_item);
    }

    // Never strip `ifc_label`, `record_class`, or `tags` (e.g. `ac_lineage:partial`) to fit.
    payload.index_markdown.clear();
    payload.truncated = !full_index.is_empty();
    let (empty_item, empty_wire) = build_summary_span_item(id, &payload)?;
    if !fits(&empty_item, empty_wire) {
        return Err(CompactionError::new(
            "E_COMPACT_BUDGET",
            format!(
                "minimal ac.rosetta envelope ({empty_wire} B, {} tok) exceeds budget ({max_bytes} B, {max_tokens} tok)",
                empty_item.est_tokens
            ),
        ));
    }

    let mut best = empty_item;
    let mut lo = 0usize;
    let mut hi = full_index.len().saturating_sub(1);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        payload.index_markdown = truncate_utf8_with_ellipsis(full_index, mid);
        payload.truncated = payload.index_markdown != full_index;
        let (cand, cand_wire) = build_summary_span_item(id, &payload)?;
        if fits(&cand, cand_wire) {
            best = cand;
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    Ok(best)
}

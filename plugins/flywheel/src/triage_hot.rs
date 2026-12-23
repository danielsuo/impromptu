//! Latency-critical, bounded projection for `GET /api/flywheel/triage`.
//!
//! Enforced by `verifiers/doctor.sh` (`*_hot.rs`): zero subprocesses, zero
//! blocking filesystem/network I/O, and strictly bounded Store queries so a
//! multi-thousand-binding backlog never turns the triage list RPC into an
//! unbounded scan or multi-megabyte payload.

use crate::config::FlywheelConfig;
use crate::triage::{
    build_source_label_map, effective_triage_status, serialize_triage_binding_with_labels,
    title_case_token, FlywheelBinding, TriageRpcError, FLYWHEEL_BINDING_TAG,
};
use impromptu_store::{epoch_now_ms, Node, NodeQuery, Store, StoreRead, StoreReadResult};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

/// Maximum bindings read in the primary `GET /api/flywheel/triage` page
/// (matches `StoreRead::Nodes`'s single-RPC clamp).
pub const MAX_TRIAGE_LIST_SCAN: usize = 500;

/// Maximum serialized triage items returned in one `GET /api/flywheel/triage` payload.
pub const MAX_TRIAGE_LIST_ITEMS: usize = 200;

fn decode_bindings(nodes: Vec<Node>, seen: &mut HashSet<String>, out: &mut Vec<FlywheelBinding>) {
    for node in nodes {
        if node.deleted || !seen.insert(node.id) {
            continue;
        }
        if let Ok(binding) = serde_json::from_value::<FlywheelBinding>(node.body) {
            out.push(binding);
        }
    }
}

fn read_triage_tag_counts(store: &Store) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    if let Ok(StoreReadResult::TagCounts(rows)) = store.read(StoreRead::TagCounts {
        prefix: Some("triage:".to_string()),
    }) {
        for row in rows {
            if let Some(state) = row.tag.strip_prefix("triage:") {
                out.insert(state.to_string(), row.count);
            }
        }
    }
    out
}

/// Builds the bounded, slim UI-ready triage queue payload for `GET /api/flywheel/triage`.
///
/// Omits raw full `body` strings on list entries (the UI renders `body_preview`;
/// single-item `serialize_triage_binding` retains full `body` for mutations/conflicts)
/// and caps both scanned rows and returned items.
pub fn build_triage_list_payload(
    store: &Store,
    config: &FlywheelConfig,
    status_filter: Option<&str>,
    source_filter: Option<&str>,
) -> Result<Value, TriageRpcError> {
    let status = status_filter
        .unwrap_or("pending")
        .trim()
        .to_ascii_lowercase();
    let status = match status.as_str() {
        "" | "pending" => "pending",
        "accepted" => "accepted",
        "rejected" => "rejected",
        "deferred" => "deferred",
        "all" => "all",
        other => {
            return Err(TriageRpcError::InvalidParams(format!(
                "invalid triage status filter '{other}': expected pending, accepted, rejected, deferred, or all"
            )));
        }
    };
    let src_filter = source_filter
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("all"))
        .map(str::to_ascii_lowercase);

    let now_ms = epoch_now_ms();
    let primary_nodes = store
        .node_query(NodeQuery {
            tags: vec![FLYWHEEL_BINDING_TAG.to_string()],
            limit: Some(MAX_TRIAGE_LIST_SCAN),
            ..Default::default()
        })
        .map_err(TriageRpcError::Internal)?;
    let scan_saturated = primary_nodes.len() >= MAX_TRIAGE_LIST_SCAN;

    let mut seen = HashSet::with_capacity(primary_nodes.len());
    let mut bindings = Vec::with_capacity(primary_nodes.len());
    decode_bindings(primary_nodes, &mut seen, &mut bindings);

    // When the primary 500-row window is saturated (e.g. a flood of pending
    // bindings), issue one targeted bounded query so filtered tabs/sources stay
    // reachable without paginating the entire Store.
    if scan_saturated && (status != "all" || src_filter.is_some()) {
        let mut tags = vec![FLYWHEEL_BINDING_TAG.to_string()];
        if status != "all" {
            tags.push(format!("triage:{status}"));
        }
        if let Some(ref sf) = src_filter {
            tags.push(format!("source:{sf}"));
        }
        let targeted = store
            .node_query(NodeQuery {
                tags,
                limit: Some(MAX_TRIAGE_LIST_ITEMS),
                ..Default::default()
            })
            .map_err(TriageRpcError::Internal)?;
        decode_bindings(targeted, &mut seen, &mut bindings);
    }

    let mut source_labels = build_source_label_map(config);
    let mut pending_by_source = BTreeMap::<String, usize>::new();
    let mut pending_count = 0usize;
    let mut accepted_count = 0usize;
    let mut rejected_count = 0usize;
    let mut deferred_count = 0usize;
    let mut total_count = 0usize;
    let mut matching = Vec::<&FlywheelBinding>::new();

    for binding in &bindings {
        let src_lc = binding.source_name.to_ascii_lowercase();
        if !source_labels.contains_key(&src_lc) {
            source_labels.insert(
                src_lc.clone(),
                (title_case_token(&binding.source_name), "external".to_string()),
            );
        }
        let (eff_status, _) = effective_triage_status(binding, now_ms);
        if eff_status == "pending" {
            *pending_by_source.entry(src_lc.clone()).or_default() += 1;
        }
        if src_filter.as_deref().is_some_and(|sf| sf != src_lc) {
            continue;
        }
        total_count += 1;
        match eff_status {
            "pending" => pending_count += 1,
            "accepted" => accepted_count += 1,
            "rejected" => rejected_count += 1,
            "deferred" => deferred_count += 1,
            _ => {}
        }
        if status == "all" || status == eff_status {
            matching.push(binding);
        }
    }

    if scan_saturated && src_filter.is_none() {
        let tag_counts = read_triage_tag_counts(store);
        pending_count = pending_count.max(tag_counts.get("pending").copied().unwrap_or(0));
        accepted_count = accepted_count.max(tag_counts.get("accepted").copied().unwrap_or(0));
        rejected_count = rejected_count.max(tag_counts.get("rejected").copied().unwrap_or(0));
        deferred_count = deferred_count.max(tag_counts.get("deferred").copied().unwrap_or(0));
        total_count = total_count.max(pending_count + accepted_count + rejected_count + deferred_count);
    }

    matching.sort_by(|a, b| {
        a.priority
            .cmp(&b.priority)
            .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
            .then_with(|| a.binding_id.cmp(&b.binding_id))
    });
    let truncated = scan_saturated || matching.len() > MAX_TRIAGE_LIST_ITEMS;
    matching.truncate(MAX_TRIAGE_LIST_ITEMS);
    let items_json: Vec<Value> = matching
        .into_iter()
        .map(|b| serialize_triage_binding_with_labels(b, &source_labels, now_ms, false))
        .collect();

    let mut executors = vec![json!({
        "id": "impromptu",
        "label": "Impromptu",
        "kind": "impromptu",
        "available": true,
    })];
    for ex in &config.executors {
        let id = ex.id.trim();
        if id.is_empty() || id.eq_ignore_ascii_case("impromptu") || !ex.enabled {
            continue;
        }
        executors.push(json!({
            "id": id,
            "label": ex.label.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| title_case_token(id)),
            "kind": ex.kind.clone().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "external".to_string()),
            "available": true,
        }));
    }

    let sources: Vec<Value> = source_labels
        .into_iter()
        .map(|(id, (label, kind))| {
            let p_cnt = pending_by_source.get(&id).copied().unwrap_or(0);
            json!({
                "id": id,
                "label": label,
                "kind": kind,
                "pending_count": p_cnt,
            })
        })
        .collect();

    Ok(json!({
        "status": status,
        "source": src_filter.unwrap_or_else(|| "all".to_string()),
        "now_ms": now_ms,
        "truncated": truncated,
        "counts": {
            "pending": pending_count,
            "accepted": accepted_count,
            "rejected": rejected_count,
            "deferred": deferred_count,
            "all": total_count,
        },
        "executors": executors,
        "sources": sources,
        "items": items_json,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::triage::{
        commit_binding_cas, serialize_triage_binding, SourceItem, SourceItemKind, TriageState,
    };
    use impromptu_store::Caller;

    #[test]
    fn triage_list_payload_caps_flood_omits_raw_body_and_keeps_filtered_tabs_reachable() {
        let store = impromptu_store::in_memory_store();
        let caller = Caller::new("flywheel");
        let cfg = FlywheelConfig::default();
        let now = epoch_now_ms();
        let huge_body = "word ".repeat(2_000);

        let old_acc = FlywheelBinding::from_source_item(
            &SourceItem {
                source_name: "github".into(),
                source_item_id: "acc-1".into(),
                dedup_key: "github:acc-1".into(),
                item_kind: SourceItemKind::PullRequest,
                author: "alice".into(),
                trusted_author: true,
                title: "Older accepted PR".into(),
                body: huge_body.clone(),
                url: Some("https://github.com/org/repo/pull/1".into()),
                labels: vec![],
                file_scopes: vec![],
                revision_fingerprint: "rev-acc-1".into(),
                head_sha: None,
                snapshot_id: None,
                priority: 1,
                created_at_ms: now - 10_000,
                updated_at_ms: now - 10_000,
                metadata: json!({}),
            },
            TriageState::Accepted {
                accepted_by: "human:alice".into(),
                accepted_at: now - 9_000,
                accepted_revision: "rev-acc-1".into(),
            },
            Some("impromptu"),
            now - 10_000,
        );
        commit_binding_cas(&store, &caller, &old_acc, None, None).unwrap();

        for i in 0..600 {
            let b = FlywheelBinding::from_source_item(
                &SourceItem {
                    source_name: "feedback".into(),
                    source_item_id: format!("fb-{i}"),
                    dedup_key: format!("feedback:fb-{i}"),
                    item_kind: SourceItemKind::Feedback,
                    author: "bot".into(),
                    trusted_author: false,
                    title: format!("Item {i}"),
                    body: if i < 10 { huge_body.clone() } else { "short body".into() },
                    url: None,
                    labels: vec![],
                    file_scopes: vec![],
                    revision_fingerprint: format!("rev-{i}"),
                    head_sha: None,
                    snapshot_id: None,
                    priority: 2,
                    created_at_ms: now + i,
                    updated_at_ms: now + i,
                    metadata: json!({}),
                },
                TriageState::Pending {
                    re_triage_reason: None,
                    prior_revision: None,
                },
                None,
                now + i,
            );
            commit_binding_cas(&store, &caller, &b, None, None).unwrap();
        }

        let pending = build_triage_list_payload(&store, &cfg, Some("pending"), None).unwrap();
        assert_eq!(pending["truncated"], true);
        assert_eq!(pending["counts"]["pending"], 600);
        assert_eq!(pending["counts"]["accepted"], 1);
        let items = pending["items"].as_array().unwrap();
        assert_eq!(items.len(), MAX_TRIAGE_LIST_ITEMS);
        assert!(items.iter().all(|it| it.get("body").is_none()));
        assert!(items.iter().all(|it| it["body_preview"].is_string()));

        let accepted = build_triage_list_payload(&store, &cfg, Some("accepted"), None).unwrap();
        let acc_items = accepted["items"].as_array().unwrap();
        assert_eq!(acc_items.len(), 1);
        assert_eq!(acc_items[0]["source_item_id"], "acc-1");
        assert!(acc_items[0].get("body").is_none());

        // Single-item serializer keeps full body for mutation/conflict payloads.
        let single = serialize_triage_binding(&old_acc, &cfg, now);
        assert_eq!(single["body"].as_str().unwrap().len(), huge_body.len());
    }
}

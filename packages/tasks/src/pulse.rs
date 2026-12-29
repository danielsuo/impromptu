//! Optional Vim-style `plugins/pulse` cooperation (`pulse.collect.tasks` pull
//! contributor + `pulse.signal` passive push builder) with zero compile-time
//! dependency on `impromptu_pulse` (`specs/tasks.md` §10.1 M1.4).

use crate::badge::{load_active_tasks, load_pending_proposals};
use crate::types::{
    has_open_decision, has_tag, is_container_node, status_of_node, TaskStatus, EVENT_PULSE_SIGNAL,
    TAG_TASK,
};
use impromptu_core::state::{Node, StoreBackend};
use impromptu_core::Event;
use serde_json::{json, Value};

fn priority_of_node(node: &Node) -> u8 {
    node.body
        .get("priority")
        .and_then(Value::as_u64)
        .unwrap_or(2)
        .min(4) as u8
}

pub const DEFAULT_PULSE_STALE_AFTER_MS: i64 = 3_600_000;
const MAX_PULSE_ITEMS: usize = 256;
const MAX_PULSE_TITLE_CHARS: usize = 512;
const MAX_PULSE_SUMMARY_CHARS: usize = 4_096;

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn clean_opt_summary(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, MAX_PULSE_SUMMARY_CHARS))
}

fn sanitize_dedup_key(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| !c.is_control())
        .take(256)
        .collect();
    if cleaned.is_empty() {
        "task".to_string()
    } else {
        cleaned
    }
}

pub fn build_pulse_signal_event(
    dedup_key: &str,
    title: &str,
    summary: Option<&str>,
    tier: &str,
    url: Option<&str>,
    timestamp_ms: u64,
    meta: Value,
) -> Event {
    let mut payload = json!({
        "source": "tasks",
        "dedup_key": sanitize_dedup_key(dedup_key),
        "title": truncate_chars(title, MAX_PULSE_TITLE_CHARS),
        "tier": tier,
        "timestamp_ms": timestamp_ms,
        "meta": meta,
    });
    if let Some(s) = clean_opt_summary(summary) {
        payload["summary"] = json!(s);
    }
    if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
        payload["url"] = json!(u);
    }
    Event::new(EVENT_PULSE_SIGNAL, payload)
}

fn decision_instance_dedup_key(node: &Node, dec: Option<&Value>) -> (String, String) {
    let dec_id = dec
        .and_then(|d| d.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("open");
    let history_len = node
        .body
        .get("decision_history")
        .and_then(Value::as_array)
        .map_or(0, |a| a.len());
    let inst = match dec.and_then(|d| d.get("requested_at_ms")).and_then(Value::as_i64) {
        Some(req_ts) => format!("{dec_id}:{req_ts}:h{history_len}"),
        None => format!("{dec_id}:h{history_len}"),
    };
    (
        dec_id.to_string(),
        sanitize_dedup_key(&format!("decision:{}:{inst}", node.id)),
    )
}

pub fn decision_pulse_signal_for_node(node: &Node, now_ms: i64) -> Option<Event> {
    if node.deleted || !has_tag(&node.tags, TAG_TASK) {
        return None;
    }
    let st = status_of_node(node);
    if st.is_terminal() {
        return None;
    }
    let own_decision = has_open_decision(&node.body)
        || (!is_container_node(node) && st == TaskStatus::NeedsDecision);
    if !own_decision {
        return None;
    }
    let prio = priority_of_node(node);
    let tier = if prio == 0 { "urgent" } else { "digest" };
    let title = node
        .body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&node.id);
    let dec = node.body.get("decision").filter(|v| v.is_object());
    let (dec_id, dedup_key) = decision_instance_dedup_key(node, dec);
    let question = dec
        .and_then(|d| d.get("question"))
        .and_then(Value::as_str)
        .or_else(|| node.body.get("summary").and_then(Value::as_str));
    let ts_ms = dec
        .and_then(|d| d.get("requested_at_ms"))
        .and_then(Value::as_i64)
        .unwrap_or(node.updated_at.max(now_ms))
        .max(0) as u64;
    Some(build_pulse_signal_event(
        &dedup_key,
        &format!("[P{prio}] Needs decision: {title}"),
        question,
        tier,
        Some(&format!("/?view=tasks&task={}", node.id)),
        ts_ms,
        json!({
            "kind": "needs_decision",
            "task_id": node.id,
            "decision_id": dec_id,
            "priority": prio,
        }),
    ))
}

pub fn stale_pulse_signal_for_node(node: &Node, age_ms: i64, now_ms: i64) -> Event {
    let prio = priority_of_node(node);
    let st = status_of_node(node);
    let title = node
        .body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&node.id);
    build_pulse_signal_event(
        &format!("stale:{}", node.id),
        &format!("Stale task: {title}"),
        Some(&format!("status={} age_ms={age_ms}", st.as_str())),
        "digest",
        Some(&format!("/?view=tasks&task={}", node.id)),
        now_ms.max(0) as u64,
        json!({
            "kind": "stale",
            "task_id": node.id,
            "status": st.as_str(),
            "priority": prio,
            "age_ms": age_ms,
        }),
    )
}

pub fn proposal_pulse_signal(
    proposal_id: &str,
    title: &str,
    summary: Option<&str>,
    ts_ms: i64,
) -> Event {
    build_pulse_signal_event(
        &format!("proposal:{proposal_id}"),
        &format!("Task grouping proposal: {title}"),
        summary,
        "digest",
        Some(&format!("/?view=tasks&proposal={proposal_id}")),
        ts_ms.max(0) as u64,
        json!({
            "kind": "proposal",
            "proposal_id": proposal_id,
        }),
    )
}

/// Pull contributor handler for `pulse.collect.tasks`.
///
/// Surfaces open `needs_decision` tasks (`urgent` when P0, `digest` otherwise),
/// pending `task_proposal`s (`digest`), and stale active leaves (`digest`),
/// respecting `since_ms` and capping at 256 items (`CollectResponse` wire shape).
pub fn collect_tasks_for_pulse(store: &dyn StoreBackend, req: &Value, now_ms: i64) -> Result<Value, String> {
    let since_ms = req.get("since_ms").and_then(Value::as_u64).unwrap_or(0);
    let cfg = req.get("config").unwrap_or(&Value::Null);
    let stale_after_ms = cfg
        .get("stale_after_ms")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0)
        .unwrap_or(DEFAULT_PULSE_STALE_AFTER_MS);
    let effective_now = cfg
        .get("now_ms")
        .and_then(Value::as_i64)
        .unwrap_or(now_ms);

    let mut items: Vec<(u8, u64, String, Value)> = Vec::new();
    let tasks = load_active_tasks(store)?;
    for n in &tasks {
        let st = status_of_node(n);
        if st.is_terminal() {
            continue;
        }
        let prio = priority_of_node(n);
        let title = n
            .body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&n.id);
        let is_container = is_container_node(n);
        let own_decision =
            has_open_decision(&n.body) || (!is_container && st == TaskStatus::NeedsDecision);
        if own_decision {
            let dec = n.body.get("decision").filter(|v| v.is_object());
            let (dec_id, dkey) = decision_instance_dedup_key(n, dec);
            let ts = dec
                .and_then(|d| d.get("requested_at_ms"))
                .and_then(Value::as_i64)
                .unwrap_or(n.updated_at)
                .max(0) as u64;
            if ts >= since_ms {
                let (tier, tier_rank) = if prio == 0 {
                    ("urgent", 0u8)
                } else {
                    ("digest", 1u8)
                };
                let mut item = json!({
                    "dedup_key": dkey,
                    "title": truncate_chars(&format!("[P{prio}] Needs decision: {title}"), MAX_PULSE_TITLE_CHARS),
                    "tier": tier,
                    "url": format!("/?view=tasks&task={}", n.id),
                    "timestamp_ms": ts,
                    "meta": {
                        "kind": "needs_decision",
                        "task_id": n.id,
                        "decision_id": dec_id,
                        "priority": prio,
                    }
                });
                if let Some(s) = clean_opt_summary(
                    dec.and_then(|d| d.get("question"))
                        .and_then(Value::as_str)
                        .or_else(|| n.body.get("summary").and_then(Value::as_str)),
                ) {
                    item["summary"] = json!(s);
                }
                items.push((tier_rank, ts, dkey, item));
            }
            continue;
        }
        if !is_container && st.is_active() && effective_now.saturating_sub(n.updated_at) >= stale_after_ms {
            let stale_at_ms = n.updated_at.saturating_add(stale_after_ms).max(0) as u64;
            if stale_at_ms >= since_ms {
                let dkey = sanitize_dedup_key(&format!("stale:{}", n.id));
                let age_ms = effective_now.saturating_sub(n.updated_at);
                items.push((
                    1u8,
                    stale_at_ms,
                    dkey.clone(),
                    json!({
                        "dedup_key": dkey,
                        "title": truncate_chars(&format!("Stale task: {title}"), MAX_PULSE_TITLE_CHARS),
                        "summary": format!("status={} age_ms={age_ms}", st.as_str()),
                        "tier": "digest",
                        "url": format!("/?view=tasks&task={}", n.id),
                        "timestamp_ms": stale_at_ms,
                        "meta": {
                            "kind": "stale",
                            "task_id": n.id,
                            "status": st.as_str(),
                            "priority": prio,
                            "age_ms": age_ms,
                        }
                    }),
                ));
            }
        }
    }

    for p in load_pending_proposals(store)? {
        let ts = p.updated_at.max(0) as u64;
        if ts < since_ms {
            continue;
        }
        let dkey = sanitize_dedup_key(&format!("proposal:{}", p.id));
        let title = p
            .body
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(&p.id);
        let rule = p
            .body
            .get("rule")
            .and_then(Value::as_str)
            .unwrap_or("cluster");
        let count = p
            .body
            .get("member_ids")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        items.push((
            1u8,
            ts,
            dkey.clone(),
            json!({
                "dedup_key": dkey,
                "title": truncate_chars(&format!("Task grouping proposal: {title}"), MAX_PULSE_TITLE_CHARS),
                "summary": format!("rule={rule} members={count}"),
                "tier": "digest",
                "url": format!("/?view=tasks&proposal={}", p.id),
                "timestamp_ms": ts,
                "meta": {
                    "kind": "proposal",
                    "proposal_id": p.id,
                    "rule": rule,
                    "members": count,
                }
            }),
        ));
    }

    // Prioritize urgent `needs_decision` items ahead of digest items before enforcing `MAX_PULSE_ITEMS`.
    items.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    if items.len() > MAX_PULSE_ITEMS {
        items.truncate(MAX_PULSE_ITEMS);
    }
    items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.2.cmp(&b.2)));
    let out_items: Vec<Value> = items.into_iter().map(|(_, _, _, v)| v).collect();
    Ok(json!({
        "items": out_items,
        "cursor": Value::Null,
    }))
}

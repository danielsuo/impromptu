//! Shared `Store` `kind = "inbox"` node creation, event emission, and race-free wait helper.

use impromptu_store::{
    canonical_caller_principal, epoch_now_ms, next_numbered_id, validate_non_empty, Caller,
    CommitError, CommitOp, Handle, Node, NodeQuery, Precondition, Store, StoreEvent,
};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::time::{interval, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

pub const INBOX_NODE_KIND: &str = "inbox";
pub const INBOX_KIND_INPUT_REQUEST: &str = "input_request";
pub const INBOX_KIND_TOOL_ACCESS_REQUEST: &str = "tool_access_request";
pub const INBOX_KIND_REVIEW_REQUEST: &str = "review_request";
pub const INBOX_KIND_DIGEST: &str = "digest";
pub const BLOCKED_KIND_ONE_WAY_GATE: &str = "one_way_gate";
pub const BLOCKED_KIND_TAINTED_SURFACE: &str = "tainted_surface";
pub const BLOCKED_KIND_ELEVATION: &str = "elevation";

pub const REVIEW_REQUESTED_EVENT: &str = "review.requested";
pub const REVIEW_RESPONDED_EVENT: &str = "review.responded";
pub const TASK_REVIEWED_EVENT: &str = "task.reviewed";
pub const DIGEST_CREATED_EVENT: &str = "digest.created";
pub const DIGEST_ACKNOWLEDGED_EVENT: &str = "digest.acknowledged";

const DEFAULT_INBOX_CATCHUP_INTERVAL: Duration = Duration::from_millis(500);
const MAX_INBOX_ALLOC_ATTEMPTS: usize = 8;

pub fn normalize_blocked_kind(explicit: Option<&str>, inbox_kind: &str) -> String {
    if let Some(b) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return b.to_string();
    }
    let k = inbox_kind.trim();
    if k.is_empty() {
        INBOX_KIND_INPUT_REQUEST.to_string()
    } else {
        k.to_string()
    }
}

pub fn create_review_request_inbox_node(
    store: &Store,
    actor: &str,
    title: &str,
    prompt: &str,
    target_ref: Option<&str>,
    metadata: Option<Value>,
) -> Result<(String, u64), String> {
    let eff_actor = if actor.trim().is_empty() { "agent" } else { actor.trim() };
    let eff_title = validate_non_empty("title", title)?.to_string();
    let eff_prompt =
        if prompt.trim().is_empty() { eff_title.clone() } else { prompt.trim().to_string() };
    let target_str = target_ref.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    create_inbox_node_and_emit(
        store,
        InboxCreateSpec {
            id_prefix: "inbox_rev",
            node_owner: eff_actor.to_string(),
            event_kind: REVIEW_REQUESTED_EVENT.to_string(),
            event_actor: eff_actor.to_string(),
            handles: vec!["role:human".into(), format!("agent:{eff_actor}")],
        },
        move |id| {
            let mut body = json!({
                "kind": INBOX_KIND_REVIEW_REQUEST,
                "inbox_kind": INBOX_KIND_REVIEW_REQUEST,
                "blocked_kind": INBOX_KIND_REVIEW_REQUEST,
                "request_id": id,
                "agent": eff_actor,
                "principal": eff_actor,
                "title": eff_title,
                "prompt": eff_prompt,
                "status": "pending",
            });
            if let Some(t) = &target_str {
                body["target_ref"] = json!(t);
            }
            if let Some(m) = &metadata {
                if !m.is_null() {
                    body["metadata"] = m.clone();
                }
            }
            body
        },
    )
}

pub fn create_digest_inbox_node(
    store: &Store,
    actor: &str,
    title: &str,
    summary: &str,
    source: Option<&str>,
    metadata: Option<Value>,
) -> Result<(String, u64), String> {
    let eff_actor = if actor.trim().is_empty() { "cron" } else { actor.trim() };
    let eff_title = validate_non_empty("title", title)?.to_string();
    let eff_summary = validate_non_empty("summary", summary)?.to_string();
    let eff_source =
        source.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("cron").to_string();
    create_inbox_node_and_emit(
        store,
        InboxCreateSpec {
            id_prefix: "inbox_dig",
            node_owner: eff_actor.to_string(),
            event_kind: DIGEST_CREATED_EVENT.to_string(),
            event_actor: eff_actor.to_string(),
            handles: vec!["role:human".into(), format!("agent:{eff_actor}")],
        },
        move |id| {
            let mut body = json!({
                "kind": INBOX_KIND_DIGEST,
                "inbox_kind": INBOX_KIND_DIGEST,
                "blocked_kind": INBOX_KIND_DIGEST,
                "request_id": id,
                "agent": eff_actor,
                "principal": eff_actor,
                "title": eff_title,
                "prompt": eff_summary,
                "summary": eff_summary,
                "source": eff_source,
                "status": "pending",
            });
            if let Some(m) = &metadata {
                if !m.is_null() {
                    body["metadata"] = m.clone();
                }
            }
            body
        },
    )
}

pub fn resolve_review_inbox_node(
    store: &Store,
    caller: &Caller,
    node_id: &str,
    verdict: &str,
    comment: Option<&str>,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err("only human callers may resolve review requests".into());
    }
    let clean_verdict = match verdict.trim().to_ascii_lowercase().as_str() {
        "approve" | "approved" => "approve",
        "changes" | "request_changes" | "reject" => "changes",
        other => {
            return Err(format!(
                "invalid review verdict '{other}' (expected 'approve' or 'changes')"
            ))
        }
    };
    let clean_comment = comment.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    let node = store
        .node_get(node_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("review inbox item '{node_id}' not found"))?;
    let is_task = node.has_tag("task");
    if is_task {
        let cur_status = node.body["status"].as_str().unwrap_or("").trim();
        if !cur_status.eq_ignore_ascii_case("in_review") {
            return Err(format!("task '{node_id}' is '{cur_status}', not 'in_review'"));
        }
    } else if node.has_tag(INBOX_NODE_KIND) {
        let inbox_kind = node.body["inbox_kind"]
            .as_str()
            .or_else(|| node.body["kind"].as_str())
            .unwrap_or("")
            .trim();
        if !inbox_kind.eq_ignore_ascii_case(INBOX_KIND_REVIEW_REQUEST) {
            return Err(format!(
                "inbox item '{node_id}' has kind '{inbox_kind}', expected '{INBOX_KIND_REVIEW_REQUEST}'"
            ));
        }
        let cur_status = node.body["status"].as_str().unwrap_or("pending").trim();
        if !cur_status.eq_ignore_ascii_case("pending") {
            return Err(format!(
                "inbox review '{node_id}' already resolved (status '{cur_status}')"
            ));
        }
    } else {
        return Err(format!(
            "node '{node_id}' has tags {:?}, expected 'task' or '{INBOX_NODE_KIND}'",
            node.tags
        ));
    }

    let resolved_at_ms = epoch_now_ms();
    let mut new_body = node.body.clone();
    let Some(obj) = new_body.as_object_mut() else {
        return Err(format!("node '{node_id}' body is not a JSON object"));
    };

    let event_kind = if is_task {
        let mut reviews =
            obj.get("reviews").and_then(Value::as_array).cloned().unwrap_or_default();
        reviews.push(json!({
            "reviewer": caller.principal,
            "verdict": clean_verdict,
            "comment": clean_comment,
            "at": resolved_at_ms,
        }));
        let required = obj.get("required_approvals").and_then(Value::as_u64).unwrap_or(1).max(1);
        let mut latest_by_reviewer = std::collections::BTreeMap::<String, String>::new();
        for rev in &reviews {
            let Some(reviewer) = rev["reviewer"].as_str().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(v) = rev["verdict"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            latest_by_reviewer.insert(reviewer.to_ascii_lowercase(), v.to_ascii_lowercase());
        }
        let distinct_approvals =
            latest_by_reviewer.values().filter(|v| v.as_str() == "approve").count() as u64;
        let outstanding_changes =
            latest_by_reviewer.values().filter(|v| v.as_str() == "changes").count();
        let next_status = if clean_verdict == "changes" {
            "in_progress"
        } else if distinct_approvals >= required && outstanding_changes == 0 {
            "approved"
        } else {
            "in_review"
        };
        obj.insert("reviews".into(), json!(reviews));
        obj.insert("status".into(), json!(next_status));
        obj.insert("resolved_by".into(), json!(caller.principal));
        obj.insert("resolved_at".into(), json!(resolved_at_ms));
        TASK_REVIEWED_EVENT
    } else {
        obj.insert("status".into(), json!("resolved"));
        obj.insert("verdict".into(), json!(clean_verdict));
        if let Some(c) = &clean_comment {
            obj.insert("comment".into(), json!(c));
        }
        obj.insert("resolved_by".into(), json!(caller.principal));
        obj.insert("resolved_at".into(), json!(resolved_at_ms));
        obj.insert(
            "response".into(),
            json!({ "verdict": clean_verdict, "comment": clean_comment }),
        );
        REVIEW_RESPONDED_EVENT
    };

    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: Vec::new(),
            owner: caller.principal.clone(),
            body: new_body,
        },
        CommitOp::EmitEvent {
            kind: event_kind.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: json!({
                "node_id": node.id,
                "verdict": clean_verdict,
                "comment": clean_comment,
                "resolved_by": caller.principal,
            }),
        },
    ];
    store.commit_as(caller, &pre, &ops).map_err(|e| e.to_string())?;
    store
        .node_get(&node.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

pub fn acknowledge_digest_inbox_node(
    store: &Store,
    caller: &Caller,
    node_id: &str,
    action: &str,
) -> Result<Node, String> {
    if !caller.is_human() {
        return Err("only human callers may acknowledge inbox digests".into());
    }
    let clean_action = match action.trim().to_ascii_lowercase().as_str() {
        "" | "ack" | "acknowledge" | "read" => "acknowledge",
        "dismiss" | "archive" => "dismiss",
        other => {
            return Err(format!(
                "invalid digest action '{other}' (expected 'acknowledge' or 'dismiss')"
            ))
        }
    };
    let node = store
        .node_get(node_id)
        .map_err(|e| e.to_string())?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("digest inbox item '{node_id}' not found"))?;
    if node.has_tag(INBOX_NODE_KIND) {
        let inbox_kind = node.body["inbox_kind"]
            .as_str()
            .or_else(|| node.body["kind"].as_str())
            .unwrap_or("")
            .trim();
        if !inbox_kind.eq_ignore_ascii_case(INBOX_KIND_DIGEST) {
            return Err(format!(
                "inbox item '{node_id}' has kind '{inbox_kind}', expected '{INBOX_KIND_DIGEST}'"
            ));
        }
    } else if !node.has_tag(INBOX_KIND_DIGEST) {
        return Err(format!(
            "node '{node_id}' has tags {:?}, expected '{INBOX_KIND_DIGEST}' or '{INBOX_NODE_KIND}'",
            node.tags
        ));
    }
    let cur_status = node.body["status"].as_str().unwrap_or("pending").trim();
    if !cur_status.eq_ignore_ascii_case("pending") {
        return Err(format!(
            "digest '{node_id}' already resolved (status '{cur_status}')"
        ));
    }
    let resolved_at_ms = epoch_now_ms();
    let mut new_body = node.body.clone();
    let Some(obj) = new_body.as_object_mut() else {
        return Err(format!("node '{node_id}' body is not a JSON object"));
    };
    obj.insert("status".into(), json!("resolved"));
    obj.insert("action".into(), json!(clean_action));
    obj.insert("resolved_by".into(), json!(caller.principal));
    obj.insert("resolved_at".into(), json!(resolved_at_ms));
    obj.insert("response".into(), json!({ "action": clean_action }));

    let pre = [Precondition::NodeVersion { id: node.id.clone(), expected: node.version }];
    let ops = [
        CommitOp::PutNode {
            id: Some(node.id.clone()),
            tags: Vec::new(),
            owner: caller.principal.clone(),
            body: new_body,
        },
        CommitOp::EmitEvent {
            kind: DIGEST_ACKNOWLEDGED_EVENT.into(),
            actor: caller.principal.clone(),
            target: node.id.clone(),
            payload: json!({
                "node_id": node.id,
                "action": clean_action,
                "resolved_by": caller.principal,
            }),
        },
    ];
    store.commit_as(caller, &pre, &ops).map_err(|e| e.to_string())?;
    store
        .node_get(&node.id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("node '{}' missing after commit", node.id))
}

#[derive(Debug, Clone)]
pub struct InboxCreateSpec {
    pub id_prefix: &'static str,
    pub node_owner: String,
    pub event_kind: String,
    pub event_actor: String,
    pub handles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxWaitOutcome<T> {
    Pending,
    Resolved(T),
    Rejected(String),
}

/// Allocates a unique `kind = "inbox"` node ID with CAS `NodeVersion { expected: 0 }` retry,
/// persists the node, and emits the initial `StoreEvent` in a single atomic `Store::commit`.
/// Returns `(inbox_id, commit_head_seq)`.
pub fn create_inbox_node_and_emit(
    store: &Store,
    spec: InboxCreateSpec,
    build_body: impl Fn(&str) -> Value,
) -> Result<(String, u64), String> {
    let node_owner = validate_non_empty("inbox node_owner", &spec.node_owner)?.to_string();
    let event_kind = validate_non_empty("inbox event_kind", &spec.event_kind)?.to_string();
    let event_actor = validate_non_empty("inbox event_actor", &spec.event_actor)?.to_string();

    for attempt in 0..MAX_INBOX_ALLOC_ATTEMPTS {
        let existing: Vec<String> = store
            .node_query(NodeQuery {
                tags: vec![INBOX_NODE_KIND.into()],
                ..Default::default()
            })?
            .into_iter()
            .map(|n| n.id)
            .collect();
        let mut candidate = next_numbered_id(spec.id_prefix, existing.iter().map(String::as_str));
        if attempt > 0 {
            let suffix = candidate
                .rsplit_once('_')
                .and_then(|(_, n)| n.parse::<u64>().ok())
                .map(|n| n + attempt as u64)
                .unwrap_or(attempt as u64 + 1);
            candidate = format!("{}_{}", spec.id_prefix, suffix);
        }
        let body = build_body(&candidate);

        let mut event_payload = body.clone();
        if let Some(obj) = event_payload.as_object_mut() {
            obj.entry("node_id").or_insert_with(|| json!(candidate));
            if !spec.handles.is_empty() && !obj.contains_key("handles") {
                let mut hs = spec.handles.clone();
                let node_h = format!("node:{candidate}");
                if !hs.iter().any(|h| h == &node_h) {
                    hs.push(node_h);
                }
                obj.insert("handles".into(), json!(hs));
            }
        }

        let pre = [Precondition::NodeVersion {
            id: candidate.clone(),
            expected: 0,
        }];
        let commit_principal = canonical_caller_principal(&event_actor)?;
        let owner_principal = if node_owner == event_actor {
            commit_principal.clone()
        } else {
            canonical_caller_principal(&node_owner)?
        };
        let ops = [
            CommitOp::PutNode {
                id: Some(candidate.clone()),
                tags: vec![INBOX_NODE_KIND.into()],
                owner: owner_principal.clone(),
                body,
            },
            CommitOp::EmitEvent {
                kind: event_kind.clone(),
                actor: commit_principal.clone(),
                target: candidate.clone(),
                payload: event_payload,
            },
        ];
        match store.commit_as(&Caller::new(&commit_principal), &pre, &ops) {
            Ok(res) => return Ok((candidate, res.head_seq)),
            Err(CommitError::PreconditionFailed(_)) if attempt + 1 < MAX_INBOX_ALLOC_ATTEMPTS => {
                continue;
            }
            Err(err) => return Err(String::from(err)),
        }
    }
    Err(format!(
        "exhausted {MAX_INBOX_ALLOC_ATTEMPTS} attempts allocating unique inbox node id"
    ))
}

pub fn event_targets_inbox(ev: &StoreEvent, inbox_id: &str) -> bool {
    let node_handle = format!("node:{inbox_id}");
    ev.target == inbox_id
        || ev.target == node_handle
        || ev.payload["node_id"].as_str() == Some(inbox_id)
        || ev.payload["request_id"].as_str() == Some(inbox_id)
}

async fn read_inbox_snapshot(
    store: &Store,
    inbox_id: &str,
    since_seq: u64,
) -> Result<(Option<Node>, Vec<StoreEvent>, u64), String> {
    let store = store.clone();
    let id = inbox_id.to_string();
    tokio::task::spawn_blocking(move || {
        let events = store.events_since(since_seq, None)?;
        let next_seq = events.last().map_or(since_seq, |ev| ev.seq.max(since_seq));
        let node = store.node_get(&id)?;
        Ok::<_, String>((node, events, next_seq))
    })
    .await
    .map_err(|e| format!("inbox watch task failed: {e}"))?
}

fn best_effort_mark_terminal(store: &Store, caller: &Caller, inbox_id: &str, status: &str) {
    let Ok(Some(node)) = store.node_get(inbox_id) else {
        return;
    };
    if node.deleted || node.body["status"].as_str() != Some("pending") {
        return;
    }
    let mut next_body = node.body.clone();
    next_body["status"] = json!(status);
    let _ = store.commit_as(
        caller,
        &[Precondition::NodeVersion {
            id: inbox_id.to_string(),
            expected: node.version,
        }],
        &[CommitOp::PutNode {
            id: Some(inbox_id.to_string()),
            tags: node.tags,
            owner: caller.principal.clone(),
            body: next_body,
        }],
    );
}

async fn best_effort_mark_terminal_async(
    store: &Store,
    caller: &Caller,
    inbox_id: &str,
    status: &'static str,
) {
    let store = store.clone();
    let caller = caller.clone();
    let inbox_id = inbox_id.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        best_effort_mark_terminal(&store, &caller, &inbox_id, status);
    })
    .await;
}

struct InboxPendingGuard<'a> {
    store: &'a Store,
    caller: &'a Caller,
    inbox_id: &'a str,
    deadline: Instant,
    active: bool,
}

impl Drop for InboxPendingGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let status = if Instant::now() >= self.deadline {
                "expired"
            } else {
                "cancelled"
            };
            let store = self.store.clone();
            let caller = self.caller.clone();
            let inbox_id = self.inbox_id.to_string();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn_blocking(move || {
                    best_effort_mark_terminal(&store, &caller, &inbox_id, status);
                });
            } else {
                best_effort_mark_terminal(&store, &caller, &inbox_id, status);
            }
        }
    }
}

pub struct InboxWaitOpts<'a> {
    pub caller: &'a Caller,
    pub inbox_id: &'a str,
    pub since_seq: u64,
    pub timeout: Duration,
    pub cancel: Option<&'a CancellationToken>,
}

/// Subscribes to `Store` notifications for `opts.inbox_id` and waits until `eval` returns
/// `Resolved` / `Rejected`, `cancel` fires, or `timeout` elapses.
pub async fn wait_for_inbox_resolution<T>(
    store: &Store,
    opts: InboxWaitOpts<'_>,
    eval: impl FnMut(Option<&Node>, &[StoreEvent]) -> InboxWaitOutcome<T>,
) -> Result<T, String> {
    let deadline = Instant::now() + opts.timeout;
    wait_for_inbox_resolution_until(store, opts, deadline, eval).await
}

/// Variant of [`wait_for_inbox_resolution`] anchored to a caller-captured `deadline` so setup work
/// (e.g. creating the inbox node) cannot shift `deadline` past an enclosing `run_get_input` timer.
pub(crate) async fn wait_for_inbox_resolution_until<T>(
    store: &Store,
    opts: InboxWaitOpts<'_>,
    deadline: Instant,
    mut eval: impl FnMut(Option<&Node>, &[StoreEvent]) -> InboxWaitOutcome<T>,
) -> Result<T, String> {
    let InboxWaitOpts {
        caller,
        inbox_id,
        since_seq,
        timeout: _,
        cancel,
    } = opts;
    let mut handles = vec![
        Handle::Node(inbox_id.to_string()),
        Handle::Agent(inbox_id.to_string()),
        Handle::Role("human".to_string()),
    ];
    if let Ok(p) = validate_non_empty("principal", &caller.principal) {
        handles.push(Handle::Agent(p.to_string()));
    }
    let mut sub = store.subscribe(&handles)?;
    let mut cursor = since_seq;
    let mut guard = InboxPendingGuard {
        store,
        caller,
        inbox_id,
        deadline,
        active: true,
    };
    let mut catchup = interval(DEFAULT_INBOX_CATCHUP_INTERVAL);
    catchup.set_missed_tick_behavior(MissedTickBehavior::Delay);
    catchup.tick().await;

    loop {
        let (node, events, next_seq) = read_inbox_snapshot(store, inbox_id, cursor).await?;
        cursor = next_seq;
        match eval(node.as_ref(), &events) {
            InboxWaitOutcome::Resolved(v) => {
                guard.active = false;
                return Ok(v);
            }
            InboxWaitOutcome::Rejected(err) => {
                guard.active = false;
                return Err(err);
            }
            InboxWaitOutcome::Pending => {}
        }

        if let Some(tok) = cancel {
            if tok.is_cancelled() {
                guard.active = false;
                best_effort_mark_terminal_async(store, caller, inbox_id, "cancelled").await;
                return Err("cancelled".into());
            }
        }
        if Instant::now() >= deadline {
            guard.active = false;
            best_effort_mark_terminal_async(store, caller, inbox_id, "expired").await;
            return Err("deadline exceeded".into());
        }

        // Drain queued notifications without blocking if a newer event already arrived.
        if std::iter::from_fn(|| sub.try_recv()).any(|n| n.head_seq > cursor) {
            continue;
        }

        let sleep_fut = tokio::time::sleep_until(deadline);
        tokio::pin!(sleep_fut);

        tokio::select! {
            biased;
            _ = async {
                match cancel {
                    Some(tok) => tok.cancelled().await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                guard.active = false;
                best_effort_mark_terminal_async(store, caller, inbox_id, "cancelled").await;
                return Err("cancelled".into());
            }
            _ = &mut sleep_fut => {
                let (node, events, _) = read_inbox_snapshot(store, inbox_id, cursor).await?;
                guard.active = false;
                match eval(node.as_ref(), &events) {
                    InboxWaitOutcome::Resolved(v) => return Ok(v),
                    InboxWaitOutcome::Rejected(err) => return Err(err),
                    InboxWaitOutcome::Pending => {
                        best_effort_mark_terminal_async(store, caller, inbox_id, "expired").await;
                        return Err("deadline exceeded".into());
                    }
                }
            }
            _ = catchup.tick() => {}
            note = sub.recv() => {
                if note.is_none() {
                    guard.active = false;
                    return Err("store subscription closed while waiting for inbox response".into());
                }
            }
        }
    }
}

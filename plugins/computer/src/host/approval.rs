//! Fail-closed single-use human approval challenge issuance and read-only Store
//! `decision_request` / `decision.resolved` verification (`specs/computer-use.md`
//! §6.2) for `computer_host_open`, backed by a persistent `0600`
//! `<state_dir>/computer/consumed_approvals.json` replay ledger.
//!
//! `plugins/services` remains the sole owner and writer of `inbox` nodes; this
//! module only reads via [`NetGrantResolver`]'s zero-SQLite `Store` handle.

use crate::config::create_dir_0700;
use crate::contract::{
    HostOpenArgs, HostScope, ERR_APPROVAL_REQUIRED, POLICY_BLOCKED_PREFIX, TOOL_COMPUTER_HOST_OPEN,
};
use crate::desktop::isolation::write_file_0600_new;
use crate::framing::{generate_nonce, sanitize_untrusted_text, truncate_utf8};
use crate::net_grants::NetGrantResolver;
use impromptu_core::lock_or_recover;
use impromptu_store::{canonical_caller_principal, is_human_principal, Node, Store, STORE_PRINCIPAL};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::OpenOptions;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Pending approval challenge TTL (5 minutes, per `specs/computer-use.md` §6.2).
pub const APPROVAL_TTL_MS: i64 = 300_000;
const CONSUMED_RETENTION_MS: i64 = 86_400_000;
const MAX_PENDING_CHALLENGES: usize = 128;
const MAX_CONSUMED_ENTRIES: usize = 4_096;
const MAX_LEDGER_BYTES: u64 = 1024 * 1024;
const EVENT_PAGE_LIMIT: usize = 500;
const MAX_EVENT_PAGES: usize = 64;
const STORE_READ_TIMEOUT: Duration = Duration::from_secs(3);

const TRIGGER_HOST_OPEN: &str = "host_session_open";
const LEDGER_FILENAME: &str = "consumed_approvals.json";
const TAG_INBOX: &str = "inbox";
const TAG_TASK: &str = "task";
const TAG_STATUS_RESPONDED: &str = "status:responded";
const TAG_ATTENTION_PREFIX: &str = "attention:";
const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
const STATUS_RESPONDED: &str = "responded";
const ATTENTION_DECISION: &str = "decision";
const DECISION_KIND_CHOICE: &str = "choice";
const ANSWER_APPROVE: &str = "approve";
const ANSWER_DENY: &str = "deny";
const EVENT_DECISION_REQUESTED: &str = "decision.requested";
const EVENT_DECISION_RESOLVED: &str = "decision.resolved";

const REQUIRED_BODY_KEYS: &[&str] = &[
    "answer",
    "attention_reason",
    "blocked_kind",
    "created_at",
    "decision_kind",
    "inbox_kind",
    "metadata",
    "options",
    "principal",
    "prompt",
    "request_id",
    "requested_by",
    "resolved_at",
    "resolved_by",
    "response",
    "status",
    "title",
];
const OPTIONAL_HANDLES_KEY: &str = "handles";
const ROLE_HUMAN_HANDLE: &str = "role:human";

/// Canonical pending approval challenge emitted on `E_APPROVAL_REQUIRED`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalChallenge {
    pub trigger: String,
    pub principal: String,
    pub challenge_nonce: String,
    pub action_digest_sha256: String,
    pub head_seq_at_issue: u64,
    pub canonical_title: String,
    pub canonical_prompt: String,
    pub canonical_metadata: Value,
    pub expires_at_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ConsumedLedger {
    #[serde(default)]
    approval_ids: BTreeMap<String, i64>,
    #[serde(default)]
    nonces: BTreeMap<String, i64>,
}

struct ApprovalState {
    pending: BTreeMap<String, ApprovalChallenge>,
    order: VecDeque<String>,
    consumed: ConsumedLedger,
    state_dir: Option<PathBuf>,
}

/// Thread-safe challenge registry and single-use Store approval verifier.
#[derive(Clone)]
pub struct HostApprovalVerifier {
    inner: Arc<Mutex<ApprovalState>>,
}

impl Default for HostApprovalVerifier {
    fn default() -> Self {
        Self::new(None)
    }
}

impl std::fmt::Debug for HostApprovalVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = lock_or_recover(&self.inner);
        f.debug_struct("HostApprovalVerifier")
            .field("pending", &st.pending.len())
            .field("consumed_ids", &st.consumed.approval_ids.len())
            .field("has_state_dir", &st.state_dir.is_some())
            .finish()
    }
}

impl HostApprovalVerifier {
    pub fn new(state_dir: Option<PathBuf>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ApprovalState {
                pending: BTreeMap::new(),
                order: VecDeque::new(),
                consumed: ConsumedLedger::default(),
                state_dir,
            })),
        }
    }

    pub fn set_state_dir(&self, state_dir: Option<PathBuf>) {
        lock_or_recover(&self.inner).state_dir = state_dir;
    }

    /// Clears all unconsumed pending challenges (called on emergency revoke or
    /// when `computer_host` is disabled).
    pub fn clear_pending(&self) {
        let mut st = lock_or_recover(&self.inner);
        st.pending.clear();
        st.order.clear();
    }

    /// Verifies (and optionally consumes) a single-use human `approval_id` for
    /// `computer_host_open`, or mints a fresh `E_APPROVAL_REQUIRED` challenge
    /// when `args.approval_id` is absent.
    ///
    /// Direct `human:*` callers without an `approval_id` are already
    /// human-initiated (when `approval_id` is provided, it is still verified).
    pub async fn require_host_open_approval(
        &self,
        args: &HostOpenArgs,
        effective_allowed_apps: &[String],
        principal: Option<&str>,
        store_source: &NetGrantResolver,
        consume: bool,
    ) -> Result<(), String> {
        let Some(raw_caller) = principal.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: opening a host desktop session \
                 requires an authenticated caller principal and explicit human approval"
            ));
        };
        let caller_canon = canonical_caller_principal(raw_caller)
            .map_err(|e| approval_err(&format!("invalid caller principal: {e}")))?;
        if caller_canon == STORE_PRINCIPAL {
            return Err(approval_err(
                "reserved 'store' principal cannot open a host desktop session",
            ));
        }
        let caller = caller_canon.as_str();
        let approval_id = args
            .approval_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if approval_id.is_none() && is_human_principal(caller) {
            return Ok(());
        }
        let canon_args = canonical_host_open_args(args, effective_allowed_apps);

        let Some(approval_id) = approval_id else {
            let (head_seq, now_ms, has_store) = read_store_clock(store_source).await;
            let challenge = self.issue_challenge(caller, &canon_args, head_seq, now_ms);
            let detail = json!({
                "ok": false,
                "code": ERR_APPROVAL_REQUIRED,
                "trigger": challenge.trigger,
                "principal": challenge.principal,
                "challenge_nonce": challenge.challenge_nonce,
                "action_digest_sha256": challenge.action_digest_sha256,
                "head_seq_at_issue": challenge.head_seq_at_issue,
                "canonical_title": challenge.canonical_title,
                "canonical_prompt": challenge.canonical_prompt,
                "canonical_metadata": challenge.canonical_metadata,
                "expires_at_ms": challenge.expires_at_ms,
                "store_connected": has_store,
            });
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: opening a native host desktop \
                 session requires explicit single-use human approval (decision_request) matching \
                 this exact scope and allowed_apps. {detail}"
            ));
        };

        if approval_id.len() > 128 || approval_id.chars().any(char::is_control) {
            return Err(approval_err("invalid approval_id format"));
        }
        if !store_source.has_store_source() {
            return Err(approval_err(
                "cannot verify approval_id because no read-only Store is configured",
            ));
        }

        let resolver = store_source.clone();
        let aid = approval_id.to_string();
        let caller_owned = caller.to_string();
        let pending_snapshot: BTreeMap<String, ApprovalChallenge> =
            lock_or_recover(&self.inner).pending.clone();
        let canon_args_clone = canon_args.clone();

        let verified = tokio::time::timeout(
            STORE_READ_TIMEOUT,
            tokio::task::spawn_blocking(move || {
                resolver.with_store_blocking(|store| {
                    verify_in_store(
                        store,
                        &aid,
                        &caller_owned,
                        &canon_args_clone,
                        &pending_snapshot,
                    )
                })
            }),
        )
        .await
        .map_err(|_| approval_err("timed out verifying approval_id against Store"))?
        .map_err(|e| approval_err(&format!("approval verification task failed: {e}")))?
        .map_err(|e| approval_err(&e))?
        .ok_or_else(|| approval_err("read-only Store is unavailable for approval verification"))?
        .map_err(|e| approval_err(&e))?;

        let (nonce, expires_at_ms, now_ms) = verified;
        let mut st = lock_or_recover(&self.inner);
        prune_pending(&mut st, now_ms);
        if !st.pending.contains_key(&nonce) {
            return Err(approval_err(
                "approval challenge expired, was evicted, or was already consumed",
            ));
        }
        if let Some(dir) = st.state_dir.clone() {
            let disk = load_ledger(&ledger_path(&dir)).map_err(|e| approval_err(&e))?;
            merge_ledger(&mut st.consumed, disk);
        }
        prune_ledger(&mut st.consumed, now_ms);
        if st.consumed.approval_ids.contains_key(approval_id)
            || st.consumed.nonces.contains_key(&nonce)
        {
            return Err(approval_err(
                "approval_id or challenge_nonce has already been consumed (replay rejected)",
            ));
        }
        if consume {
            let retain_until = expires_at_ms.max(now_ms).saturating_add(CONSUMED_RETENTION_MS);
            let mut next = st.consumed.clone();
            next.approval_ids.insert(approval_id.to_string(), retain_until);
            next.nonces.insert(nonce.clone(), retain_until);
            prune_ledger(&mut next, now_ms);
            if let Some(dir) = st.state_dir.clone() {
                save_ledger_atomic(&dir, &next).map_err(|e| approval_err(&e))?;
            }
            st.consumed = next;
            st.pending.remove(&nonce);
            st.order.retain(|n| n != &nonce);
        }
        Ok(())
    }

    fn issue_challenge(
        &self,
        principal: &str,
        canon_args: &Value,
        head_seq_at_issue: u64,
        now_ms: i64,
    ) -> ApprovalChallenge {
        let nonce = generate_nonce();
        let expires_at_ms = now_ms.saturating_add(APPROVAL_TTL_MS);
        let digest = compute_action_digest(principal, canon_args, &nonce);
        let scope = canon_args
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("window");
        let apps: Vec<&str> = canon_args
            .get("allowed_apps")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let apps_label = apps.join(", ");
        let args_str = canonical_json_string(canon_args);
        let title = format!(
            "Approve host desktop session ({scope}: {})",
            truncate_utf8(&apps_label, 120)
        );
        // Single-line, control-char-free so `create_decision_inbox_node`'s
        // `validate_non_empty` accepts `canonical_prompt` verbatim.
        let prompt = format!(
            "Allow native host desktop control? | trigger: {TRIGGER_HOST_OPEN} | \
             principal: {principal} | session_id: null | tool: {TOOL_COMPUTER_HOST_OPEN} | \
             args: {args_str} | challenge_nonce: {nonce} | \
             action_digest_sha256: {digest} | expires_at_ms: {expires_at_ms}"
        );
        let metadata = canonicalize_value(&json!({
            "action_digest_sha256": digest,
            "args": canon_args,
            "challenge_nonce": nonce,
            "expires_at_ms": expires_at_ms,
            "principal": principal,
            "session_id": Value::Null,
            "tool": TOOL_COMPUTER_HOST_OPEN,
            "trigger": TRIGGER_HOST_OPEN,
        }));
        let challenge = ApprovalChallenge {
            trigger: TRIGGER_HOST_OPEN.to_string(),
            principal: principal.to_string(),
            challenge_nonce: nonce,
            action_digest_sha256: digest,
            head_seq_at_issue,
            canonical_title: title.trim().to_string(),
            canonical_prompt: prompt.trim().to_string(),
            canonical_metadata: metadata,
            expires_at_ms,
        };
        let mut st = lock_or_recover(&self.inner);
        prune_pending(&mut st, now_ms);
        record_pending(&mut st, challenge.clone());
        challenge
    }
}

/// Computes the canonical `action_digest_sha256` over sorted-key JSON.
pub fn compute_action_digest(principal: &str, args_without_approval_id: &Value, nonce: &str) -> String {
    let payload = json!({
        "args_without_approval_id": args_without_approval_id,
        "challenge_nonce": nonce,
        "principal": principal,
        "session_id_or_null": Value::Null,
        "tool": TOOL_COMPUTER_HOST_OPEN,
    });
    let canon = canonical_json_string(&payload);
    hex::encode(Sha256::digest(canon.as_bytes()))
}

/// Serializes `val` with recursively sorted object keys (deterministic even
/// under `serde_json/preserve_order`).
pub fn canonical_json_string(val: &Value) -> String {
    canonicalize_value(val).to_string()
}

fn canonicalize_value(val: &Value) -> Value {
    match val {
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let mut out = Map::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), canonicalize_value(v));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(canonicalize_value).collect()),
        other => other.clone(),
    }
}

fn canonical_host_open_args(args: &HostOpenArgs, effective_allowed_apps: &[String]) -> Value {
    let mut apps: Vec<String> = effective_allowed_apps.to_vec();
    apps.sort();
    apps.dedup();
    let scope = args.scope.unwrap_or(HostScope::Window);
    let reason = args
        .reason
        .as_deref()
        .map(|r| {
            let flat: String = sanitize_untrusted_text(r)
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            truncate_utf8(flat.trim(), 200)
        })
        .filter(|s| !s.is_empty());
    canonicalize_value(&json!({
        "allowed_apps": apps,
        "display_id": args.display_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        "driver": args.driver.map(|d| d.as_str()),
        "reason": reason,
        "scope": scope.as_str(),
        "window_id": args.window_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    }))
}

/// Outer `Err` reports Store transport/read errors (so `with_store_blocking`
/// evicts a broken cached RPC handle); inner `Err` reports logical approval
/// rejections without dropping a healthy cached Store connection.
fn verify_in_store(
    store: &Store,
    approval_id: &str,
    caller: &str,
    canon_args: &Value,
    pending: &BTreeMap<String, ApprovalChallenge>,
) -> Result<Result<(String, i64, i64), String>, String> {
    let now_ms = store.now_ms();
    let Some(node) = store.node_get(approval_id)?.filter(|n| !n.deleted) else {
        return Ok(Err(format!("approval node '{approval_id}' not found")));
    };
    let (resolved_by, challenge) =
        match verify_approval_node(&node, approval_id, caller, canon_args, pending, now_ms) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
    if let Err(e) = verify_approval_events(store, &node, approval_id, &resolved_by, challenge)? {
        return Ok(Err(e));
    }
    Ok(Ok((
        challenge.challenge_nonce.clone(),
        challenge.expires_at_ms,
        now_ms,
    )))
}

fn verify_approval_node<'a>(
    node: &Node,
    approval_id: &str,
    caller: &str,
    canon_args: &Value,
    pending: &'a BTreeMap<String, ApprovalChallenge>,
    now_ms: i64,
) -> Result<(String, &'a ApprovalChallenge), String> {
    if !node.has_tag(TAG_INBOX) || node.has_tag(TAG_TASK) {
        return Err("approval node is not an inbox node".into());
    }
    if !node.has_tag(TAG_STATUS_RESPONDED) {
        return Err("approval node is not in status:responded".into());
    }
    if node.tags.iter().any(|t| t.starts_with(TAG_ATTENTION_PREFIX)) {
        return Err("approval node still carries an unresolved attention:* tag".into());
    }
    if node.owner != caller && !is_human_principal(&node.owner) {
        return Err("approval node owner must match caller or be a human principal".into());
    }
    if node.version != 2 {
        return Err(format!(
            "approval node version must be 2 (got {}; possible tampering)",
            node.version
        ));
    }

    let body = node
        .body
        .as_object()
        .ok_or_else(|| "approval node body must be a JSON object".to_string())?;
    let actual_keys: BTreeSet<&str> = body.keys().map(String::as_str).collect();
    let required_keys: BTreeSet<&str> = REQUIRED_BODY_KEYS.iter().copied().collect();
    let has_missing = !required_keys.is_subset(&actual_keys);
    let has_unknown = actual_keys
        .iter()
        .any(|k| !required_keys.contains(k) && *k != OPTIONAL_HANDLES_KEY);
    if has_missing || has_unknown {
        return Err(
            "approval node body does not match the closed 17-key (+ optional handles) schema"
                .into(),
        );
    }
    if let Some(handles) = body.get(OPTIONAL_HANDLES_KEY) {
        if !is_canonical_approval_handles(handles, caller) {
            return Err(format!(
                "approval node field 'handles' must equal [\"{ROLE_HUMAN_HANDLE}\", \"{caller}\"]"
            ));
        }
    }

    require_str_eq(body, "inbox_kind", INBOX_KIND_DECISION_REQUEST)?;
    require_str_eq(body, "status", STATUS_RESPONDED)?;
    require_str_eq(body, "attention_reason", ATTENTION_DECISION)?;
    require_str_eq(body, "blocked_kind", INBOX_KIND_DECISION_REQUEST)?;
    require_str_eq(body, "request_id", approval_id)?;
    require_str_eq(body, "decision_kind", DECISION_KIND_CHOICE)?;
    require_str_eq(body, "principal", &node.owner)?;
    require_str_eq(body, "requested_by", &node.owner)?;
    require_str_eq(body, "answer", ANSWER_APPROVE)?;
    if body.get("created_at").and_then(Value::as_i64).is_none() {
        return Err("approval node created_at must be an integer".into());
    }
    if !is_approve_deny_options(body.get("options")) {
        return Err("approval node options must be [\"approve\", \"deny\"]".into());
    }
    let resp = body
        .get("response")
        .and_then(Value::as_object)
        .ok_or_else(|| "approval node response must be an object".to_string())?;
    if resp.len() != 2
        || resp.get("text").and_then(Value::as_str) != Some(ANSWER_APPROVE)
        || resp.get("value").and_then(Value::as_str) != Some(ANSWER_APPROVE)
    {
        return Err("approval node response must equal {\"text\":\"approve\",\"value\":\"approve\"}".into());
    }

    let resolved_by = body
        .get("resolved_by")
        .and_then(Value::as_str)
        .ok_or_else(|| "approval node resolved_by must be a string".to_string())?;
    if !is_human_principal(resolved_by) {
        return Err("approval node must be resolved by a human:* principal".into());
    }
    let resolved_at = body
        .get("resolved_at")
        .and_then(Value::as_i64)
        .ok_or_else(|| "approval node resolved_at must be an integer".to_string())?;

    let metadata = body
        .get("metadata")
        .ok_or_else(|| "approval node missing metadata".to_string())?;
    let nonce = metadata
        .get("challenge_nonce")
        .and_then(Value::as_str)
        .ok_or_else(|| "approval metadata missing challenge_nonce".to_string())?;
    let challenge = pending
        .get(nonce)
        .ok_or_else(|| "approval challenge_nonce is unknown, expired, or consumed".to_string())?;
    if challenge.principal != caller {
        return Err("approval challenge belongs to a different principal".into());
    }
    if now_ms > challenge.expires_at_ms || resolved_at > challenge.expires_at_ms {
        return Err("approval challenge has expired".into());
    }

    let recomputed = compute_action_digest(caller, canon_args, nonce);
    let meta_digest = metadata
        .get("action_digest_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| "approval metadata missing action_digest_sha256".to_string())?;
    if meta_digest != recomputed || challenge.action_digest_sha256 != recomputed {
        return Err("approval action_digest_sha256 does not match requested call".into());
    }

    require_str_eq(body, "title", &challenge.canonical_title)?;
    require_str_eq(body, "prompt", &challenge.canonical_prompt)?;
    if canonical_json_string(metadata) != canonical_json_string(&challenge.canonical_metadata) {
        return Err("approval metadata does not match canonical challenge metadata".into());
    }
    Ok((resolved_by.to_string(), challenge))
}

fn verify_approval_events(
    store: &Store,
    node: &Node,
    approval_id: &str,
    resolved_by: &str,
    challenge: &ApprovalChallenge,
) -> Result<Result<(), String>, String> {
    let target_head = store.head_seq()?;
    let expected_meta = canonical_json_string(&challenge.canonical_metadata);
    let mut cursor = challenge.head_seq_at_issue;
    let mut req_seq: Option<u64> = None;
    let mut resolved_ok = false;

    for _ in 0..MAX_EVENT_PAGES {
        if cursor >= target_head {
            break;
        }
        let page = store.events_since(cursor, Some(EVENT_PAGE_LIMIT))?;
        if page.is_empty() {
            cursor = cursor
                .saturating_add(EVENT_PAGE_LIMIT as u64)
                .min(target_head);
            continue;
        }
        let mut last_seq = cursor;
        for ev in &page {
            if ev.seq > last_seq {
                last_seq = ev.seq;
            }
            if ev.target != approval_id {
                continue;
            }
            if ev.kind == EVENT_DECISION_REQUESTED
                && ev.actor == node.owner
                && ev.payload.get("title").and_then(Value::as_str)
                    == Some(challenge.canonical_title.as_str())
                && ev.payload.get("prompt").and_then(Value::as_str)
                    == Some(challenge.canonical_prompt.as_str())
                && is_approve_deny_options(ev.payload.get("options"))
                && decision_requested_handles_match(
                    node.body.get(OPTIONAL_HANDLES_KEY),
                    ev.payload.get(OPTIONAL_HANDLES_KEY),
                    approval_id,
                )
                && ev
                    .payload
                    .get("metadata")
                    .is_some_and(|m| canonical_json_string(m) == expected_meta)
            {
                req_seq.get_or_insert(ev.seq);
            } else if ev.kind == EVENT_DECISION_RESOLVED
                && req_seq.is_some_and(|rs| ev.seq > rs)
                && is_human_principal(&ev.actor)
                && ev.actor == resolved_by
                && ev.payload.get("cancelled").and_then(Value::as_bool) == Some(false)
                && ev.payload.get("answer").and_then(Value::as_str) == Some(ANSWER_APPROVE)
                && ev
                    .payload
                    .get("resolved_at")
                    .and_then(Value::as_i64)
                    .is_some_and(|ts| ts <= challenge.expires_at_ms)
            {
                resolved_ok = true;
            }
        }
        if resolved_ok {
            return Ok(Ok(()));
        }
        if last_seq <= cursor {
            return Err("Store events_since cursor failed to advance".into());
        }
        cursor = last_seq;
    }

    Ok(if resolved_ok {
        Ok(())
    } else if cursor < target_head {
        Err("approval event scan exceeded bounded page limit; failing closed".into())
    } else if req_seq.is_none() {
        Err("missing matching decision.requested Store event for approval_id".into())
    } else {
        Err("missing matching human decision.resolved Store event for approval_id".into())
    })
}

fn require_str_eq(body: &Map<String, Value>, key: &str, expected: &str) -> Result<(), String> {
    if body.get(key).and_then(Value::as_str) == Some(expected) {
        Ok(())
    } else {
        Err(format!("approval node field '{key}' mismatch"))
    }
}

fn is_approve_deny_options(val: Option<&Value>) -> bool {
    val.and_then(Value::as_array).is_some_and(|arr| {
        arr.len() == 2
            && arr[0].as_str() == Some(ANSWER_APPROVE)
            && arr[1].as_str() == Some(ANSWER_DENY)
    })
}

fn is_canonical_approval_handles(val: &Value, caller: &str) -> bool {
    val.as_array().is_some_and(|arr| {
        arr.len() == 2
            && arr[0].as_str() == Some(ROLE_HUMAN_HANDLE)
            && arr[1].as_str() == Some(caller)
    })
}

fn decision_requested_handles_match(
    body_handles: Option<&Value>,
    event_handles: Option<&Value>,
    approval_id: &str,
) -> bool {
    let Some(bh) = body_handles else {
        return true;
    };
    let (Some(b_arr), Some(e_arr)) = (bh.as_array(), event_handles.and_then(Value::as_array))
    else {
        return false;
    };
    if e_arr == b_arr {
        return true;
    }
    let node_handle = format!("node:{approval_id}");
    e_arr.len() == b_arr.len() + 1
        && e_arr[..b_arr.len()] == b_arr[..]
        && e_arr.last().and_then(Value::as_str) == Some(node_handle.as_str())
}

async fn read_store_clock(store_source: &NetGrantResolver) -> (u64, i64, bool) {
    if store_source.has_store_source() {
        let resolver = store_source.clone();
        let fut = tokio::task::spawn_blocking(move || {
            resolver.with_store_blocking(|st| Ok((st.head_seq()?, st.now_ms())))
        });
        if let Ok(Ok(Ok(Some((seq, now))))) = tokio::time::timeout(STORE_READ_TIMEOUT, fut).await {
            return (seq, now, true);
        }
    }
    (0, wall_now_ms(), false)
}

fn wall_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn record_pending(st: &mut ApprovalState, challenge: ApprovalChallenge) {
    let nonce = challenge.challenge_nonce.clone();
    st.order.retain(|n| n != &nonce);
    while st.pending.len() >= MAX_PENDING_CHALLENGES {
        if let Some(oldest) = st.order.pop_front() {
            st.pending.remove(&oldest);
        } else {
            break;
        }
    }
    st.order.push_back(nonce.clone());
    st.pending.insert(nonce, challenge);
}

fn prune_pending(st: &mut ApprovalState, now_ms: i64) {
    st.pending.retain(|_, ch| ch.expires_at_ms >= now_ms);
    st.order.retain(|n| st.pending.contains_key(n));
}

fn merge_ledger(dst: &mut ConsumedLedger, src: ConsumedLedger) {
    for (k, v) in src.approval_ids {
        dst.approval_ids
            .entry(k)
            .and_modify(|cur| *cur = (*cur).max(v))
            .or_insert(v);
    }
    for (k, v) in src.nonces {
        dst.nonces
            .entry(k)
            .and_modify(|cur| *cur = (*cur).max(v))
            .or_insert(v);
    }
}

fn prune_ledger(ledger: &mut ConsumedLedger, now_ms: i64) {
    ledger.approval_ids.retain(|_, &mut exp| exp >= now_ms);
    ledger.nonces.retain(|_, &mut exp| exp >= now_ms);
    cap_map(&mut ledger.approval_ids, MAX_CONSUMED_ENTRIES);
    cap_map(&mut ledger.nonces, MAX_CONSUMED_ENTRIES);
}

fn cap_map(map: &mut BTreeMap<String, i64>, max_len: usize) {
    while map.len() > max_len {
        let oldest = map
            .iter()
            .min_by_key(|(_, &exp)| exp)
            .map(|(k, _)| k.clone());
        if let Some(k) = oldest {
            map.remove(&k);
        } else {
            break;
        }
    }
}

fn ledger_path(state_dir: &Path) -> PathBuf {
    state_dir.join("computer").join(LEDGER_FILENAME)
}

fn load_ledger(path: &Path) -> Result<ConsumedLedger, String> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ConsumedLedger::default()),
        Err(e) => return Err(format!("stat consumed approvals ledger: {e}")),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("refusing symlinked or non-regular consumed approvals ledger".into());
    }
    if meta.len() > MAX_LEDGER_BYTES {
        return Err("consumed approvals ledger exceeds 1 MiB limit".into());
    }
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(
            (nix::fcntl::OFlag::O_NOFOLLOW | nix::fcntl::OFlag::O_NONBLOCK).bits(),
        );
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("open consumed approvals ledger: {e}"))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("fstat consumed approvals ledger: {e}"))?;
    if !fmeta.is_file() {
        return Err("refusing non-regular consumed approvals ledger".into());
    }
    let mut buf = Vec::new();
    file.take(MAX_LEDGER_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read consumed approvals ledger: {e}"))?;
    if buf.len() as u64 > MAX_LEDGER_BYTES {
        return Err("consumed approvals ledger exceeds 1 MiB limit".into());
    }
    serde_json::from_slice(&buf).map_err(|e| format!("parse consumed approvals ledger: {e}"))
}

fn save_ledger_atomic(state_dir: &Path, ledger: &ConsumedLedger) -> Result<(), String> {
    let dir = state_dir.join("computer");
    create_dir_0700(&dir)?;
    let target = dir.join(LEDGER_FILENAME);
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        if meta.file_type().is_symlink() {
            return Err("refusing to overwrite symlinked consumed approvals ledger".into());
        }
    }
    let bytes = serde_json::to_vec(ledger)
        .map_err(|e| format!("serialize consumed approvals ledger: {e}"))?;
    let tmp = dir.join(format!(".{LEDGER_FILENAME}.{}.tmp", generate_nonce()));
    write_file_0600_new(&tmp, &bytes)?;
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("persist consumed approvals ledger: {e}"));
    }
    Ok(())
}

fn approval_err(msg: &str) -> String {
    format!("{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: {msg}")
}

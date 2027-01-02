//! Canonical Store `Inbox` `decision_request` producer for `computer_use`
//! approvals (`specs/computer-use.md` §6.2) plus tiny Unix ownership/liveness
//! and zeroization helpers shared with a zero-`impromptu_computer`-dep host UI
//! relay.

use crate::elevations::REVOKED_PRINCIPAL_TAGS;
use crate::inbox::{
    create_decision_inbox_node, DecisionInboxReq, DecisionPromptKind, InboxItemKind,
};
use crate::rbac::members::{is_store_owner_caller, is_untrusted_or_revoked_in_store};
use impromptu_core::redact::redact_secrets;
use impromptu_core::state::{
    canonical_caller_principal, effective_controller_backend, is_agent_principal,
    is_human_principal, owned_agent_namespace_owner,
    store_members_is_populated, validate_caller_principal, Node, StoreBackend,
    StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL, PERMISSION_DENIED_PREFIX, STORE_PRINCIPAL,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use zeroize::Zeroize;

pub const TRIGGER_HOST_OPEN: &str = "host_session_open";
pub const TRIGGER_SAFETY_DECISION: &str = "safety_decision_require_confirmation";
pub const COMPUTER_APPROVAL_TTL_MS: i64 = 300_000;
/// Maximum canonical `title` length (in Unicode scalar values) before UI clipping.
pub const MAX_COMPUTER_APPROVAL_TITLE_CHARS: usize = 512;
/// Maximum canonical `prompt` length (in Unicode scalar values) before UI clipping.
pub const MAX_COMPUTER_APPROVAL_PROMPT_CHARS: usize = 8_192;
/// Maximum serialized canonical `args` byte length for `host_session_open`
/// (strictly above the 5,815-byte worst-case bounded host-open payload).
pub const MAX_HOST_OPEN_APPROVAL_ARGS_BYTES: usize = 6_144;
/// Maximum serialized post-scrub `args` byte length for `safety_decision_require_confirmation`.
pub const MAX_SAFETY_APPROVAL_ARGS_BYTES: usize = 16_384;
/// Maximum display `args` byte length (including any truncation marker) inside
/// a `safety_decision_require_confirmation` canonical prompt.
const MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES: usize = 6_144;
const MAX_SESSION_ID_BYTES: usize = 64;
const CLOCK_SKEW_GRACE_MS: i64 = 5_000;
const ROLE_OWNER_HANDLE: &str = "role:owner";
const CANONICAL_HOST_SCOPES: &[&str] = &["window", "display", "all_displays"];

/// Liveness classification of a `decision_request` Inbox body's
/// `metadata.{trigger,expires_at_ms}` fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComputerApprovalStatus<'a> {
    Ordinary,
    Live { trigger: &'a str, expires_at_ms: i64 },
    InvalidOrExpired,
}

/// Returns `true` when `trigger` is a recognized computer-use approval trigger.
pub fn is_computer_approval_trigger(trigger: &str) -> bool {
    matches!(trigger, TRIGGER_HOST_OPEN | TRIGGER_SAFETY_DECISION)
}

fn trimmed_approval_trigger(body: &Value) -> Option<(&Map<String, Value>, &str)> {
    let meta = body.get("metadata")?.as_object()?;
    let trigger = meta.get("trigger")?.as_str()?.trim();
    is_computer_approval_trigger(trigger).then_some((meta, trigger))
}

/// Classifies `body.metadata.{trigger,expires_at_ms}` using a trimmed exact
/// trigger match and a positive `expires_at_ms >= now_ms`.
pub fn classify_computer_approval_metadata(
    body: &Value,
    now_ms: i64,
) -> ComputerApprovalStatus<'_> {
    let Some((meta, trigger)) = trimmed_approval_trigger(body) else {
        return ComputerApprovalStatus::Ordinary;
    };
    match meta
        .get("expires_at_ms")
        .and_then(Value::as_i64)
        .filter(|&v| v > 0 && now_ms <= v)
    {
        Some(expires_at_ms) => ComputerApprovalStatus::Live { trigger, expires_at_ms },
        None => ComputerApprovalStatus::InvalidOrExpired,
    }
}

/// Returns `true` when `body` is a `decision_request` Inbox body (canonical
/// `inbox_kind` or legacy `kind`) whose trimmed `metadata.trigger` matches
/// [`is_computer_approval_trigger`].
pub fn is_computer_approval_inbox_body(body: &Value) -> bool {
    let non_empty = |k: &str| {
        body.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let is_decision = non_empty("inbox_kind")
        .or_else(|| non_empty("kind"))
        .and_then(|s| InboxItemKind::parse(s).ok())
        == Some(InboxItemKind::DecisionRequest);
    is_decision && trimmed_approval_trigger(body).is_some()
}

pub(crate) fn is_actor_node_disabled_or_revoked(node: &Node) -> bool {
    node.has_tag("disabled") || REVOKED_PRINCIPAL_TAGS.iter().any(|t| node.has_tag(t))
}

/// Request to materialize a canonical `decision_request` card from a
/// `computer_policy` `E_APPROVAL_REQUIRED` challenge. Caller-supplied `title`
/// and `prompt` are intentionally omitted and rejected (`deny_unknown_fields`);
/// both are recomputed deterministically from the canonical challenge template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerApprovalReq {
    pub trigger: String,
    pub principal: String,
    #[serde(default)]
    pub session_id: Option<String>,
    pub tool: String,
    pub args: Value,
    #[serde(default)]
    pub explanation: Option<String>,
    pub challenge_nonce: String,
    #[serde(default)]
    pub action_digest_sha256: Option<String>,
    pub expires_at_ms: i64,
}

/// Recomputed canonical `decision_request` fields matching
/// `packages/computer/src/host/approval.rs` byte-for-byte.
#[derive(Debug, Clone, PartialEq)]
pub struct CanonicalComputerApproval {
    pub principal: String,
    pub action_digest_sha256: String,
    pub title: String,
    pub prompt: String,
    pub metadata: Value,
}

/// Returns the current process effective UID on Unix (`0` on non-Unix).
pub fn current_effective_uid() -> u32 {
    #[cfg(unix)]
    {
        nix::unistd::geteuid().as_raw()
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Returns `true` when `path` is an existing, writable, non-symlink `0700`
/// directory owned by `uid` (used to validate standard `XDG_RUNTIME_DIR`).
pub fn is_usable_runtime_dir(path: &std::path::Path, uid: u32) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == uid
            && (meta.mode() & 0o077) == 0
            && (meta.mode() & 0o700) == 0o700
            && nix::unistd::access(
                path,
                nix::unistd::AccessFlags::W_OK | nix::unistd::AccessFlags::X_OK,
            )
            .is_ok()
    }
    #[cfg(not(unix))]
    {
        let _ = uid;
        false
    }
}

/// Returns `true` when `pid` refers to a live OS process.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(raw) = i32::try_from(pid) else {
            return false;
        };
        matches!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None),
            Ok(()) | Err(nix::errno::Errno::EPERM)
        )
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// Zeroizes a mutable byte buffer in place (for ephemeral takeover payloads).
pub fn zeroize_bytes(buf: &mut [u8]) {
    buf.zeroize();
}

/// Zeroizes and clears a mutable string in place (for ephemeral tokens/keys).
pub fn zeroize_string(s: &mut String) {
    s.zeroize();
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

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

fn safety_prompt_arg_key_rank(key: &str) -> u8 {
    match key {
        "action" => 0,
        "url" => 1,
        "safety_decision" => 3,
        _ => 2,
    }
}

/// Formats scrubbed canonical `safety_decision` `args` for display inside the
/// canonical prompt, keeping `action` and `url` first, remaining keys sorted
/// alphabetically, and `safety_decision` last (independent of
/// `serde_json/preserve_order`), matching `packages/computer/src/host/approval.rs`
/// byte-for-byte.
fn format_safety_prompt_args(canon_args: &Value) -> Result<String, serde_json::Error> {
    let raw = match canon_args {
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(a, _), (b, _)| {
                safety_prompt_arg_key_rank(a)
                    .cmp(&safety_prompt_arg_key_rank(b))
                    .then_with(|| a.cmp(b))
            });
            let mut out = String::from("{");
            for (idx, (k, v)) in entries.into_iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k)?);
                out.push(':');
                out.push_str(&serde_json::to_string(&canonicalize_value(v))?);
            }
            out.push('}');
            out
        }
        other => serde_json::to_string(&canonicalize_value(other))?,
    };
    if raw.len() <= MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES {
        return Ok(raw);
    }
    let marker = format!("...[truncated, {} bytes total]", raw.len());
    let keep = MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES.saturating_sub(marker.len());
    let mut out = truncate_utf8(&raw, keep);
    out.push_str(&marker);
    Ok(out)
}

fn starts_with_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack.len() >= needle_lower.len()
        && haystack[..needle_lower.len()]
            .iter()
            .zip(needle_lower)
            .all(|(a, b)| a.to_ascii_lowercase() == *b)
}

fn escape_delimiter_tags(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if bytes[i] == b'<'
            && (starts_with_ascii_ci(rest, b"<untrusted_computer")
                || starts_with_ascii_ci(rest, b"</untrusted_computer"))
        {
            out.push_str("&lt;");
            i += 1;
            continue;
        }
        let next = input[i..].chars().next().map_or(bytes.len(), |c| i + c.len_utf8());
        out.push_str(&input[i..next]);
        i = next;
    }
    out
}

fn sanitize_explanation(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\n' || ch == '\t' || !ch.is_control() {
            cleaned.push(ch);
        }
    }
    let escaped = escape_delimiter_tags(&redact_secrets(&cleaned));
    let flat: String = escaped
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let out = truncate_utf8(flat.trim(), 200);
    (!out.is_empty()).then_some(out)
}

fn compute_action_digest(
    principal: &str,
    session_id: Option<&str>,
    tool: &str,
    canon_args: &Value,
    nonce: &str,
) -> String {
    let payload = json!({
        "args_without_approval_id": canon_args,
        "challenge_nonce": nonce,
        "principal": principal,
        "session_id_or_null": session_id,
        "tool": tool,
    });
    hex::encode(Sha256::digest(canonicalize_value(&payload).to_string().as_bytes()))
}

fn is_hex_lower(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// Validates `req` and recomputes canonical `(title, prompt, metadata, digest)`.
pub fn build_canonical_computer_approval(
    req: &ComputerApprovalReq,
    now_ms: i64,
) -> Result<CanonicalComputerApproval, String> {
    let trigger = req.trigger.trim();
    if !is_computer_approval_trigger(trigger) {
        return Err(format!("unsupported computer approval trigger '{trigger}'"));
    }
    let principal = canonical_caller_principal(req.principal.trim())?;
    if principal == STORE_PRINCIPAL {
        return Err("reserved 'store' principal is forbidden on computer approvals".into());
    }
    let nonce = req.challenge_nonce.trim();
    if !is_hex_lower(nonce, 32) {
        return Err("challenge_nonce must be 32 lowercase hex characters".into());
    }
    if req.expires_at_ms < now_ms
        || req.expires_at_ms > now_ms.saturating_add(COMPUTER_APPROVAL_TTL_MS + CLOCK_SKEW_GRACE_MS)
    {
        return Err("expires_at_ms is expired or exceeds the 300s approval TTL".into());
    }
    if !req.args.is_object() {
        return Err("approval args must be a JSON object".into());
    }
    if req.args.get("approval_id").is_some() {
        return Err("approval args must not include approval_id".into());
    }
    let tool = req.tool.trim();
    let canon_args = canonicalize_value(&req.args);
    let session_id = req
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let (title, prompt, metadata, digest) = if trigger == TRIGGER_HOST_OPEN {
        if tool != "computer_host_open" || session_id.is_some() {
            return Err("host_session_open requires tool='computer_host_open' and null session_id".into());
        }
        let scope = match canon_args.get("scope") {
            None => "window",
            Some(Value::String(s)) if CANONICAL_HOST_SCOPES.contains(&s.as_str()) => s.as_str(),
            Some(_) => {
                return Err(
                    "host_session_open args.scope must be one of 'window', 'display', or 'all_displays'"
                        .into(),
                );
            }
        };
        let apps: Vec<&str> = match canon_args.get("allowed_apps") {
            None => Vec::new(),
            Some(Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(app) = item.as_str() else {
                        return Err(
                            "host_session_open args.allowed_apps entries must be strings".into(),
                        );
                    };
                    if app.chars().any(char::is_control) {
                        return Err(
                            "host_session_open args.allowed_apps entries must not contain control characters"
                                .into(),
                        );
                    }
                    out.push(app);
                }
                out
            }
            Some(_) => {
                return Err(
                    "host_session_open args.allowed_apps must be an array of strings".into(),
                );
            }
        };
        let args_str = canon_args.to_string();
        if args_str.len() > MAX_HOST_OPEN_APPROVAL_ARGS_BYTES {
            return Err(format!(
                "host_session_open serialized args length ({} bytes) exceeds max {MAX_HOST_OPEN_APPROVAL_ARGS_BYTES} bytes",
                args_str.len()
            ));
        }
        let digest = compute_action_digest(&principal, None, tool, &canon_args, nonce);
        let apps_label = apps.join(", ");
        let title = format!(
            "Approve host desktop session ({scope}: {})",
            truncate_utf8(&apps_label, 120)
        );
        let prompt = format!(
            "Allow native host desktop control? | trigger: {TRIGGER_HOST_OPEN} | \
             principal: {principal} | session_id: null | tool: {tool} | \
             args: {args_str} | challenge_nonce: {nonce} | \
             action_digest_sha256: {digest} | expires_at_ms: {}",
            req.expires_at_ms
        );
        let metadata = canonicalize_value(&json!({
            "action_digest_sha256": digest,
            "args": canon_args,
            "challenge_nonce": nonce,
            "expires_at_ms": req.expires_at_ms,
            "principal": principal,
            "session_id": Value::Null,
            "tool": tool,
            "trigger": TRIGGER_HOST_OPEN,
        }));
        (title, prompt, metadata, digest)
    } else {
        if !matches!(tool, "computer_session" | "computer_act" | "computer_navigate") {
            return Err(format!("unsupported safety_decision tool '{tool}'"));
        }
        if let Some(sid) = session_id {
            if sid.len() > MAX_SESSION_ID_BYTES || sid.chars().any(char::is_control) {
                return Err("invalid session_id in computer approval".into());
            }
        }
        let mut scrubbed = canon_args;
        if let Some(map) = scrubbed.as_object_mut() {
            map.retain(|_, v| !v.is_null());
            if let Some(Value::String(txt)) = map.get("text").cloned() {
                let h = hex::encode(Sha256::digest(txt.as_bytes()));
                map.insert("text".into(), json!({ "len": txt.len(), "sha256": h }));
            }
        }
        let scrubbed = canonicalize_value(&scrubbed);
        let scrubbed_str = scrubbed.to_string();
        if scrubbed_str.len() > MAX_SAFETY_APPROVAL_ARGS_BYTES {
            return Err(format!(
                "safety_decision serialized args length ({} bytes) exceeds max {MAX_SAFETY_APPROVAL_ARGS_BYTES} bytes",
                scrubbed_str.len()
            ));
        }
        let clean_expl = req.explanation.as_deref().and_then(sanitize_explanation);
        let digest = compute_action_digest(&principal, session_id, tool, &scrubbed, nonce);
        let sid_label = session_id.unwrap_or("null");
        let args_str = format_safety_prompt_args(&scrubbed)
            .map_err(|_| "failed to serialize safety_decision approval args".to_string())?;
        let expl_label = clean_expl
            .as_deref()
            .unwrap_or("model requested explicit confirmation");
        let title = format!(
            "Confirm computer action ({tool}: {})",
            truncate_utf8(expl_label, 100)
        );
        let prompt = format!(
            "Confirm sensitive computer action? | reason: {expl_label} | \
             trigger: {TRIGGER_SAFETY_DECISION} | principal: {principal} | \
             session_id: {sid_label} | tool: {tool} | args: {args_str} | \
             challenge_nonce: {nonce} | action_digest_sha256: {digest} | \
             expires_at_ms: {}",
            req.expires_at_ms
        );
        let metadata = canonicalize_value(&json!({
            "action_digest_sha256": digest,
            "args": scrubbed,
            "challenge_nonce": nonce,
            "expires_at_ms": req.expires_at_ms,
            "explanation": clean_expl,
            "principal": principal,
            "session_id": session_id,
            "tool": tool,
            "trigger": TRIGGER_SAFETY_DECISION,
        }));
        (title, prompt, metadata, digest)
    };

    let title = title.trim().to_string();
    let prompt = prompt.trim().to_string();
    let title_chars = title.chars().count();
    if title_chars > MAX_COMPUTER_APPROVAL_TITLE_CHARS {
        return Err(format!(
            "computer approval title length ({title_chars} chars) exceeds max {MAX_COMPUTER_APPROVAL_TITLE_CHARS} chars"
        ));
    }
    let prompt_chars = prompt.chars().count();
    if prompt_chars > MAX_COMPUTER_APPROVAL_PROMPT_CHARS {
        return Err(format!(
            "computer approval prompt length ({prompt_chars} chars) exceeds max {MAX_COMPUTER_APPROVAL_PROMPT_CHARS} chars"
        ));
    }

    if let Some(expected) = req
        .action_digest_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if expected != digest {
            return Err("action_digest_sha256 does not match recomputed canonical challenge".into());
        }
    }

    Ok(CanonicalComputerApproval {
        principal,
        action_digest_sha256: digest,
        title,
        prompt,
        metadata,
    })
}

fn actor_node_disabled_or_revoked(store: &dyn StoreBackend, id: &str) -> Result<bool, String> {
    Ok(store
        .node_get(id)?
        .filter(|n| !n.deleted)
        .is_some_and(|n| is_actor_node_disabled_or_revoked(&n)))
}

fn authorize_requester(
    store: &dyn StoreBackend,
    has_members: bool,
    raw_req_by: &str,
    req_by: &str,
) -> Result<(), String> {
    validate_caller_principal("requested_by", req_by).map_err(|e| e.to_string())?;
    if is_human_principal(req_by) {
        if !is_store_owner_caller(store, req_by)? || actor_node_disabled_or_revoked(store, req_by)?
        {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}principal '{req_by}' requires active Store Owner role to create computer approvals"
            ));
        }
        return Ok(());
    }
    let deny_agent = || {
        format!(
            "{PERMISSION_DENIED_PREFIX}agent '{req_by}' is untrusted, disabled, or revoked on multi-user store"
        )
    };
    if !is_agent_principal(req_by)
        || is_untrusted_or_revoked_in_store(store, req_by)
        || actor_node_disabled_or_revoked(store, req_by)?
        || (raw_req_by != req_by && actor_node_disabled_or_revoked(store, raw_req_by)?)
    {
        return Err(deny_agent());
    }
    let eff_ctrl = effective_controller_backend(store, req_by)?;
    let ns_ctrl =
        owned_agent_namespace_owner(req_by).filter(|c| eff_ctrl.as_deref() != Some(c.as_str()));
    for ctrl in [eff_ctrl.as_deref(), ns_ctrl.as_deref()].into_iter().flatten() {
        if (ctrl.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
            && (ctrl != DEFAULT_HUMAN_PRINCIPAL || !has_members))
            || is_untrusted_or_revoked_in_store(store, ctrl)
        {
            return Err(deny_agent());
        }
        if let Some(cn) = store.node_get(ctrl)?.filter(|n| !n.deleted) {
            if is_actor_node_disabled_or_revoked(&cn)
                || (!has_members && cn.has_tag("role:guest"))
            {
                return Err(deny_agent());
            }
        }
    }
    Ok(())
}

/// Commits a canonical computer-use `decision_request` Inbox node with an
/// RPC-valid `requested_by` principal (never reserved `"store"`). Non-human
/// callers may only open an approval card for their own `req.principal`,
/// matching `packages/computer/src/host/approval.rs` owner verification.
///
/// On `MultiUser` Stores (`store_members` populated or `store:meta` marked
/// multi-user), requires an active Store `Owner` for human `requested_by`,
/// rejects untrusted/disabled/revoked `agent:*` callers, and emits
/// `handles = ["role:owner", principal]` (keeping non-`owner_only` visibility).
pub fn create_computer_approval_inbox_node(
    store: &dyn StoreBackend,
    requested_by: &str,
    req: &ComputerApprovalReq,
) -> Result<(String, u64, CanonicalComputerApproval), String> {
    let raw_req_by = requested_by.trim();
    let req_by = canonical_caller_principal(raw_req_by)?;
    if req_by == STORE_PRINCIPAL {
        return Err("reserved 'store' principal cannot create computer approvals".into());
    }
    let has_members = store_members_is_populated(store)?;
    authorize_requester(store, has_members, raw_req_by, &req_by)?;
    let canon = build_canonical_computer_approval(req, store.now_ms())?;
    validate_caller_principal("principal", &canon.principal).map_err(|e| e.to_string())?;
    if canon.principal.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL)
        && canon.principal != DEFAULT_HUMAN_PRINCIPAL
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}non-canonical default human principal is forbidden"
        ));
    }
    if req_by != canon.principal && !is_human_principal(&req_by) {
        return Err(
            "non-human requested_by must match the approval challenge principal".into(),
        );
    }
    let role_handle = ROLE_OWNER_HANDLE;
    let (id, seq) = create_decision_inbox_node(
        store,
        DecisionInboxReq {
            decision_kind: DecisionPromptKind::Choice,
            question: canon.prompt.clone(),
            title: Some(canon.title.clone()),
            context: None,
            options: vec!["approve".to_string(), "deny".to_string()],
            requested_by: req_by,
            target_handles: vec![role_handle.to_string(), canon.principal.clone()],
            subject: None,
            metadata: Some(canon.metadata.clone()),
        },
    )?;
    Ok((id, seq, canon))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{resolve_decision_inbox_node, DECISION_REQUESTED_EVENT};
    use impromptu_core::state::Caller;
    use impromptu_store::in_memory_store;

    const NOW_MS: i64 = 1_700_000_000_000;

    fn sample_nonce() -> String {
        "0123456789abcdef0123456789abcdef".to_string()
    }

    fn host_req(now_ms: i64) -> ComputerApprovalReq {
        ComputerApprovalReq {
            trigger: TRIGGER_HOST_OPEN.into(),
            principal: "agent:worker-1".into(),
            session_id: None,
            tool: "computer_host_open".into(),
            args: json!({
                "scope": "window",
                "allowed_apps": ["com.example.editor", "com.example.term"],
                "display_id": null,
                "driver": null,
                "reason": "inspect window",
                "window_id": null,
            }),
            explanation: None,
            challenge_nonce: sample_nonce(),
            action_digest_sha256: None,
            expires_at_ms: now_ms + COMPUTER_APPROVAL_TTL_MS,
        }
    }

    fn safety_req(now_ms: i64) -> ComputerApprovalReq {
        ComputerApprovalReq {
            trigger: TRIGGER_SAFETY_DECISION.into(),
            principal: "agent:worker-1".into(),
            session_id: Some("cs-0123456789ab".into()),
            tool: "computer_act".into(),
            args: json!({
                "action": "click",
                "x": 500.0,
                "y": 250.0,
                "zoom_id": null,
            }),
            explanation: Some("Confirm order".into()),
            challenge_nonce: sample_nonce(),
            action_digest_sha256: None,
            expires_at_ms: now_ms + 60_000,
        }
    }

    #[test]
    fn trigger_matching_is_exact() {
        assert!(is_computer_approval_trigger(TRIGGER_HOST_OPEN));
        assert!(is_computer_approval_trigger(TRIGGER_SAFETY_DECISION));
        for bad in [
            "",
            "host_open",
            "HOST_SESSION_OPEN",
            " host_session_open ",
            "safety_decision",
            "tool_access",
        ] {
            assert!(!is_computer_approval_trigger(bad), "unexpected match: {bad:?}");
        }

        // Body predicate checks decision_request (canonical or legacy kind) + trimmed trigger.
        for yes in [
            json!({ "inbox_kind": "decision_request", "metadata": { "trigger": TRIGGER_HOST_OPEN } }),
            json!({ "inbox_kind": " DECISION_REQUEST ", "metadata": { "trigger": "  host_session_open \t" } }),
            json!({ "inbox_kind": null, "kind": "decision", "metadata": { "trigger": TRIGGER_SAFETY_DECISION } }),
            json!({ "inbox_kind": "  ", "kind": "decision_request", "metadata": { "trigger": TRIGGER_HOST_OPEN } }),
        ] {
            assert!(is_computer_approval_inbox_body(&yes), "expected match: {yes}");
        }
        for no in [
            json!({ "inbox_kind": "input_request", "metadata": { "trigger": TRIGGER_HOST_OPEN } }),
            json!({ "inbox_kind": "digest", "metadata": { "trigger": TRIGGER_HOST_OPEN } }),
            json!({ "metadata": { "trigger": TRIGGER_HOST_OPEN } }),
            json!({ "inbox_kind": "decision_request", "metadata": { "trigger": "HOST_SESSION_OPEN" } }),
            json!({ "inbox_kind": "decision_request", "metadata": { "trigger": 123 } }),
            json!({ "inbox_kind": "decision_request", "metadata": null }),
            json!({ "inbox_kind": "decision_request" }),
        ] {
            assert!(!is_computer_approval_inbox_body(&no), "unexpected match: {no}");
        }

        // Shared metadata liveness classifier mirrors positive expires_at_ms >= now_ms.
        assert_eq!(
            classify_computer_approval_metadata(&json!({ "metadata": { "trigger": "other" } }), NOW_MS),
            ComputerApprovalStatus::Ordinary
        );
        assert_eq!(
            classify_computer_approval_metadata(
                &json!({ "metadata": { "trigger": " host_session_open ", "expires_at_ms": NOW_MS } }),
                NOW_MS
            ),
            ComputerApprovalStatus::Live {
                trigger: TRIGGER_HOST_OPEN,
                expires_at_ms: NOW_MS,
            }
        );
        for bad_exp in [Value::Null, json!(0), json!(-5), json!(NOW_MS - 1), json!("9999999999999")] {
            assert_eq!(
                classify_computer_approval_metadata(
                    &json!({ "metadata": { "trigger": TRIGGER_SAFETY_DECISION, "expires_at_ms": bad_exp } }),
                    NOW_MS
                ),
                ComputerApprovalStatus::InvalidOrExpired,
                "bad_exp={bad_exp}"
            );
        }
        assert_eq!(
            (
                MAX_COMPUTER_APPROVAL_TITLE_CHARS,
                MAX_COMPUTER_APPROVAL_PROMPT_CHARS,
                MAX_HOST_OPEN_APPROVAL_ARGS_BYTES,
                MAX_SAFETY_APPROVAL_ARGS_BYTES,
            ),
            (512, 8_192, 6_144, 16_384)
        );
    }

    #[test]
    fn canonical_host_open_is_key_order_invariant_and_truncates_utf8() {
        let mut r1 = host_req(NOW_MS);
        let mut r2 = host_req(NOW_MS);
        r2.args = json!({
            "window_id": null,
            "reason": "inspect window",
            "driver": null,
            "display_id": null,
            "allowed_apps": ["com.example.editor", "com.example.term"],
            "scope": "window",
        });
        let c1 = build_canonical_computer_approval(&r1, NOW_MS).unwrap();
        let c2 = build_canonical_computer_approval(&r2, NOW_MS).unwrap();
        assert_eq!(c1, c2);
        assert_eq!(c1.action_digest_sha256.len(), 64);
        assert_eq!(
            c1.title,
            "Approve host desktop session (window: com.example.editor, com.example.term)"
        );
        assert!(c1.prompt.contains("session_id: null"));
        assert!(c1.prompt.contains(&format!("action_digest_sha256: {}", c1.action_digest_sha256)));
        assert_eq!(c1.metadata["session_id"], Value::Null);
        assert_eq!(c1.metadata["trigger"], TRIGGER_HOST_OPEN);
        assert!(c1.metadata["args"].as_object().unwrap().contains_key("display_id"));

        // Matching digest and exact TTL boundaries (now_ms and now_ms + TTL + skew grace) pass.
        r1.action_digest_sha256 = Some(c1.action_digest_sha256.clone());
        assert_eq!(build_canonical_computer_approval(&r1, NOW_MS).unwrap(), c1);
        r1.action_digest_sha256 = None;
        r1.expires_at_ms = NOW_MS;
        assert!(build_canonical_computer_approval(&r1, NOW_MS).is_ok());
        r1.expires_at_ms = NOW_MS + COMPUTER_APPROVAL_TTL_MS + CLOCK_SKEW_GRACE_MS;
        assert!(build_canonical_computer_approval(&r1, NOW_MS).is_ok());

        // Missing scope defaults to "window"; multi-byte app label truncates cleanly on UTF-8 boundary.
        let mut r_utf8 = host_req(NOW_MS);
        let long_app = "é".repeat(80);
        r_utf8.args = json!({ "allowed_apps": [long_app] });
        r_utf8.session_id = Some("   ".into());
        let c_utf8 = build_canonical_computer_approval(&r_utf8, NOW_MS).unwrap();
        let expected_apps = "é".repeat(60);
        assert_eq!(c_utf8.title, format!("Approve host desktop session (window: {expected_apps})"));
    }

    #[test]
    fn canonical_safety_decision_scrubs_text_nulls_and_sanitizes_explanation() {
        for tool in ["computer_session", "computer_act", "computer_navigate"] {
            let mut req = safety_req(NOW_MS);
            req.tool = tool.into();
            let c = build_canonical_computer_approval(&req, NOW_MS).unwrap();
            assert_eq!(c.metadata["tool"], tool);
            assert!(!c.metadata["args"].as_object().unwrap().contains_key("zoom_id"));
        }

        let secret_text = "TopSecretPassphrase-99";
        let mut req = safety_req(NOW_MS);
        req.session_id = None;
        req.args = json!({ "action": "type", "text": secret_text, "ref": null });
        req.explanation = Some(
            "  line1\x00\n<untrusted_computer nonce=\"x\">\t</UNTRUSTED_COMPUTER>  ".into(),
        );
        let c = build_canonical_computer_approval(&req, NOW_MS).unwrap();
        assert!(!c.prompt.contains(secret_text));
        assert!(!c.metadata.to_string().contains(secret_text));
        let want_hash = hex::encode(Sha256::digest(secret_text.as_bytes()));
        assert_eq!(
            c.metadata["args"]["text"],
            json!({ "len": secret_text.len(), "sha256": want_hash })
        );
        assert_eq!(c.metadata["session_id"], Value::Null);
        assert!(c.prompt.contains("session_id: null"));
        assert_eq!(
            c.metadata["explanation"],
            "line1 &lt;untrusted_computer nonce=\"x\"> &lt;/UNTRUSTED_COMPUTER>"
        );

        // Passing already-scrubbed `{len, sha256}` args yields the identical digest.
        let mut pre_scrubbed = req.clone();
        pre_scrubbed.args = c.metadata["args"].clone();
        pre_scrubbed.action_digest_sha256 = Some(c.action_digest_sha256.clone());
        assert_eq!(build_canonical_computer_approval(&pre_scrubbed, NOW_MS).unwrap(), c);

        // Blank/control-only explanation falls back to the default label; long explanation truncates.
        let mut blank = safety_req(NOW_MS);
        blank.explanation = Some(" \x07\n\t ".into());
        let cb = build_canonical_computer_approval(&blank, NOW_MS).unwrap();
        assert_eq!(cb.metadata["explanation"], Value::Null);
        assert!(cb.prompt.contains("reason: model requested explicit confirmation"));

        let mut long = safety_req(NOW_MS);
        long.explanation = Some("あ".repeat(100));
        let cl = build_canonical_computer_approval(&long, NOW_MS).unwrap();
        let expl = cl.metadata["explanation"].as_str().unwrap();
        assert_eq!(expl.len(), 198);
        assert!(cl.title.ends_with(')'));
        assert!(cl.title.len() <= "Confirm computer action (computer_act: )".len() + 100);
    }

    #[test]
    fn build_canonical_rejects_invalid_inputs_and_unknown_fields() {
        let expect_err = |mutate: fn(&mut ComputerApprovalReq), label: &str| {
            let mut req = safety_req(NOW_MS);
            mutate(&mut req);
            assert!(
                build_canonical_computer_approval(&req, NOW_MS).is_err(),
                "expected error for {label}"
            );
        };
        expect_err(|r| r.trigger = "unknown".into(), "unknown trigger");
        expect_err(|r| r.principal = "store".into(), "reserved store principal");
        expect_err(|r| r.principal = "human".into(), "bare human principal");
        expect_err(|r| r.principal = "role:human".into(), "role principal");
        expect_err(|r| r.challenge_nonce = "abcd".into(), "short nonce");
        expect_err(|r| r.challenge_nonce = "A".repeat(32), "uppercase nonce");
        expect_err(|r| r.challenge_nonce = "g".repeat(32), "non-hex nonce");
        expect_err(|r| r.expires_at_ms = NOW_MS - 1, "expired");
        expect_err(
            |r| r.expires_at_ms = NOW_MS + COMPUTER_APPROVAL_TTL_MS + CLOCK_SKEW_GRACE_MS + 1,
            "exceeds TTL + grace",
        );
        expect_err(|r| r.args = json!(["not", "an", "object"]), "non-object args");
        expect_err(|r| r.args = json!({ "approval_id": "ap-1" }), "embedded approval_id");
        expect_err(|r| r.tool = "computer_host_open".into(), "host tool on safety trigger");
        expect_err(|r| r.tool = "computer_snapshot".into(), "read tool on safety trigger");
        expect_err(|r| r.session_id = Some("s".repeat(65)), "oversized session_id");
        expect_err(|r| r.session_id = Some("cs-1\n2".into()), "control char in session_id");
        expect_err(|r| r.action_digest_sha256 = Some("f".repeat(64)), "digest mismatch");

        let mut bad_host_tool = host_req(NOW_MS);
        bad_host_tool.tool = "computer_act".into();
        assert!(build_canonical_computer_approval(&bad_host_tool, NOW_MS).is_err());

        let mut bad_host_sid = host_req(NOW_MS);
        bad_host_sid.session_id = Some("cs-0123456789ab".into());
        assert!(build_canonical_computer_approval(&bad_host_sid, NOW_MS).is_err());

        for extra in ["title", "prompt"] {
            let mut raw = serde_json::to_value(safety_req(NOW_MS)).unwrap();
            raw[extra] = json!("spoofed");
            assert!(
                serde_json::from_value::<ComputerApprovalReq>(raw).is_err(),
                "must reject caller-supplied {extra}"
            );
        }
    }

    #[test]
    fn create_inbox_node_enforces_caller_hygiene_and_emits_canonical_decision() {
        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        let now = store.now_ms();
        let req = host_req(now);

        assert!(create_computer_approval_inbox_node(&store, "store", &req).is_err());
        assert!(create_computer_approval_inbox_node(&store, "human", &req).is_err());
        assert!(create_computer_approval_inbox_node(&store, "agent:other", &req).is_err());

        // Explicit non-default human caller (no hardcoded human:owner) can open and resolve.
        let before = store.head_seq().unwrap();
        let (id, seq, canon) =
            create_computer_approval_inbox_node(&store, "human:alice", &req).unwrap();
        assert!(seq > before);
        let node = store.node_get(&id).unwrap().unwrap();
        assert_eq!(node.version, 1);
        assert_eq!(node.owner, "human:alice");
        assert!(node.has_tag("inbox"));
        assert!(node.has_tag("status:pending"));
        assert!(node.has_tag("attention:decision"));
        assert_eq!(node.body["inbox_kind"], "decision_request");
        assert_eq!(node.body["decision_kind"], "choice");
        assert_eq!(node.body["options"], json!(["approve", "deny"]));
        assert_eq!(node.body["handles"], json!(["role:owner", "agent:worker-1"]));
        assert_eq!(node.body["requested_by"], "human:alice");
        assert_eq!(node.body["title"], canon.title);
        assert_eq!(node.body["prompt"], canon.prompt);
        assert_eq!(node.body["metadata"], canon.metadata);
        assert!(node.body.get("context").is_none());

        let events = store.events_since(before, Some(10)).unwrap();
        let ev = events
            .iter()
            .find(|e| e.kind == DECISION_REQUESTED_EVENT && e.target == id)
            .expect("decision.requested event emitted");
        assert_eq!(ev.actor, "human:alice");
        assert_eq!(ev.payload["metadata"], canon.metadata);

        let alice = Caller::from_external("human:alice").unwrap();
        let resolved = resolve_decision_inbox_node(&store, &alice, &id, Some("approve"), false)
            .unwrap();
        assert_eq!(resolved.version, 2);
        assert_eq!(resolved.body["resolved_by"], "human:alice");

        // Matching agent principal may open its own card (canonicalized from bare agent id).
        let (aid, _, _) =
            create_computer_approval_inbox_node(&store, "worker-1", &safety_req(now)).unwrap();
        let anode = store.node_get(&aid).unwrap().unwrap();
        assert_eq!(anode.owner, "agent:worker-1");
        assert_eq!(anode.body["handles"], json!(["role:owner", "agent:worker-1"]));
    }

    #[test]
    fn zeroize_helpers_and_unix_probes_behave_safely() {
        let mut buf = b"ephemeral-keystroke-bytes".to_vec();
        zeroize_bytes(&mut buf);
        assert_eq!(buf.len(), 25);
        assert!(buf.iter().all(|&b| b == 0));
        zeroize_bytes(&mut []);

        let mut s = String::from("ephemeral-token-value");
        zeroize_string(&mut s);
        assert!(s.is_empty());
        zeroize_string(&mut s);
        assert!(s.is_empty());

        assert!(!is_process_alive(0));
        assert!(is_process_alive(std::process::id()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            assert!(!is_process_alive(u32::MAX));
            let uid = current_effective_uid();
            let tmp = tempfile::tempdir().unwrap();
            let good = tmp.path().join("rt");
            std::fs::create_dir(&good).unwrap();
            std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(is_usable_runtime_dir(&good, uid));
            assert!(!is_usable_runtime_dir(&good, uid.wrapping_add(1)));

            let link = tmp.path().join("rt-link");
            symlink(&good, &link).unwrap();
            assert!(!is_usable_runtime_dir(&link, uid));

            std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(!is_usable_runtime_dir(&good, uid));

            let file = tmp.path().join("not-a-dir");
            std::fs::write(&file, b"x").unwrap();
            assert!(!is_usable_runtime_dir(&file, uid));
            assert!(!is_usable_runtime_dir(&tmp.path().join("missing"), uid));
        }
    }

    #[test]
    fn build_canonical_enforces_host_open_and_safety_bounds_without_echo() {
        use impromptu_store::PERMISSION_DENIED_PREFIX;

        const MARKER: &str = "RAW_SECRET_MARKER_9917";
        const MAX_HOST_ARGS: usize = 6_144;
        const MAX_SAFETY_ARGS: usize = 16_384;

        let assert_plain_err = |req: &ComputerApprovalReq, label: &str| {
            let err = build_canonical_computer_approval(req, NOW_MS)
                .expect_err(&format!("expected error for {label}"));
            assert!(
                !err.contains(PERMISSION_DENIED_PREFIX),
                "{label}: validation error must not map to 403: {err}"
            );
            assert!(!err.contains(MARKER), "{label}: leaked raw value in {err}");
            err
        };

        // Canonical HostScope values pass; omitted defaults to "window".
        for scope in ["window", "display", "all_displays"] {
            let mut req = host_req(NOW_MS);
            req.args["scope"] = json!(scope);
            let canon = build_canonical_computer_approval(&req, NOW_MS).unwrap();
            assert!(canon.title.contains(&format!("({scope}: ")), "{}", canon.title);
        }
        let mut omitted = host_req(NOW_MS);
        omitted.args = json!({});
        let c_omitted = build_canonical_computer_approval(&omitted, NOW_MS).unwrap();
        assert_eq!(c_omitted.title, "Approve host desktop session (window: )");

        // Non-canonical scope values (including null) fail closed without raw echo.
        for (label, bad_scope) in [
            ("null", Value::Null),
            ("empty", json!("")),
            ("uppercase", json!("WINDOW")),
            ("padded", json!(" window ")),
            ("unknown", json!(format!("desktop-{MARKER}"))),
            ("ctrl", json!(format!("window\n{MARKER}"))),
            ("number", json!(7)),
            ("bool", json!(true)),
            ("array", json!(["window"])),
            ("object", json!({ "k": MARKER })),
        ] {
            let mut req = host_req(NOW_MS);
            req.args["scope"] = bad_scope;
            let err = assert_plain_err(&req, label);
            assert!(err.contains("scope"), "{label}: {err}");
        }

        // Control chars and non-string/non-array allowed_apps fail closed without raw echo.
        for ch in ['\0', '\n', '\t', '\x1b', '\x7f', '\u{009b}'] {
            let mut req = host_req(NOW_MS);
            req.args["allowed_apps"] = json!([format!("com.example.{ch}{MARKER}")]);
            let err = assert_plain_err(&req, &format!("allowed_apps ctrl {ch:?}"));
            assert!(err.contains("allowed_apps"), "{err}");
        }
        for (label, bad_apps) in [
            ("apps null", Value::Null),
            ("apps string", json!(MARKER)),
            ("apps non-string elem", json!(["com.example.ok", 42])),
        ] {
            let mut req = host_req(NOW_MS);
            req.args["allowed_apps"] = bad_apps;
            let err = assert_plain_err(&req, label);
            assert!(err.contains("allowed_apps"), "{label}: {err}");
        }

        // Exact host_session_open serialized args_str boundary: 6,144 ok, 6,145 rejected.
        let mk_host_padded = |target_len: usize| {
            let mut req = host_req(NOW_MS);
            req.args = json!({ "allowed_apps": [], "reason": "", "scope": "window" });
            let base_len = canonicalize_value(&req.args).to_string().len();
            let pad_len = target_len - base_len;
            let pad = format!("{MARKER}{}", "x".repeat(pad_len - MARKER.len()));
            req.args["reason"] = json!(pad);
            assert_eq!(canonicalize_value(&req.args).to_string().len(), target_len);
            req
        };
        let ok_host = build_canonical_computer_approval(&mk_host_padded(MAX_HOST_ARGS), NOW_MS)
            .expect("6,144-byte host_session_open args must pass");
        assert!(ok_host.title.chars().count() <= 512);
        assert!(ok_host.prompt.chars().count() <= 8_192);
        let over_host_err = assert_plain_err(&mk_host_padded(MAX_HOST_ARGS + 1), "host args 6145");
        assert!(over_host_err.contains("6145") && over_host_err.contains("6144"), "{over_host_err}");

        // Exact safety_decision scrubbed serialized args boundary: 16,384 ok, 16,385 rejected.
        let mk_safety_padded = |target_len: usize| {
            let mut req = safety_req(NOW_MS);
            req.tool = "computer_navigate".into();
            req.args = json!({ "action": "goto", "url": "" });
            let base_len = canonicalize_value(&req.args).to_string().len();
            let prefix = format!("https://example.test/{MARKER}/");
            let pad = format!("{prefix}{}", "a".repeat(target_len - base_len - prefix.len()));
            req.args["url"] = json!(pad);
            assert_eq!(canonicalize_value(&req.args).to_string().len(), target_len);
            req
        };
        let ok_safety_req = mk_safety_padded(MAX_SAFETY_ARGS);
        let ok_safety = build_canonical_computer_approval(&ok_safety_req, NOW_MS)
            .expect("16,384-byte safety_decision scrubbed args must pass");
        assert_eq!(ok_safety.metadata["args"], canonicalize_value(&ok_safety_req.args));
        let over_safety_err =
            assert_plain_err(&mk_safety_padded(MAX_SAFETY_ARGS + 1), "safety args 16385");
        assert!(
            over_safety_err.contains("16385") && over_safety_err.contains("16384"),
            "{over_safety_err}"
        );

        // Large raw `text` (> 16,384 B) is scrubbed to {len, sha256} before the cap check,
        // preserving the exact action_digest_sha256.
        let big_text = format!("{MARKER}{}", "t".repeat(20_000));
        let mut type_req = safety_req(NOW_MS);
        type_req.args = json!({ "action": "type", "text": big_text });
        let c_type = build_canonical_computer_approval(&type_req, NOW_MS).unwrap();
        assert!(!c_type.metadata.to_string().contains(MARKER));
        let mut pre_scrubbed = type_req;
        pre_scrubbed.args = json!({
            "action": "type",
            "text": {
                "len": big_text.len(),
                "sha256": hex::encode(Sha256::digest(big_text.as_bytes())),
            }
        });
        pre_scrubbed.action_digest_sha256 = Some(c_type.action_digest_sha256.clone());
        assert_eq!(build_canonical_computer_approval(&pre_scrubbed, NOW_MS).unwrap(), c_type);
    }

    #[test]
    fn create_inbox_node_scopes_multi_user_to_owner_and_rejects_untrusted_agents() {
        use crate::rbac::{
            upsert_store_member, StoreMember, StoreMemberRole, StoreMemberStatus, StoreRoster,
            TrustedContext,
        };
        use impromptu_core::state::CommitOp;
        use impromptu_store::PERMISSION_DENIED_PREFIX;

        // 1. Populated store_members WITHOUT store:meta (and no role:owner node for human:alice).
        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        let now = store.now_ms();
        let alice = Caller::human("alice").unwrap();
        store
            .commit_as(
                &alice,
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("human:bob".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:dis-owner".into()),
                        tags: vec!["actor".into(), "human".into(), "disabled".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("agent:rev-dis".into()),
                        tags: vec!["actor".into(), "agent".into(), "disabled".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("agent:rev-susp".into()),
                        tags: vec!["actor".into(), "agent".into(), "status:suspended".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("agent:rev-role".into()),
                        tags: vec!["actor".into(), "agent".into(), "role:revoked".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("agent:rev-deny".into()),
                        tags: vec!["actor".into(), "agent".into(), "rbac:denied".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("bare-rev".into()),
                        tags: vec!["actor".into(), "agent".into(), "status:suspended".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                ],
            )
            .unwrap();
        let alice_ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            StoreRoster::new(["human:alice"], BTreeMap::new()),
        );
        for (p, role, status) in [
            ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
            ("human:dis-owner", StoreMemberRole::Owner, StoreMemberStatus::Active),
            ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
            ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
            ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
            ("human:susp", StoreMemberRole::Owner, StoreMemberStatus::Suspended),
            ("human:rev", StoreMemberRole::Owner, StoreMemberStatus::Revoked),
        ] {
            upsert_store_member(
                &store,
                &alice_ctx,
                StoreMember::new(p, role, status, now),
                None,
                now,
            )
            .unwrap();
        }

        let req = host_req(now);
        let (id, _, _) = create_computer_approval_inbox_node(&store, "human:alice", &req)
            .expect("active store_members Owner without role:owner node succeeds");
        let node = store.node_get(&id).unwrap().unwrap();
        assert_eq!(node.body["handles"], json!(["role:owner", "agent:worker-1"]));
        assert!(!node.tags.iter().any(|t| t.contains("owner_only")));

        // Default human:owner cannot be the challenge principal on MultiUser.
        let mut owner_target = host_req(now);
        owner_target.principal = "human:OWNER".into();
        let err = create_computer_approval_inbox_node(&store, "human:alice", &owner_target)
            .unwrap_err();
        assert!(err.contains(PERMISSION_DENIED_PREFIX), "{err}");

        // Non-Owner, disabled, suspended, revoked, unlisted, and human:owner callers get 403 prefix.
        for bad_human in [
            "human:carol",
            "human:bob",
            "human:dave",
            "human:susp",
            "human:rev",
            "human:dis-owner",
            "human:eve",
            "human:owner",
        ] {
            let err = create_computer_approval_inbox_node(&store, bad_human, &req)
                .expect_err(&format!("{bad_human} must be denied"));
            assert!(err.contains(PERMISSION_DENIED_PREFIX), "{bad_human}: {err}");
        }

        // Active unowned team agent and active-member-owned agent succeed with role:owner handles.
        for ok_agent in ["agent:worker-1", "agent:alice--bot", "agent:bob--bot"] {
            let mut areq = safety_req(now);
            areq.principal = ok_agent.into();
            let (aid, _, _) = create_computer_approval_inbox_node(&store, ok_agent, &areq)
                .unwrap_or_else(|e| panic!("{ok_agent}: {e}"));
            let anode = store.node_get(&aid).unwrap().unwrap();
            assert_eq!(anode.body["handles"], json!(["role:owner", ok_agent]));
        }

        // Untrusted-controller and disabled/revoked agents fail closed with PERMISSION_DENIED_PREFIX.
        for (raw_agent, canon_agent) in [
            ("agent:dave--bot", "agent:dave--bot"),
            ("agent:susp--bot", "agent:susp--bot"),
            ("agent:rev--bot", "agent:rev--bot"),
            ("agent:dis-owner--bot", "agent:dis-owner--bot"),
            ("agent:ghost--bot", "agent:ghost--bot"),
            ("agent:owner--bot", "agent:owner--bot"),
            ("agent:rev-dis", "agent:rev-dis"),
            ("agent:rev-susp", "agent:rev-susp"),
            ("agent:rev-role", "agent:rev-role"),
            ("agent:rev-deny", "agent:rev-deny"),
            ("bare-rev", "agent:bare-rev"),
        ] {
            let mut areq = safety_req(now);
            areq.principal = canon_agent.into();
            let err = create_computer_approval_inbox_node(&store, raw_agent, &areq)
                .expect_err(&format!("{raw_agent} must be denied"));
            assert!(err.contains(PERMISSION_DENIED_PREFIX), "{raw_agent}: {err}");
        }

        // 2. Empty store_members + store:meta multi_user fallback.
        let meta_store = in_memory_store();
        let mnow = meta_store.now_ms();
        meta_store
            .commit_as(
                &Caller::store(),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:owner".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:admin".into()),
                        tags: vec!["actor".into(), "human".into(), "role:admin".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:guest".into()),
                        tags: vec!["actor".into(), "human".into(), "role:guest".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:dis".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into(), "disabled".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:susp".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into(), "status:suspended".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:rev".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into(), "role:revoked".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:deny".into()),
                        tags: vec!["actor".into(), "human".into(), "role:owner".into(), "rbac:denied".into()],
                        owner: "human:alice".into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("store:meta".into()),
                        tags: vec!["kind:policy".into()],
                        owner: "human:alice".into(),
                        body: json!({ "tenancy": "multi_user" }),
                    },
                ],
            )
            .unwrap();
        let mreq = host_req(mnow);
        let (mid, _, _) =
            create_computer_approval_inbox_node(&meta_store, "human:alice", &mreq).unwrap();
        assert_eq!(
            meta_store.node_get(&mid).unwrap().unwrap().body["handles"],
            json!(["role:owner", "agent:worker-1"])
        );
        for bad in [
            "human:owner",
            "human:admin",
            "human:guest",
            "human:dis",
            "human:susp",
            "human:rev",
            "human:deny",
            "human:unlisted",
        ] {
            let err = create_computer_approval_inbox_node(&meta_store, bad, &mreq)
                .expect_err(&format!("{bad} must be denied on empty-roster MultiUser"));
            assert!(err.contains(PERMISSION_DENIED_PREFIX), "{bad}: {err}");
        }
        let mut guest_agent_req = safety_req(mnow);
        guest_agent_req.principal = "agent:guest--bot".into();
        let err = create_computer_approval_inbox_node(
            &meta_store,
            "agent:guest--bot",
            &guest_agent_req,
        )
        .unwrap_err();
        assert!(err.contains(PERMISSION_DENIED_PREFIX), "{err}");
    }

    fn extract_prompt_args(prompt: &str) -> &str {
        let (_, after) = prompt
            .split_once(" | args: ")
            .expect("prompt must contain args segment");
        let (args_str, _) = after
            .rsplit_once(" | challenge_nonce: ")
            .expect("prompt must contain challenge_nonce trailer");
        args_str
    }

    #[test]
    fn safety_decision_prompt_orders_action_and_url_first_and_marks_truncation() {
        use impromptu_core::state::validate_non_empty;

        const PROMPT_ARGS_BUDGET: usize = 6_144;

        // 1. Long 2,000-B url + 10,000-B safety_decision.explanation (within 16,384-B scrubbed cap).
        let url_prefix = "https://dest.example.test/checkout?memo=";
        let url_suffix = "&amount=99000&tail=END";
        let long_url = format!(
            "{url_prefix}{}{url_suffix}",
            "u".repeat(2_000 - url_prefix.len() - url_suffix.len())
        );
        assert_eq!(long_url.len(), 2_000);
        let expl_a = format!("{}A", "e".repeat(9_999));
        let expl_b = format!("{}B", "e".repeat(9_999));
        assert_eq!(expl_a.len(), 10_000);

        let mut req_a = safety_req(NOW_MS);
        req_a.tool = "computer_navigate".into();
        req_a.explanation = Some(expl_a.clone());
        req_a.args = json!({
            "safety_decision": {
                "explanation": expl_a,
                "decision": "require_confirmation",
            },
            "tab_id": "tab-7",
            "_native_fn": "navigate",
            "url": long_url,
            "action": "goto",
            "session_id": "cs-0123456789ab",
            "dropped": null,
        });
        let ca = build_canonical_computer_approval(&req_a, NOW_MS).unwrap();
        let scrubbed_str = ca.metadata["args"].to_string();
        assert!(scrubbed_str.len() <= MAX_SAFETY_APPROVAL_ARGS_BYTES);
        assert_eq!(ca.metadata["args"]["safety_decision"]["explanation"], expl_a);
        assert_eq!(ca.metadata["args"]["url"], long_url);
        assert!(!ca.metadata["args"].as_object().unwrap().contains_key("dropped"));
        // metadata["args"] stays canonically sorted alphabetically.
        let meta_keys: Vec<&str> = ca.metadata["args"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            meta_keys,
            vec!["_native_fn", "action", "safety_decision", "session_id", "tab_id", "url"]
        );

        let args_a = extract_prompt_args(&ca.prompt);
        let expected_prefix = format!(
            "{{\"action\":\"goto\",\"url\":\"{long_url}\",\"_native_fn\":\"navigate\",\
             \"session_id\":\"cs-0123456789ab\",\"tab_id\":\"tab-7\",\
             \"safety_decision\":{{\"decision\":\"require_confirmation\",\"explanation\":\""
        );
        assert!(
            args_a.starts_with(&expected_prefix),
            "expected action/url first and safety_decision last, got: {}",
            &args_a[..args_a.len().min(240)]
        );
        let marker = format!("...[truncated, {} bytes total]", scrubbed_str.len());
        assert!(args_a.ends_with(&marker), "missing truncation marker {marker}");
        assert_eq!(args_a.len(), PROMPT_ARGS_BUDGET);
        assert!(ca.prompt.chars().count() <= MAX_COMPUTER_APPROVAL_PROMPT_CHARS);
        assert!(validate_non_empty("decision question", &ca.prompt).is_ok());
        let trailer = format!(
            " | challenge_nonce: {} | action_digest_sha256: {} | expires_at_ms: {}",
            req_a.challenge_nonce, ca.action_digest_sha256, req_a.expires_at_ms
        );
        assert!(ca.prompt.ends_with(&trailer));

        // Changing only the truncated tail byte of safety_decision.explanation changes the digest
        // and metadata["args"] while keeping the visible truncated args slice identical.
        let mut req_b = req_a.clone();
        req_b.args["safety_decision"]["explanation"] = json!(expl_b);
        let cb = build_canonical_computer_approval(&req_b, NOW_MS).unwrap();
        assert_ne!(ca.action_digest_sha256, cb.action_digest_sha256);
        assert_eq!(cb.metadata["args"]["safety_decision"]["explanation"], expl_b);
        assert_eq!(extract_prompt_args(&cb.prompt), args_a);

        // Display args_str depends strictly on scrubbed args, never on req.explanation.
        let mut req_diff_expl = req_a.clone();
        req_diff_expl.explanation = Some("Distinct short reason".into());
        let c_diff = build_canonical_computer_approval(&req_diff_expl, NOW_MS).unwrap();
        assert_eq!(extract_prompt_args(&c_diff.prompt), args_a);
        assert_eq!(c_diff.action_digest_sha256, ca.action_digest_sha256);

        // Re-passing metadata["args"] is strictly idempotent.
        let mut replay = req_a.clone();
        replay.args = ca.metadata["args"].clone();
        replay.action_digest_sha256 = Some(ca.action_digest_sha256.clone());
        assert_eq!(build_canonical_computer_approval(&replay, NOW_MS).unwrap(), ca);

        // 2. Empty {}, nested objects, escaped keys, safety_decision absent/present, text scrub.
        let secret = "HiddenTypedValue-404";
        let secret_hash = hex::encode(Sha256::digest(secret.as_bytes()));
        let cases = [
            (json!({}), "{}".to_string()),
            (
                json!({
                    "zoom_id": "z1",
                    "url": "https://example.test/a",
                    "_native_fn": "open",
                    "action": "goto",
                    "nested": { "url": "inner", "z": 1, "safety_decision": "s", "a": 2 },
                    "k\"1\\2\n3": "v\t1",
                }),
                "{\"action\":\"goto\",\"url\":\"https://example.test/a\",\"_native_fn\":\"open\",\
                 \"k\\\"1\\\\2\\n3\":\"v\\t1\",\
                 \"nested\":{\"a\":2,\"safety_decision\":\"s\",\"url\":\"inner\",\"z\":1},\
                 \"zoom_id\":\"z1\"}"
                    .to_string(),
            ),
            (
                json!({
                    "safety_decision": { "explanation": "Confirm", "decision": "require_confirmation" },
                    "zoom_id": "z9",
                    "text": secret,
                    "action": "type",
                    "ref": null,
                }),
                format!(
                    "{{\"action\":\"type\",\"text\":{{\"len\":{},\"sha256\":\"{secret_hash}\"}},\
                     \"zoom_id\":\"z9\",\
                     \"safety_decision\":{{\"decision\":\"require_confirmation\",\"explanation\":\"Confirm\"}}}}",
                    secret.len()
                ),
            ),
        ];
        for (args, expected) in cases {
            let mut req = safety_req(NOW_MS);
            req.args = args;
            let c = build_canonical_computer_approval(&req, NOW_MS).unwrap();
            assert_eq!(extract_prompt_args(&c.prompt), expected);
            assert!(!c.prompt.contains(secret));
            assert!(!c.prompt.contains("...[truncated,"));
            assert!(validate_non_empty("decision question", &c.prompt).is_ok());
            let mut idem = req;
            idem.args = c.metadata["args"].clone();
            idem.action_digest_sha256 = Some(c.action_digest_sha256.clone());
            assert_eq!(build_canonical_computer_approval(&idem, NOW_MS).unwrap(), c);
        }

        // 3. Exact 6,143 / 6,144 / 6,145 byte display budget boundaries.
        let mk_url_req = |target_len: usize| {
            let mut req = safety_req(NOW_MS);
            req.tool = "computer_navigate".into();
            req.args = json!({ "action": "goto", "url": "" });
            let base_len = canonicalize_value(&req.args).to_string().len();
            let prefix = "https://example.test/";
            req.args["url"] = json!(format!(
                "{prefix}{}",
                "a".repeat(target_len - base_len - prefix.len())
            ));
            assert_eq!(canonicalize_value(&req.args).to_string().len(), target_len);
            req
        };
        for exact in [PROMPT_ARGS_BUDGET - 1, PROMPT_ARGS_BUDGET] {
            let c = build_canonical_computer_approval(&mk_url_req(exact), NOW_MS).unwrap();
            let got = extract_prompt_args(&c.prompt);
            assert_eq!(got.len(), exact);
            assert!(!got.contains("...[truncated,"));
            assert_eq!(got, c.metadata["args"].to_string());
        }
        let over = build_canonical_computer_approval(&mk_url_req(PROMPT_ARGS_BUDGET + 1), NOW_MS)
            .unwrap();
        let over_args = extract_prompt_args(&over.prompt);
        let over_marker = format!("...[truncated, {} bytes total]", PROMPT_ARGS_BUDGET + 1);
        assert_eq!(over_args.len(), PROMPT_ARGS_BUDGET);
        assert!(over_args.ends_with(&over_marker));

        // 4. Multi-byte UTF-8 (2-, 3-, and 4-byte) straddling every offset of the cut boundary.
        for ch in ['é', 'あ', '🦀'] {
            let width = ch.len_utf8();
            for offset in 0..width {
                let mut req = safety_req(NOW_MS);
                req.tool = "computer_navigate".into();
                let head = "{\"action\":\"goto\",\"url\":\"";
                let tail_chars = ch.to_string().repeat(40);
                // Total length is 4 digits (~6,200 B), so marker length is 32 bytes.
                let marker_len = "...[truncated, 6200 bytes total]".len();
                let prefix_budget = PROMPT_ARGS_BUDGET - marker_len;
                let ascii_pad = prefix_budget - head.len() - offset;
                req.args = json!({
                    "action": "goto",
                    "url": format!("{}{tail_chars}", "x".repeat(ascii_pad)),
                });
                let c = build_canonical_computer_approval(&req, NOW_MS).unwrap();
                let total = c.metadata["args"].to_string().len();
                assert!((6_145..10_000).contains(&total), "total={total}");
                let want_marker = format!("...[truncated, {total} bytes total]");
                assert_eq!(want_marker.len(), marker_len);
                let got = extract_prompt_args(&c.prompt);
                assert!(got.ends_with(&want_marker));
                assert_eq!(got.len(), PROMPT_ARGS_BUDGET - offset, "ch={ch} offset={offset}");
                assert!(!got.contains('\u{FFFD}'));
                let mut idem = req;
                idem.args = c.metadata["args"].clone();
                idem.action_digest_sha256 = Some(c.action_digest_sha256.clone());
                assert_eq!(build_canonical_computer_approval(&idem, NOW_MS).unwrap(), c);
            }
        }

        // 5. Worst-case prompt envelope (200-B reason, 64-B session_id, 262-B canonical principal,
        //    17-B tool, 16,384-B single-URL args, 32-B nonce, 64-B digest, 20-char i64::MIN expiry).
        let mut worst = mk_url_req(MAX_SAFETY_APPROVAL_ARGS_BYTES);
        worst.principal = "p".repeat(256);
        worst.session_id = Some("s".repeat(MAX_SESSION_ID_BYTES));
        worst.explanation = Some("r".repeat(300));
        worst.expires_at_ms = i64::MIN;
        let cw = build_canonical_computer_approval(&worst, i64::MIN).unwrap();
        assert_eq!(cw.principal.len(), 262);
        assert_eq!(cw.metadata["explanation"].as_str().unwrap().len(), 200);
        assert_eq!(worst.expires_at_ms.to_string().len(), 20);
        let worst_args = extract_prompt_args(&cw.prompt);
        assert_eq!(worst_args.len(), PROMPT_ARGS_BUDGET);
        assert!(worst_args.ends_with(&format!(
            "...[truncated, {MAX_SAFETY_APPROVAL_ARGS_BYTES} bytes total]"
        )));
        assert_eq!(cw.prompt.len(), 7_006);
        assert!(cw.prompt.chars().count() <= MAX_COMPUTER_APPROVAL_PROMPT_CHARS);
        assert!(validate_non_empty("decision question", &cw.prompt).is_ok());

        // Live Store materialization with 256-B principal and 16,384-B single-URL args succeeds.
        let store = in_memory_store();
        store.seed_owner("human:alice").unwrap();
        let mut live = mk_url_req(MAX_SAFETY_APPROVAL_ARGS_BYTES);
        live.principal = format!("agent:{}", "p".repeat(250));
        live.session_id = Some("s".repeat(MAX_SESSION_ID_BYTES));
        live.explanation = Some("r".repeat(300));
        live.expires_at_ms = store.now_ms() + COMPUTER_APPROVAL_TTL_MS;
        let (id, _, cl) = create_computer_approval_inbox_node(&store, "human:alice", &live).unwrap();
        assert_eq!(store.node_get(&id).unwrap().unwrap().body["prompt"], cl.prompt);
        assert!(cl.prompt.chars().count() <= MAX_COMPUTER_APPROVAL_PROMPT_CHARS);

        // 6. host_session_open stays untruncated and alphabetically ordered (no marker).
        let mut hreq = host_req(NOW_MS);
        hreq.args = json!({
            "scope": "window",
            "allowed_apps": [],
            "reason": "",
        });
        let hbase = canonicalize_value(&hreq.args).to_string().len();
        hreq.args["reason"] = json!("h".repeat(MAX_HOST_OPEN_APPROVAL_ARGS_BYTES - hbase));
        let ch = build_canonical_computer_approval(&hreq, NOW_MS).unwrap();
        let hargs = extract_prompt_args(&ch.prompt);
        assert_eq!(hargs.len(), MAX_HOST_OPEN_APPROVAL_ARGS_BYTES);
        assert_eq!(hargs, ch.metadata["args"].to_string());
        assert!(!hargs.contains("...[truncated,"));

        // 7. Non-object args are rejected by build_canonical_computer_approval, and the formatter
        //    emits canonical JSON with bounded truncation matching host/approval.rs.
        assert_eq!(PROMPT_ARGS_BUDGET, MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES);
        for (val, want) in [
            (Value::Null, "null"),
            (json!(true), "true"),
            (json!(42), "42"),
            (json!("plain"), "\"plain\""),
            (
                json!([{ "url": "u", "z": 1, "action": "go", "safety_decision": "s" }]),
                "[{\"action\":\"go\",\"safety_decision\":\"s\",\"url\":\"u\",\"z\":1}]",
            ),
        ] {
            assert_eq!(format_safety_prompt_args(&val).unwrap(), want);
            let mut bad = safety_req(NOW_MS);
            bad.args = val;
            assert!(build_canonical_computer_approval(&bad, NOW_MS).is_err());
        }
        let big_arr = json!(["a".repeat(7_000)]);
        let big_arr_total = canonicalize_value(&big_arr).to_string().len();
        let big_arr_marker = format!("...[truncated, {big_arr_total} bytes total]");
        let big_arr_want = format!(
            "[\"{}{big_arr_marker}",
            "a".repeat(MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES - big_arr_marker.len() - 2)
        );
        assert_eq!(format_safety_prompt_args(&big_arr).unwrap(), big_arr_want);
        assert_eq!(big_arr_want.len(), MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES);
    }
}

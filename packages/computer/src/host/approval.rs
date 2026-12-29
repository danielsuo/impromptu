//! Fail-closed single-use human approval challenge issuance and read-only Store
//! `decision_request` / `decision.resolved` verification (`specs/computer-use.md`
//! §6.2) for `computer_host_open`, backed by a persistent `0600`
//! `<state_dir>/computer/consumed_approvals.json` replay ledger.
//!
//! `packages/services` remains the sole owner and writer of `inbox` nodes; this
//! module only reads via [`NetGrantResolver`]'s [`StoreBackend`] handle.

use crate::config::create_dir_0700;
use crate::contract::{
    HostOpenArgs, HostScope, ERR_APPROVAL_REQUIRED, POLICY_BLOCKED_PREFIX, TOOL_COMPUTER_HOST_OPEN,
};
use crate::desktop::isolation::write_file_0600_new;
use crate::framing::{generate_nonce, sanitize_untrusted_text, truncate_utf8};
use crate::host::scope::{clean_opt_id, validate_allowed_apps};
use crate::net_grants::NetGrantResolver;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    canonical_caller_principal, is_human_principal, is_multi_user_backend,
    resolve_store_members_caller_auth, store_members_is_populated, CommitPrivilege,
    CommitProvenance, Node, StoreBackend, StoreBackendExt, DEFAULT_HUMAN_PRINCIPAL,
    STORE_PRINCIPAL,
};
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
const MAX_SESSION_ID_BYTES: usize = 64;
/// Maximum display `args` byte length (including any truncation marker) inside
/// a `safety_decision_require_confirmation` canonical prompt.
const MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES: usize = 6_144;
const EVENT_PAGE_LIMIT: usize = 500;
const MAX_EVENT_PAGES: usize = 64;
const STORE_READ_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) const TRIGGER_HOST_OPEN: &str = "host_session_open";
pub(crate) const TRIGGER_SAFETY_DECISION: &str = "safety_decision_require_confirmation";
const LEDGER_FILENAME: &str = "consumed_approvals.json";
pub(crate) const TAG_INBOX: &str = "inbox";
pub(crate) const TAG_TASK: &str = "task";
pub(crate) const TAG_STATUS_RESPONDED: &str = "status:responded";
pub(crate) const TAG_ATTENTION_PREFIX: &str = "attention:";
pub(crate) const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
pub(crate) const STATUS_RESPONDED: &str = "responded";
pub(crate) const ATTENTION_DECISION: &str = "decision";
const DECISION_KIND_CHOICE: &str = "choice";
pub(crate) const ANSWER_APPROVE: &str = "approve";
pub(crate) const ANSWER_DENY: &str = "deny";
const EVENT_DECISION_REQUESTED: &str = "decision.requested";
pub(crate) const EVENT_DECISION_RESOLVED: &str = "decision.resolved";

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
const ROLE_OWNER_HANDLE: &str = "role:owner";
const TAG_ROLE_OWNER: &str = "role:owner";
const REVOKED_ACTOR_TAGS: &[&str] =
    &["disabled", "status:suspended", "role:revoked", "rbac:denied"];

#[derive(Clone, Copy)]
pub(crate) struct ApprovalStoreTenancy {
    pub(crate) multi_user: bool,
    pub(crate) has_members: bool,
}

/// Parameters for [`HostApprovalVerifier::require_safety_confirmation`].
pub struct SafetyConfirmationReq<'a> {
    pub tool_name: &'a str,
    pub session_id: Option<&'a str>,
    pub args_without_approval_id: &'a Value,
    pub explanation: Option<&'a str>,
    pub approval_id: Option<&'a str>,
    pub principal: Option<&'a str>,
    pub consume: bool,
}

struct SafetyChallengeInput<'a> {
    principal: &'a str,
    session_id: Option<&'a str>,
    tool_name: &'a str,
    canon_args: &'a Value,
    explanation: Option<&'a str>,
    head_seq_at_issue: u64,
    now_ms: i64,
}

struct VerifyCallCtx<'a> {
    approval_id: &'a str,
    caller: &'a str,
    session_id: Option<&'a str>,
    tool_name: &'a str,
    canon_args: &'a Value,
}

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

    /// Clears all unconsumed pending challenges (called when `computer_policy`
    /// is disabled).
    pub fn clear_pending(&self) {
        let mut st = lock_or_recover(&self.inner);
        st.pending.clear();
        st.order.clear();
    }

    /// Clears unconsumed pending `host_session_open` challenges without
    /// dropping pending `safety_decision_require_confirmation` challenges.
    pub fn clear_pending_host_open(&self) {
        let mut guard = lock_or_recover(&self.inner);
        let st = &mut *guard;
        st.pending.retain(|_, ch| ch.trigger != TRIGGER_HOST_OPEN);
        st.order.retain(|n| st.pending.contains_key(n));
    }

    /// Verifies (and optionally consumes) a single-use human `approval_id` for
    /// `computer_host_open`, or mints a fresh `E_APPROVAL_REQUIRED` challenge
    /// when `args.approval_id` is absent.
    ///
    /// Direct `human:*` callers without an `approval_id` are already
    /// human-initiated on `SingleUser` and storeless setups; when a Store
    /// source is configured and the Store is `MultiUser`, the caller must be an
    /// active Store `Owner` (failing closed on Store unavailability, error, or
    /// timeout). When `approval_id` is provided, it is always verified.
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
        let display_id = clean_opt_id(args.display_id.as_deref(), "display_id")
            .map_err(|e| invalid_host_open_args_err(&e))?;
        let window_id = clean_opt_id(args.window_id.as_deref(), "window_id")
            .map_err(|e| invalid_host_open_args_err(&e))?;
        validate_allowed_apps(effective_allowed_apps, "allowed_apps")
            .map_err(|e| invalid_host_open_args_err(&e))?;
        let approval_id = args
            .approval_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if approval_id.is_none() && is_human_principal(caller) {
            if !store_source.has_store_source() {
                return Ok(());
            }
            let caller_owned = caller.to_string();
            return run_store_check(
                store_source,
                "timed out verifying caller Store Owner status against Store",
                "caller authorization task failed",
                "read-only Store is unavailable for caller Store Owner verification",
                move |store| verify_direct_human_caller(store, &caller_owned),
            )
            .await;
        }
        let canon_args = canonical_host_open_args(
            args,
            effective_allowed_apps,
            display_id.as_deref(),
            window_id.as_deref(),
        );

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

        let aid = approval_id.to_string();
        let caller_owned = caller.to_string();
        let pending_snapshot: BTreeMap<String, ApprovalChallenge> =
            lock_or_recover(&self.inner).pending.clone();
        let canon_args_clone = canon_args.clone();

        let verified = run_store_check(
            store_source,
            "timed out verifying approval_id against Store",
            "approval verification task failed",
            "read-only Store is unavailable for approval verification",
            move |store| {
                let vctx = VerifyCallCtx {
                    approval_id: &aid,
                    caller: &caller_owned,
                    session_id: None,
                    tool_name: TOOL_COMPUTER_HOST_OPEN,
                    canon_args: &canon_args_clone,
                };
                verify_in_store(store, &vctx, &pending_snapshot)
            },
        )
        .await?;

        self.finalize_verified_approval(approval_id, verified, consume)
    }

    /// Fail-closed single-use human approval gate for model-emitted
    /// `safety_decision = require_confirmation` (`specs/computer-use.md` §§5.2, 6.2).
    ///
    /// Never auto-approved by `AutoMode`, config toggles, or missing Store
    /// (headless fails closed with `E_APPROVAL_REQUIRED`).
    pub async fn require_safety_confirmation(
        &self,
        req: SafetyConfirmationReq<'_>,
        store_source: &NetGrantResolver,
    ) -> Result<(), String> {
        let Some(raw_caller) = req.principal.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(approval_err(
                "safety_decision=require_confirmation requires an authenticated caller principal and explicit human approval",
            ));
        };
        let caller_canon = canonical_caller_principal(raw_caller)
            .map_err(|e| approval_err(&format!("invalid caller principal: {e}")))?;
        if caller_canon == STORE_PRINCIPAL {
            return Err(approval_err(
                "reserved 'store' principal cannot satisfy safety_decision confirmation",
            ));
        }
        let caller = caller_canon.as_str();
        let clean_sid = match req.session_id.map(str::trim).filter(|s| !s.is_empty()) {
            None => None,
            Some(sid) => {
                if sid.chars().any(char::is_control) {
                    return Err(invalid_safety_args_err(
                        req.tool_name,
                        "session_id must not contain control chars",
                    ));
                }
                if sid.len() > MAX_SESSION_ID_BYTES {
                    return Err(invalid_safety_args_err(
                        req.tool_name,
                        &format!(
                            "session_id length ({} bytes) exceeds max {MAX_SESSION_ID_BYTES} bytes",
                            sid.len()
                        ),
                    ));
                }
                Some(sid.to_string())
            }
        };
        let canon_args = canonicalize_value(req.args_without_approval_id);
        let clean_expl = req
            .explanation
            .map(|r| {
                let flat: String = sanitize_untrusted_text(r)
                    .chars()
                    .map(|c| if c.is_control() { ' ' } else { c })
                    .collect();
                truncate_utf8(flat.trim(), 200)
            })
            .filter(|s| !s.is_empty());

        let approval_id = req.approval_id.map(str::trim).filter(|s| !s.is_empty());
        let Some(approval_id) = approval_id else {
            let (head_seq, now_ms, has_store) = read_store_clock(store_source).await;
            let challenge = self.issue_safety_challenge(SafetyChallengeInput {
                principal: caller,
                session_id: clean_sid.as_deref(),
                tool_name: req.tool_name,
                canon_args: &canon_args,
                explanation: clean_expl.as_deref(),
                head_seq_at_issue: head_seq,
                now_ms,
            })?;
            let detail = json!({
                "ok": false,
                "code": ERR_APPROVAL_REQUIRED,
                "trigger": challenge.trigger,
                "principal": challenge.principal,
                "session_id": clean_sid,
                "tool": req.tool_name,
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
                "{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: safety_decision=require_confirmation \
                 requires explicit single-use human approval (decision_request) matching this exact call. {detail}"
            ));
        };

        if approval_id.len() > 128 || approval_id.chars().any(char::is_control) {
            return Err(approval_err("invalid approval_id format"));
        }
        if !store_source.has_store_source() {
            return Err(approval_err(
                "cannot verify safety_decision approval_id because no read-only Store is configured",
            ));
        }

        let aid = approval_id.to_string();
        let caller_owned = caller.to_string();
        let tool_owned = req.tool_name.to_string();
        let sid_owned = clean_sid.clone();
        let pending_snapshot: BTreeMap<String, ApprovalChallenge> =
            lock_or_recover(&self.inner).pending.clone();
        let canon_args_clone = canon_args.clone();

        let verified = run_store_check(
            store_source,
            "timed out verifying safety_decision approval_id against Store",
            "approval verification task failed",
            "read-only Store is unavailable for approval verification",
            move |store| {
                let vctx = VerifyCallCtx {
                    approval_id: &aid,
                    caller: &caller_owned,
                    session_id: sid_owned.as_deref(),
                    tool_name: &tool_owned,
                    canon_args: &canon_args_clone,
                };
                verify_in_store(store, &vctx, &pending_snapshot)
            },
        )
        .await?;

        self.finalize_verified_approval(approval_id, verified, req.consume)
    }

    fn finalize_verified_approval(
        &self,
        approval_id: &str,
        verified: (String, i64, i64),
        consume: bool,
    ) -> Result<(), String> {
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
            let retain_until = expires_at_ms
                .max(now_ms)
                .saturating_add(CONSUMED_RETENTION_MS);
            let mut next = st.consumed.clone();
            next.approval_ids
                .insert(approval_id.to_string(), retain_until);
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

    fn issue_safety_challenge(
        &self,
        inp: SafetyChallengeInput<'_>,
    ) -> Result<ApprovalChallenge, String> {
        let SafetyChallengeInput {
            principal,
            session_id,
            tool_name,
            canon_args,
            explanation,
            head_seq_at_issue,
            now_ms,
        } = inp;
        let nonce = generate_nonce();
        let expires_at_ms = now_ms.saturating_add(APPROVAL_TTL_MS);
        let digest =
            compute_action_digest_for(principal, session_id, tool_name, canon_args, &nonce);
        let sid_label = session_id.unwrap_or("null");
        let args_str = format_safety_prompt_args(canon_args)
            .map_err(|_| invalid_safety_args_err(tool_name, "failed to serialize approval args"))?;
        let expl_label = explanation.unwrap_or("model requested explicit confirmation");
        let title = format!(
            "Confirm computer action ({tool_name}: {})",
            truncate_utf8(expl_label, 100)
        );
        let prompt = format!(
            "Confirm sensitive computer action? | reason: {expl_label} | \
             trigger: {TRIGGER_SAFETY_DECISION} | principal: {principal} | \
             session_id: {sid_label} | tool: {tool_name} | args: {args_str} | \
             challenge_nonce: {nonce} | action_digest_sha256: {digest} | \
             expires_at_ms: {expires_at_ms}"
        );
        let metadata = canonicalize_value(&json!({
            "action_digest_sha256": digest,
            "args": canon_args,
            "challenge_nonce": nonce,
            "expires_at_ms": expires_at_ms,
            "explanation": explanation,
            "principal": principal,
            "session_id": session_id,
            "tool": tool_name,
            "trigger": TRIGGER_SAFETY_DECISION,
        }));
        let challenge = ApprovalChallenge {
            trigger: TRIGGER_SAFETY_DECISION.to_string(),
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
        Ok(challenge)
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

/// Computes the canonical `action_digest_sha256` over sorted-key JSON for `computer_host_open`.
pub fn compute_action_digest(
    principal: &str,
    args_without_approval_id: &Value,
    nonce: &str,
) -> String {
    compute_action_digest_for(
        principal,
        None,
        TOOL_COMPUTER_HOST_OPEN,
        args_without_approval_id,
        nonce,
    )
}

/// Computes the canonical `action_digest_sha256` over sorted-key JSON for any
/// gated computer-use tool (`specs/computer-use.md` §6.2).
pub fn compute_action_digest_for(
    principal: &str,
    session_id: Option<&str>,
    tool: &str,
    args_without_approval_id: &Value,
    nonce: &str,
) -> String {
    let payload = json!({
        "args_without_approval_id": args_without_approval_id,
        "challenge_nonce": nonce,
        "principal": principal,
        "session_id_or_null": session_id,
        "tool": tool,
    });
    let canon = canonical_json_string(&payload);
    hex::encode(Sha256::digest(canon.as_bytes()))
}

/// Serializes `val` with recursively sorted object keys (deterministic even
/// under `serde_json/preserve_order`).
pub fn canonical_json_string(val: &Value) -> String {
    canonicalize_value(val).to_string()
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
/// `serde_json/preserve_order`), matching
/// `packages/services/src/computer_approval.rs` byte-for-byte.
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

fn canonical_host_open_args(
    args: &HostOpenArgs,
    effective_allowed_apps: &[String],
    display_id: Option<&str>,
    window_id: Option<&str>,
) -> Value {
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
        "display_id": display_id,
        "driver": args.driver.map(|d| d.as_str()),
        "reason": reason,
        "scope": scope.as_str(),
        "window_id": window_id,
    }))
}

async fn run_store_check<T, F>(
    store_source: &NetGrantResolver,
    timeout_msg: &str,
    task_label: &str,
    unavail_msg: &str,
    f: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&dyn StoreBackend) -> Result<Result<T, String>, String> + Send + 'static,
{
    let resolver = store_source.clone();
    tokio::time::timeout(
        STORE_READ_TIMEOUT,
        tokio::task::spawn_blocking(move || resolver.with_store_blocking(f)),
    )
    .await
    .map_err(|_| approval_err(timeout_msg))?
    .map_err(|e| approval_err(&format!("{task_label}: {e}")))?
    .map_err(|e| approval_err(&e))?
    .ok_or_else(|| approval_err(unavail_msg))?
    .map_err(|e| approval_err(&e))
}

pub(crate) fn is_actor_node_revoked(node: &Node) -> bool {
    REVOKED_ACTOR_TAGS.iter().any(|tag| node.has_tag(tag))
}

pub(crate) fn read_store_tenancy(store: &dyn StoreBackend) -> Result<ApprovalStoreTenancy, String> {
    let has_members = store_members_is_populated(store)?;
    let multi_user = has_members || is_multi_user_backend(store).map_err(String::from)?;
    Ok(ApprovalStoreTenancy {
        multi_user,
        has_members,
    })
}

pub(crate) fn is_active_multi_user_owner(
    store: &dyn StoreBackend,
    tenancy: ApprovalStoreTenancy,
    principal: &str,
) -> Result<bool, String> {
    let p = principal.trim();
    if !is_human_principal(p) || p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) {
        return Ok(false);
    }
    let actor_node = store.node_get(p)?.filter(|n| !n.deleted);
    if actor_node.as_ref().is_some_and(is_actor_node_revoked) {
        return Ok(false);
    }
    if let Some(auth) = resolve_store_members_caller_auth(store, p)? {
        return Ok(auth.multi_user
            && auth.privilege == CommitPrivilege::Owner
            && auth.provenance == Some(CommitProvenance::Directive));
    }
    if tenancy.has_members {
        return Ok(false);
    }
    Ok(actor_node.is_some_and(|n| n.has_tag(TAG_ROLE_OWNER)))
}

fn verify_direct_human_caller(
    store: &dyn StoreBackend,
    caller: &str,
) -> Result<Result<(), String>, String> {
    let tenancy = read_store_tenancy(store)?;
    if !tenancy.multi_user {
        return Ok(Ok(()));
    }
    if !is_active_multi_user_owner(store, tenancy, caller)? {
        return Ok(Err(format!(
            "direct {TOOL_COMPUTER_HOST_OPEN} on a multi-user Store requires an active Store Owner"
        )));
    }
    Ok(Ok(()))
}

/// Outer `Err` reports Store transport/read errors; inner `Err` reports logical
/// approval rejections.
fn verify_in_store(
    store: &dyn StoreBackend,
    vctx: &VerifyCallCtx<'_>,
    pending: &BTreeMap<String, ApprovalChallenge>,
) -> Result<Result<(String, i64, i64), String>, String> {
    let now_ms = store.now_ms();
    let tenancy = read_store_tenancy(store)?;
    let Some(node) = store.node_get(vctx.approval_id)?.filter(|n| !n.deleted) else {
        return Ok(Err(format!("approval node '{}' not found", vctx.approval_id)));
    };
    let (resolved_by, challenge) =
        match verify_approval_node(&node, vctx, pending, now_ms, tenancy.multi_user) {
            Ok(v) => v,
            Err(e) => return Ok(Err(e)),
        };
    if tenancy.multi_user {
        if (node.owner != vctx.caller || is_human_principal(&node.owner))
            && !is_active_multi_user_owner(store, tenancy, &node.owner)?
        {
            return Ok(Err(
                "approval node owner must match caller agent or be an active Store Owner on a multi-user Store"
                    .into(),
            ));
        }
        if !is_active_multi_user_owner(store, tenancy, &resolved_by)? {
            return Ok(Err(
                "approval node must be resolved by an active Store Owner on a multi-user Store"
                    .into(),
            ));
        }
    }
    if let Err(e) = verify_approval_events(
        store,
        &node,
        vctx.approval_id,
        &resolved_by,
        challenge,
        tenancy.multi_user,
    )? {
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
    vctx: &VerifyCallCtx<'_>,
    pending: &'a BTreeMap<String, ApprovalChallenge>,
    now_ms: i64,
    multi_user: bool,
) -> Result<(String, &'a ApprovalChallenge), String> {
    let approval_id = vctx.approval_id;
    let caller = vctx.caller;
    let session_id = vctx.session_id;
    let tool_name = vctx.tool_name;
    let canon_args = vctx.canon_args;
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
    let expected_role = if multi_user {
        ROLE_OWNER_HANDLE
    } else {
        ROLE_HUMAN_HANDLE
    };
    match body.get(OPTIONAL_HANDLES_KEY) {
        Some(handles) if is_canonical_approval_handles(handles, expected_role, caller) => {}
        Some(_) => {
            return Err(format!(
                "approval node field 'handles' must equal [\"{expected_role}\", \"{caller}\"]"
            ));
        }
        None if multi_user => {
            return Err(format!(
                "approval node field 'handles' is required on a multi-user Store and must equal [\"{expected_role}\", \"{caller}\"]"
            ));
        }
        None => {}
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

    let recomputed = compute_action_digest_for(caller, session_id, tool_name, canon_args, nonce);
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
    store: &dyn StoreBackend,
    node: &Node,
    approval_id: &str,
    resolved_by: &str,
    challenge: &ApprovalChallenge,
    multi_user: bool,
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
                if multi_user
                    && ev.payload.get("provenance").and_then(Value::as_str)
                        != Some(CommitProvenance::Directive.as_str())
                {
                    return Ok(Err(
                        "decision.resolved event must carry provenance 'directive' on a multi-user Store"
                            .into(),
                    ));
                }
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

fn is_canonical_approval_handles(val: &Value, expected_role: &str, caller: &str) -> bool {
    val.as_array().is_some_and(|arr| {
        arr.len() == 2
            && arr[0].as_str() == Some(expected_role)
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

fn invalid_host_open_args_err(msg: &str) -> String {
    format!("{POLICY_BLOCKED_PREFIX} invalid {TOOL_COMPUTER_HOST_OPEN} args: {msg}")
}

fn invalid_safety_args_err(tool_name: &str, msg: &str) -> String {
    let label = match tool_name {
        "computer_session" | "computer_act" | "computer_navigate" => tool_name,
        _ => "safety_decision",
    };
    format!("{POLICY_BLOCKED_PREFIX} invalid {label} args: {msg}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_safety_prompt_args_handles_non_objects_and_utf8_truncation() {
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
        }
        let big_arr = json!(["a".repeat(7_000)]);
        let big_arr_total = canonical_json_string(&big_arr).len();
        let big_arr_marker = format!("...[truncated, {big_arr_total} bytes total]");
        let big_arr_want = format!(
            "[\"{}{big_arr_marker}",
            "a".repeat(MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES - big_arr_marker.len() - 2)
        );
        assert_eq!(format_safety_prompt_args(&big_arr).unwrap(), big_arr_want);
        assert_eq!(big_arr_want.len(), MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES);

        let utf8_str = json!("🦀".repeat(2_000));
        let utf8_total = canonical_json_string(&utf8_str).len();
        let utf8_marker = format!("...[truncated, {utf8_total} bytes total]");
        let got = format_safety_prompt_args(&utf8_str).unwrap();
        assert!(got.ends_with(&utf8_marker));
        assert!(got.len() <= MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES);
        assert!(got.len() > MAX_SAFETY_APPROVAL_PROMPT_ARGS_BYTES - 4);
    }
}

//! Authenticated, principal-isolated ephemeral WebMCP UI-drive relay
//! (`/api/v1/relay/*`, `specs/service-topology.md` §5.4).

use crate::auth::{
    check_auth_backend_active, is_store_member_active_async, AuthContext, Principal,
};
use crate::config::ApiError;
use crate::handlers::json_no_store;
use crate::server::AppState;
use crate::sse::fence::{
    apply_sse_headers, expiry_sleep_dur, is_identity_expired, prepare_sse_auth,
    send_fenced_watch_frame_retry, send_fenced_watch_heartbeat, settle_acl_epoch, sleep_opt,
    spawn_sse_producer, wait_cancelled, AclSettle, WatchFenceCtx,
};
use axum::body::to_bytes;
use axum::extract::{Extension, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use impromptu_core::lock_or_recover;
use impromptu_core::state::epoch_now_ms;
use impromptu_store::generate_store_secret;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::convert::Infallible;
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;

/// Header carrying an optional delegated turn grant (`impt_...`).
pub const TURN_TOKEN_HEADER: &str = "x-imp-turn-token";
/// SSE event name emitted to connected UI tabs on `GET /api/v1/relay/events`.
pub const UI_DRIVE_SSE_EVENT: &str = "ui_drive_req";
/// Hard body cap for relay routes (`64 KiB`).
pub const MAX_UI_DRIVE_BODY_BYTES: usize = 64 * 1024;
pub const MAX_PROJECTED_TOOLS: usize = 32;
pub const MAX_INFLIGHT_PER_TAB: usize = 8;
pub const MAX_INFLIGHT_GLOBAL: usize = 64;
pub const MAX_TABS_GLOBAL: usize = 128;
pub const MAX_TABS_PER_PRINCIPAL: usize = 32;
pub const DEFAULT_DRIVE_TIMEOUT_MS: u64 = 10_000;
pub const MAX_DRIVE_TIMEOUT_MS: u64 = 125_000;
pub const DEFAULT_TURN_TOKEN_TTL_SECS: u64 = 60;
pub const MAX_TURN_TOKEN_TTL_SECS: u64 = 300;
const TAB_LEASE_TTL: Duration = Duration::from_secs(90);
const RELAY_SSE_CHANNEL_CAPACITY: usize = 32;
const FILTER_KEYS: &[&str] = &[
    "pane_id",
    "ref",
    "key",
    "item_key",
    "batch_id",
    "depth",
    "max_bytes",
    "cursor",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelayDoorClass {
    Read,
    TwoWay,
    OneWay,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayCapabilityManifest {
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reads: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tainted: Option<bool>,
}

/// Delegated turn grant specification for cross-principal UI driving (e.g.
/// an agent driving a human's active tab).
#[derive(Debug, Clone)]
pub struct TurnTokenSpec {
    pub turn_id: String,
    pub principal: String,
    pub allowed_caller: Option<String>,
    pub actor_label: Option<String>,
    pub manifest: Option<RelayCapabilityManifest>,
    pub tainted: bool,
    pub ttl: Option<Duration>,
}

impl TurnTokenSpec {
    pub fn new(turn_id: impl Into<String>, principal: impl Into<String>) -> Self {
        Self {
            turn_id: turn_id.into(),
            principal: principal.into(),
            allowed_caller: None,
            actor_label: None,
            manifest: None,
            tainted: false,
            ttl: None,
        }
    }
}

/// Connected UI tab metadata returned by `GET /api/v1/relay/clients`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTabInfo {
    pub tab_id: String,
    pub visible: bool,
    pub view: String,
    pub title: String,
    pub last_active_ms: u64,
    pub surface_tainted: bool,
}

#[derive(Clone)]
struct TurnGrant {
    digest: [u8; 32],
    turn_id: String,
    principal: String,
    allowed_caller: Option<String>,
    actor_label: Option<String>,
    manifest: Option<RelayCapabilityManifest>,
    tainted: bool,
    revoked: bool,
    expires_at: Option<Instant>,
}

struct SseSink {
    principal: String,
    bound_tab: Option<String>,
    tx: mpsc::Sender<Value>,
}

struct PendingCall {
    nonce: [u8; 16],
    tab_id: String,
    principal: String,
    expires_at: Instant,
    tx: oneshot::Sender<DriveReply>,
}

struct TabEntry {
    info: UiTabInfo,
    principal: String,
    bound_conns: Vec<u64>,
    dedicated: bool,
    leased_at: Option<Instant>,
    forced_tainted: bool,
    tool_doors: HashMap<String, (RelayDoorClass, bool)>,
}

impl TabEntry {
    fn new(
        tab_id: String,
        principal: String,
        visible: bool,
        now_ms: u64,
        dedicated: bool,
        leased_at: Option<Instant>,
    ) -> Self {
        let info = UiTabInfo {
            tab_id,
            visible,
            view: String::new(),
            title: String::new(),
            last_active_ms: now_ms,
            surface_tainted: false,
        };
        Self {
            info,
            principal,
            bound_conns: Vec::new(),
            dedicated,
            leased_at,
            forced_tainted: false,
            tool_doors: HashMap::new(),
        }
    }

    fn tainted(&self) -> bool {
        self.info.surface_tainted || self.forced_tainted
    }

    fn snapshot(&self) -> UiTabInfo {
        UiTabInfo {
            surface_tainted: self.tainted(),
            ..self.info.clone()
        }
    }

    fn is_live(&self, conns: &HashMap<u64, SseSink>, now: Instant) -> bool {
        !self.bound_conns.is_empty()
            || (!self.dedicated
                && self
                    .leased_at
                    .is_some_and(|t| now.saturating_duration_since(t) <= TAB_LEASE_TTL)
                && conns
                    .values()
                    .any(|c| c.bound_tab.is_none() && c.principal == self.principal))
    }
}

#[derive(Default)]
struct HubInner {
    grants: Vec<TurnGrant>,
    tabs: HashMap<String, TabEntry>,
    conns: HashMap<u64, SseSink>,
    pending: HashMap<String, PendingCall>,
}

/// Bounded in-memory WebMCP UI-drive relay hub.
#[derive(Default)]
pub struct RelayHub {
    seq: AtomicU64,
    inner: Mutex<HubInner>,
}

pub(crate) struct RelayConnGuard {
    hub: Arc<RelayHub>,
    conn_id: u64,
}

impl Drop for RelayConnGuard {
    fn drop(&mut self) {
        self.hub.disconnect_sse(self.conn_id);
    }
}

struct PendingGuard {
    hub: Arc<RelayHub>,
    req_id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock_or_recover(&self.hub.inner).pending.remove(&self.req_id);
    }
}

struct RelayErr(Box<(StatusCode, String, String, Map<String, Value>)>);

impl RelayErr {
    fn new(s: StatusCode, code: impl Into<String>, msg: impl Into<String>) -> Self {
        Self(Box::new((s, code.into(), msg.into(), Map::new())))
    }

    fn with(mut self, k: &str, v: Value) -> Self {
        self.0 .3.insert(k.into(), v);
        self
    }

    fn resp(self) -> Response {
        let (st, code, msg, mut m) = *self.0;
        m.extend([
            ("ok".into(), false.into()),
            ("code".into(), code.into()),
            ("error".into(), msg.into()),
        ]);
        let mut r = json_no_store(st, Value::Object(m));
        *r.status_mut() = st;
        if st == StatusCode::UNAUTHORIZED {
            r.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        r
    }
}

fn fill_csprng(buf: &mut [u8]) -> Result<(), String> {
    let mut off = 0usize;
    while off < buf.len() {
        let chunk = generate_store_secret()?;
        let n = (buf.len() - off).min(chunk.len());
        buf[off..off + n].copy_from_slice(&chunk[..n]);
        off += n;
    }
    Ok(())
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn ct_lt_u8(x: u8, limit: u8) -> u8 {
    black_box(((u16::from(x).wrapping_sub(u16::from(limit))) >> 15) as u8)
}

fn ct_eq_fixed<const N: usize>(a: &[u8; N], b: &[u8; N]) -> u8 {
    let mut diff = 0u8;
    for i in 0..N {
        diff = black_box(diff | black_box(a[i] ^ b[i]));
    }
    black_box(((u16::from(diff).wrapping_sub(1)) >> 15) as u8)
}

fn ct_decode_hex16(candidate: &str) -> ([u8; 16], u8) {
    let bytes = candidate.as_bytes();
    let mut decoded = [0u8; 16];
    let mut ok = ct_eq_fixed(&bytes.len().to_le_bytes(), &32usize.to_le_bytes());
    for (i, slot) in decoded.iter_mut().enumerate() {
        let mut out = 0u8;
        for j in 0..2 {
            let b = bytes.get(i * 2 + j).copied().unwrap_or(0);
            let d = b.wrapping_sub(b'0');
            let h = (b | 0x20).wrapping_sub(b'a');
            let is_d = ct_lt_u8(d, 10);
            let is_h = ct_lt_u8(h, 6);
            out = (out << 4)
                | (((d & 0u8.wrapping_sub(is_d))
                    | (h.wrapping_add(10) & 0u8.wrapping_sub(is_h)))
                    & 0x0f);
            ok = black_box(ok & (is_d | is_h));
        }
        *slot = out;
    }
    (decoded, ok)
}

fn clean_text(s: &str, max: usize) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn is_valid_drive_id(raw: &str) -> bool {
    let s = raw.trim();
    !s.is_empty()
        && s.len() <= 128
        && !matches!(s, "." | "..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn has_proto_key(v: &Value, depth: usize) -> bool {
    if depth > 24 {
        return true;
    }
    match v {
        Value::Object(map) => map.iter().any(|(k, val)| {
            matches!(k.as_str(), "__proto__" | "constructor" | "prototype")
                || has_proto_key(val, depth + 1)
        }),
        Value::Array(items) => items.iter().any(|val| has_proto_key(val, depth + 1)),
        _ => false,
    }
}

fn is_valid_ui_capability(cap: &str) -> bool {
    let t = cap.trim();
    !t.is_empty()
        && t.len() <= 128
        && !t.chars().any(char::is_control)
        && !t.chars().any(char::is_whitespace)
}

fn is_taint_safe_capability(cap: &str) -> bool {
    let t = cap.trim();
    is_valid_ui_capability(t)
        && (t == "ui.inspect"
            || t.ends_with(".read")
            || t.starts_with("state.read")
            || t.starts_with("read:"))
}

fn clamp_tainted_manifest(
    manifest: &RelayCapabilityManifest,
    surface_tainted: bool,
) -> RelayCapabilityManifest {
    let tainted = surface_tainted || manifest.tainted == Some(true);
    if !tainted {
        return RelayCapabilityManifest {
            capabilities: manifest
                .capabilities
                .iter()
                .filter(|c| is_valid_ui_capability(c))
                .cloned()
                .collect(),
            reads: manifest.reads.clone(),
            writes: manifest.writes.clone(),
            tainted: manifest.tainted,
        };
    }
    RelayCapabilityManifest {
        capabilities: manifest
            .capabilities
            .iter()
            .filter(|c| is_taint_safe_capability(c))
            .cloned()
            .collect(),
        reads: manifest.reads.clone(),
        writes: None,
        tainted: Some(true),
    }
}

fn classify_projected_tool(tool: &Value) -> (String, RelayDoorClass, bool) {
    let name = tool
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .replace('.', "__");
    let door = match tool.get("door").and_then(Value::as_str) {
        Some("one_way") => RelayDoorClass::OneWay,
        Some("two_way") => RelayDoorClass::TwoWay,
        _ => RelayDoorClass::Read,
    };
    let read_only = tool
        .get("read_only")
        .or_else(|| tool.get("readOnly"))
        .and_then(Value::as_bool)
        .unwrap_or(door == RelayDoorClass::Read);
    let taint_safe = tool
        .get("taint_safe")
        .or_else(|| tool.get("taintSafe"))
        .and_then(Value::as_bool)
        .unwrap_or(door == RelayDoorClass::Read && read_only);
    (name, door, taint_safe && read_only)
}

fn clamp_projected_tools(raw_tools: &[Value], surface_tainted: bool, max: usize) -> Vec<Value> {
    let mut out = Vec::with_capacity(raw_tools.len().min(max));
    for tool in raw_tools {
        if out.len() >= max {
            break;
        }
        let (_, door, taint_safe) = classify_projected_tool(tool);
        if surface_tainted && !(door == RelayDoorClass::Read && taint_safe) {
            continue;
        }
        out.push(tool.clone());
    }
    out
}

fn detect_surface_tainted(val: &Value) -> bool {
    val.get("surface_tainted")
        .or_else(|| val.get("surfaceTainted"))
        .or_else(|| val.get("tainted"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn norm_tool(tool: &str) -> String {
    tool.trim().replace('.', "__")
}

fn tainted_call_ok(tool: &str, known: &HashMap<String, (RelayDoorClass, bool)>) -> bool {
    known.get(&norm_tool(tool)).map_or_else(
        || norm_tool(tool) == "ui__inspect",
        |&(d, safe)| d == RelayDoorClass::Read && safe,
    )
}

fn merge_door((a, sa): (RelayDoorClass, bool), (b, sb): (RelayDoorClass, bool)) -> (RelayDoorClass, bool) {
    (a.max(b), sa && sb)
}

fn extract_turn_token(headers: &HeaderMap) -> Result<Option<&str>, RelayErr> {
    let mut custom = headers.get_all(TURN_TOKEN_HEADER).iter();
    let Some(first) = custom.next() else {
        return Ok(None);
    };
    if custom.next().is_some() {
        return Err(RelayErr::new(
            StatusCode::UNAUTHORIZED,
            "E_UNAUTHORIZED",
            "duplicate turn token",
        ));
    }
    let tok = first
        .to_str()
        .ok()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.bytes().any(|b| b.is_ascii_control()))
        .ok_or_else(|| {
            RelayErr::new(StatusCode::UNAUTHORIZED, "E_UNAUTHORIZED", "invalid turn token")
        })?;
    Ok(Some(tok))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DriveKind {
    State,
    Tools,
    Call,
}

#[derive(Default, Deserialize)]
struct DriveReq {
    #[serde(default)]
    kind: Option<DriveKind>,
    #[serde(default)]
    tab_id: Option<String>,
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    args: Option<Value>,
    #[serde(default)]
    expect_epoch: Option<u64>,
    #[serde(default)]
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    filters: Map<String, Value>,
}

const fn default_visible() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientPresenceReq {
    tab_id: String,
    #[serde(default = "default_visible")]
    visible: bool,
    #[serde(default)]
    view: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    last_active_ms: u64,
    #[serde(default, alias = "surfaceTainted")]
    surface_tainted: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DriveReply {
    #[serde(default)]
    req_id: String,
    #[serde(default)]
    tab_id: String,
    #[serde(default)]
    reply_nonce: Option<String>,
    #[serde(default)]
    ok: bool,
    #[serde(default, alias = "surfaceTainted")]
    surface_tainted: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    client_op_id: Option<String>,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    snapshot: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MintTurnTokenReq {
    #[serde(default)]
    turn_id: Option<String>,
    #[serde(default)]
    allowed_caller: Option<String>,
    #[serde(default)]
    actor_label: Option<String>,
    #[serde(default)]
    manifest: Option<RelayCapabilityManifest>,
    #[serde(default)]
    tainted: bool,
    #[serde(default)]
    ttl_secs: Option<u64>,
}

fn build_frame(
    (req_id, tab_id, nonce): (&str, &str, &str),
    kind: DriveKind,
    req: &DriveReq,
    resolved: &ResolvedDriveAuth,
    tainted: bool,
    timeout: Duration,
) -> Value {
    let mut m: Map<String, Value> = req
        .filters
        .iter()
        .filter(|(k, v)| FILTER_KEYS.contains(&k.as_str()) && !v.is_null() && !has_proto_key(v, 0))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    if let Some(ref t) = req.tool {
        m.insert("tool".into(), t.clone().into());
    }
    if let Some(ref a) = req.args {
        m.insert("args".into(), a.clone());
    }
    if let Some(ep) = req.expect_epoch {
        m.insert("expect_epoch".into(), ep.into());
    }
    if let Some(ref tid) = resolved.turn_id {
        m.insert("turn_id".into(), tid.clone().into());
    }
    let label = clean_text(&resolved.actor_label, 96);
    m.extend([
        ("req_id".into(), req_id.into()),
        ("tab_id".into(), tab_id.into()),
        ("reply_nonce".into(), nonce.into()),
        ("principal".into(), resolved.target_principal.as_str().into()),
        (
            "kind".into(),
            serde_json::to_value(kind).unwrap_or(Value::Null),
        ),
        ("timeout_ms".into(), (timeout.as_millis() as u64).into()),
        ("actor_label".into(), label.into()),
    ]);
    if tainted {
        m.insert("tainted".into(), true.into());
    }
    if let Some(v) = resolved
        .manifest
        .as_ref()
        .map(|c| clamp_tainted_manifest(c, tainted))
        .and_then(|c| serde_json::to_value(c).ok())
    {
        m.insert("manifest".into(), v);
    }
    Value::Object(m)
}

#[derive(Clone)]
struct ResolvedDriveAuth {
    target_principal: String,
    actor_label: String,
    turn_id: Option<String>,
    manifest: Option<RelayCapabilityManifest>,
    tainted: bool,
    turn_digest: Option<[u8; 32]>,
}

impl RelayHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mint_turn_token(&self, spec: TurnTokenSpec) -> Result<String, String> {
        let mut raw = [0u8; 32];
        fill_csprng(&mut raw)?;
        let tok = format!("impt_{}", hex::encode(raw));
        self.register_turn_token(&tok, spec).map(|()| tok)
    }

    pub fn register_turn_token(&self, token: &str, spec: TurnTokenSpec) -> Result<(), String> {
        let tok = token.trim();
        if tok.is_empty()
            || tok.bytes().any(|b| b.is_ascii_control())
            || spec.turn_id.trim().is_empty()
            || spec.principal.trim().is_empty()
        {
            return Err("turn token, turn_id, and principal must be valid non-empty strings".into());
        }
        Principal::parse(&spec.principal)?;
        if let Some(ref allowed) = spec.allowed_caller {
            Principal::parse(allowed)?;
        }
        let digest = sha256(tok.as_bytes());
        let now = Instant::now();
        let expires_at = spec
            .ttl
            .map(|d| {
                now.checked_add(d)
                    .ok_or_else(|| "turn token ttl overflow".to_string())
            })
            .transpose()?;
        let mut g = lock_or_recover(&self.inner);
        g.grants.retain(|e| ct_eq_fixed(&e.digest, &digest) == 0);
        if g.grants.len() >= 256 {
            let idx = g
                .grants
                .iter()
                .position(|e| e.revoked || e.expires_at.is_some_and(|d| now >= d))
                .unwrap_or(0);
            g.grants.remove(idx);
        }
        g.grants.push(TurnGrant {
            digest,
            turn_id: spec.turn_id,
            principal: spec.principal,
            allowed_caller: spec.allowed_caller,
            actor_label: spec.actor_label,
            manifest: spec.manifest,
            tainted: spec.tainted,
            revoked: false,
            expires_at,
        });
        Ok(())
    }

    pub fn revoke_turn_token(&self, token: &str) -> bool {
        let d = sha256(token.trim().as_bytes());
        lock_or_recover(&self.inner)
            .grants
            .iter_mut()
            .fold(false, |hit, e| {
                if ct_eq_fixed(&e.digest, &d) == 1 {
                    e.revoked = true;
                    true
                } else {
                    hit
                }
            })
    }

    fn resolve_drive_auth(
        &self,
        caller: &str,
        headers: &HeaderMap,
    ) -> Result<ResolvedDriveAuth, RelayErr> {
        let Some(tok) = extract_turn_token(headers)? else {
            return Ok(ResolvedDriveAuth {
                target_principal: caller.to_string(),
                actor_label: caller.to_string(),
                turn_id: None,
                manifest: None,
                tainted: false,
                turn_digest: None,
            });
        };
        let digest = sha256(tok.as_bytes());
        let now = Instant::now();
        let g = lock_or_recover(&self.inner);
        let mut matched: Option<usize> = None;
        for (i, e) in g.grants.iter().enumerate() {
            if ct_eq_fixed(&e.digest, &digest) == 1 {
                matched = Some(i);
            }
        }
        let Some(grant) = matched.and_then(|i| g.grants.get(i)) else {
            return Err(RelayErr::new(
                StatusCode::UNAUTHORIZED,
                "E_UNAUTHORIZED",
                "invalid turn token",
            ));
        };
        if grant.revoked || grant.expires_at.is_some_and(|dl| now >= dl) {
            return Err(RelayErr::new(
                StatusCode::FORBIDDEN,
                "E_FORBIDDEN",
                "turn token revoked or expired",
            ));
        }
        if let Some(ref allowed) = grant.allowed_caller {
            if allowed != caller {
                return Err(RelayErr::new(
                    StatusCode::FORBIDDEN,
                    "E_FORBIDDEN",
                    "caller not authorized for turn token",
                ));
            }
        }
        Ok(ResolvedDriveAuth {
            target_principal: grant.principal.clone(),
            actor_label: grant
                .actor_label
                .clone()
                .unwrap_or_else(|| caller.to_string()),
            turn_id: Some(grant.turn_id.clone()),
            manifest: grant.manifest.clone(),
            tainted: grant.tainted,
            turn_digest: Some(grant.digest),
        })
    }

    pub(crate) fn list_live_tabs_for(&self, principal: &str) -> Vec<UiTabInfo> {
        let now = Instant::now();
        let mut g = lock_or_recover(&self.inner);
        Self::prune(&mut g, now);
        Self::live_tabs_for(&g, principal, now)
    }

    pub(crate) fn connect_sse(
        self: &Arc<Self>,
        principal: String,
        tab_id: Option<String>,
        visible: bool,
        view: Option<String>,
        tainted: bool,
    ) -> Result<(mpsc::Receiver<Value>, RelayConnGuard), ApiError> {
        let now = Instant::now();
        let now_ms = epoch_now_ms().max(0) as u64;
        let mut g = lock_or_recover(&self.inner);
        Self::prune(&mut g, now);
        let bound_tab = match tab_id {
            None => None,
            Some(t) if !is_valid_drive_id(&t) => {
                return Err(ApiError::bad_request("invalid tab_id"));
            }
            Some(t)
                if g.tabs
                    .get(&t)
                    .is_some_and(|e| e.principal != principal && e.is_live(&g.conns, now)) =>
            {
                return Err(ApiError::forbidden_reason(
                    "tab_id owned by another principal",
                ));
            }
            Some(t) if !g.tabs.contains_key(&t) => {
                if g.tabs.len() >= MAX_TABS_GLOBAL {
                    return Err(ApiError::unavailable("relay tab limit reached"));
                }
                let owned = g
                    .tabs
                    .values()
                    .filter(|e| e.principal == principal)
                    .count();
                if owned >= MAX_TABS_PER_PRINCIPAL {
                    return Err(ApiError::unavailable("per-principal relay tab limit reached"));
                }
                Some(t)
            }
            Some(t) => Some(t),
        };
        if g.conns.len() >= MAX_TABS_GLOBAL {
            return Err(ApiError::unavailable("relay sse connection limit reached"));
        }
        let owned_conns = g
            .conns
            .values()
            .filter(|c| c.principal == principal)
            .count();
        if owned_conns >= MAX_TABS_PER_PRINCIPAL {
            return Err(ApiError::unavailable(
                "per-principal relay sse connection limit reached",
            ));
        }
        let conn_id = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::channel(RELAY_SSE_CHANNEL_CAPACITY);
        if let Some(ref tid) = bound_tab {
            let e = g.tabs.entry(tid.clone()).or_insert_with(|| {
                TabEntry::new(tid.clone(), principal.clone(), visible, now_ms, true, None)
            });
            if e.principal != principal {
                *e = TabEntry::new(tid.clone(), principal.clone(), visible, now_ms, true, None);
            }
            e.dedicated = true;
            e.info.visible = visible;
            e.info.last_active_ms = now_ms;
            e.info.surface_tainted |= tainted;
            if let Some(ref v) = view {
                e.info.view = clean_text(v, 128);
            }
            e.bound_conns.push(conn_id);
        }
        g.conns.insert(
            conn_id,
            SseSink {
                principal,
                bound_tab,
                tx,
            },
        );
        Ok((
            rx,
            RelayConnGuard {
                hub: Arc::clone(self),
                conn_id,
            },
        ))
    }

    fn disconnect_sse(&self, conn_id: u64) {
        let now = Instant::now();
        let mut g = lock_or_recover(&self.inner);
        let Some(sink) = g.conns.remove(&conn_id) else {
            return;
        };
        if let Some(tid) = sink.bound_tab {
            if let Some(t) = g.tabs.get_mut(&tid) {
                t.bound_conns.retain(|&id| id != conn_id);
            }
            if g.tabs.get(&tid).is_some_and(|t| !t.is_live(&g.conns, now)) {
                if g.tabs.get(&tid).is_some_and(|t| t.dedicated) {
                    g.tabs.remove(&tid);
                }
                g.pending.retain(|_, p| p.tab_id != tid);
            }
        } else if !g
            .conns
            .values()
            .any(|c| c.bound_tab.is_none() && c.principal == sink.principal)
        {
            let ded: Vec<String> = g
                .tabs
                .iter()
                .filter(|&(_, t)| !t.bound_conns.is_empty())
                .map(|(k, _)| k.clone())
                .collect();
            g.pending
                .retain(|_, p| p.principal != sink.principal || ded.iter().any(|k| k == &p.tab_id));
        }
    }

    fn upsert_client(&self, principal: String, req: ClientPresenceReq) -> Result<UiTabInfo, RelayErr> {
        if !is_valid_drive_id(&req.tab_id) {
            return Err(RelayErr::new(
                StatusCode::BAD_REQUEST,
                "E_BAD_REQUEST",
                "invalid tab_id",
            ));
        }
        let now = Instant::now();
        let mut g = lock_or_recover(&self.inner);
        Self::prune(&mut g, now);
        if !g.tabs.contains_key(&req.tab_id) {
            if g.tabs.len() >= MAX_TABS_GLOBAL {
                return Err(RelayErr::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "E_TOO_MANY_TABS",
                    "tab limit reached",
                ));
            }
            let owned = g
                .tabs
                .values()
                .filter(|t| t.principal == principal)
                .count();
            if owned >= MAX_TABS_PER_PRINCIPAL {
                return Err(RelayErr::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "E_TOO_MANY_TABS",
                    "per-principal tab limit reached",
                ));
            }
        }
        let now_ms = if req.last_active_ms > 0 {
            req.last_active_ms
        } else {
            epoch_now_ms().max(0) as u64
        };
        let e = g.tabs.entry(req.tab_id.clone()).or_insert_with(|| {
            TabEntry::new(
                req.tab_id,
                principal.clone(),
                req.visible,
                now_ms,
                false,
                Some(now),
            )
        });
        if e.principal != principal {
            return Err(RelayErr::new(
                StatusCode::FORBIDDEN,
                "E_FORBIDDEN",
                "tab_id owned by another principal",
            ));
        }
        e.info.visible = req.visible;
        e.info.view = clean_text(&req.view, 128);
        e.info.title = clean_text(&req.title, 256);
        e.info.last_active_ms = now_ms;
        e.leased_at = Some(now);
        if let Some(st) = req.surface_tainted {
            e.info.surface_tainted = st;
        }
        Ok(e.snapshot())
    }

    fn remove_client(&self, principal: &str, tab_id: &str) -> Result<bool, RelayErr> {
        let mut g = lock_or_recover(&self.inner);
        if g.tabs
            .get(tab_id)
            .is_some_and(|t| t.principal != principal)
        {
            return Err(RelayErr::new(
                StatusCode::FORBIDDEN,
                "E_FORBIDDEN",
                "tab_id owned by another principal",
            ));
        }
        let removed = g.tabs.remove(tab_id).is_some();
        if removed {
            g.pending.retain(|_, p| p.tab_id != tab_id);
        }
        Ok(removed)
    }

    fn prune(g: &mut HubInner, now: Instant) {
        g.pending.retain(|_, p| now < p.expires_at);
        g.tabs.retain(|_, t| {
            !t.bound_conns.is_empty()
                || (!t.dedicated
                    && t.leased_at
                        .is_some_and(|a| now.saturating_duration_since(a) <= TAB_LEASE_TTL))
        });
    }

    fn live_tabs_for(g: &HubInner, principal: &str, now: Instant) -> Vec<UiTabInfo> {
        let mut out: Vec<UiTabInfo> = g
            .tabs
            .values()
            .filter(|t| t.principal == principal && t.is_live(&g.conns, now))
            .map(TabEntry::snapshot)
            .collect();
        out.sort_by(|a, b| a.tab_id.cmp(&b.tab_id));
        out
    }

    fn latch_taint(g: &mut HubInner, digest: Option<&[u8; 32]>) {
        let Some(d) = digest else { return };
        for e in &mut g.grants {
            if ct_eq_fixed(&e.digest, d) == 1 {
                e.tainted = true;
            }
        }
    }

    fn select_tab(
        g: &HubInner,
        target_principal: &str,
        live: &[UiTabInfo],
        requested: Option<&str>,
    ) -> Result<String, RelayErr> {
        if let Some(tid) = requested {
            if let Some(existing) = g.tabs.get(tid) {
                if existing.principal != target_principal {
                    return Err(RelayErr::new(
                        StatusCode::FORBIDDEN,
                        "E_FORBIDDEN",
                        "tab_id owned by another principal",
                    ));
                }
            }
        }
        if live.is_empty() {
            return Err(RelayErr::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "E_NO_UI_CLIENT",
                "no live UI client connected",
            ));
        }
        if let Some(tid) = requested {
            return live
                .iter()
                .find(|t| t.tab_id == tid)
                .map(|t| t.tab_id.clone())
                .ok_or_else(|| {
                    RelayErr::new(
                        StatusCode::NOT_FOUND,
                        "E_NO_UI_CLIENT",
                        format!("UI tab '{tid}' not connected"),
                    )
                    .with("tabs", serde_json::to_value(live).unwrap_or(Value::Null))
                });
        }
        if live.len() == 1 {
            return Ok(live[0].tab_id.clone());
        }
        let vis: Vec<&UiTabInfo> = live.iter().filter(|t| t.visible).collect();
        if vis.len() == 1 {
            return Ok(vis[0].tab_id.clone());
        }
        let tabs = if vis.is_empty() {
            serde_json::to_value(live)
        } else {
            serde_json::to_value(&vis)
        };
        Err(RelayErr::new(
            StatusCode::CONFLICT,
            "E_AMBIGUOUS_CLIENT",
            "multiple UI tabs connected; pass tab_id",
        )
        .with("tabs", tabs.unwrap_or(Value::Null)))
    }

    fn dispatch(
        self: &Arc<Self>,
        auth: &ResolvedDriveAuth,
        kind: DriveKind,
        req: &DriveReq,
    ) -> Result<
        (
            String,
            bool,
            Instant,
            oneshot::Receiver<DriveReply>,
            PendingGuard,
        ),
        RelayErr,
    > {
        let mut nonce = [0u8; 16];
        let mut tag = [0u8; 4];
        fill_csprng(&mut nonce)
            .and_then(|()| fill_csprng(&mut tag))
            .map_err(|e| RelayErr::new(StatusCode::INTERNAL_SERVER_ERROR, "E_INTERNAL", e))?;
        let now = Instant::now();
        let mut g = lock_or_recover(&self.inner);
        Self::prune(&mut g, now);
        let live = Self::live_tabs_for(&g, &auth.target_principal, now);
        let chosen = Self::select_tab(&g, &auth.target_principal, &live, req.tab_id.as_deref())?;
        let Some(tab) = g.tabs.get(&chosen) else {
            return Err(RelayErr::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "E_NO_UI_CLIENT",
                "target UI tab disconnected",
            ));
        };
        let tab_taint = tab.tainted();
        let eff_taint = auth.tainted || tab_taint;
        let tname = req.tool.as_deref().unwrap_or_default();
        if kind == DriveKind::Call && eff_taint && !tainted_call_ok(tname, &tab.tool_doors) {
            if tab_taint {
                Self::latch_taint(&mut g, auth.turn_digest.as_ref());
            }
            return Err(RelayErr::new(
                StatusCode::FORBIDDEN,
                "E_TAINTED",
                "tainted surface blocks non-read UI call",
            )
            .with("surface_tainted", true.into())
            .with("tab_id", chosen.into()));
        }
        if g.pending.len() >= MAX_INFLIGHT_GLOBAL
            || g.pending
                .values()
                .filter(|p| p.tab_id == chosen)
                .count()
                >= MAX_INFLIGHT_PER_TAB
        {
            return Err(RelayErr::new(
                StatusCode::TOO_MANY_REQUESTS,
                "E_TOO_MANY_INFLIGHT",
                "too many in-flight UI drive requests",
            )
            .with("tab_id", chosen.into()));
        }
        let req_id = format!(
            "uidrv_{}_{}",
            self.seq.fetch_add(1, Ordering::Relaxed) + 1,
            hex::encode(tag)
        );
        let timeout_ms = req
            .timeout_ms
            .unwrap_or(DEFAULT_DRIVE_TIMEOUT_MS)
            .clamp(100, MAX_DRIVE_TIMEOUT_MS);
        let timeout = Duration::from_millis(timeout_ms);
        let deadline = now + timeout;
        let frame = build_frame(
            (&req_id, &chosen, &hex::encode(nonce)),
            kind,
            req,
            auth,
            eff_taint,
            timeout,
        );

        let mut sent = false;
        let mut drop_ids = Vec::new();
        for (&cid, sink) in &g.conns {
            if sink.principal == auth.target_principal
                && (sink.bound_tab.as_deref() == Some(chosen.as_str())
                    || (sink.bound_tab.is_none() && !tab.dedicated))
            {
                match sink.tx.try_send(frame.clone()) {
                    Ok(()) => sent = true,
                    Err(mpsc::error::TrySendError::Closed(_)) => drop_ids.push(cid),
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        return Err(RelayErr::new(
                            StatusCode::TOO_MANY_REQUESTS,
                            "E_TOO_MANY_INFLIGHT",
                            "UI drive SSE queue full",
                        )
                        .with("tab_id", chosen.into()));
                    }
                }
            }
        }
        for cid in drop_ids {
            g.conns.remove(&cid);
        }
        if !sent {
            return Err(RelayErr::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "E_NO_UI_CLIENT",
                "target UI tab disconnected",
            )
            .with("tab_id", chosen.into()));
        }

        let (tx, rx) = oneshot::channel();
        g.pending.insert(
            req_id.clone(),
            PendingCall {
                nonce,
                tab_id: chosen.clone(),
                principal: auth.target_principal.clone(),
                expires_at: deadline,
                tx,
            },
        );
        Ok((
            chosen,
            eff_taint,
            deadline,
            rx,
            PendingGuard {
                hub: Arc::clone(self),
                req_id,
            },
        ))
    }

    fn finish(
        &self,
        auth: &ResolvedDriveAuth,
        tab_id: &str,
        pre_tainted: bool,
        tools: Option<(&[Value], bool)>,
        rep_taint: bool,
    ) -> bool {
        let mut g = lock_or_recover(&self.inner);
        let eff = if let Some(tab) = g.tabs.get_mut(tab_id) {
            if !pre_tainted && rep_taint {
                tab.forced_tainted = true;
            }
            if let Some((list, scoped)) = tools {
                if !scoped {
                    tab.tool_doors.clear();
                }
                for tool in list {
                    let (name, door, safe) = classify_projected_tool(tool);
                    if name.is_empty() {
                        continue;
                    }
                    if scoped {
                        tab.tool_doors
                            .entry(name)
                            .and_modify(|cur| *cur = merge_door(*cur, (door, safe)))
                            .or_insert((door, safe));
                    } else {
                        tab.tool_doors.insert(name, (door, safe));
                    }
                }
            }
            tab.tainted() || auth.tainted
        } else {
            pre_tainted || rep_taint || auth.tainted
        };
        if eff {
            Self::latch_taint(&mut g, auth.turn_digest.as_ref());
        }
        eff
    }

    fn complete_reply(&self, caller_principal: &str, reply: DriveReply) -> Result<(), RelayErr> {
        let Some(ref raw_nonce) = reply.reply_nonce else {
            return Err(RelayErr::new(
                StatusCode::FORBIDDEN,
                "E_FORBIDDEN",
                "missing reply_nonce",
            ));
        };
        let (nonce, hex_ok) = ct_decode_hex16(raw_nonce.trim());
        let mut g = lock_or_recover(&self.inner);
        Self::prune(&mut g, Instant::now());
        let Some(entry) = g.pending.get(&reply.req_id) else {
            return Err(RelayErr::new(
                StatusCode::NOT_FOUND,
                "E_NOT_FOUND",
                "unknown or expired UI drive req_id",
            ));
        };
        let tab_ok = ct_eq_fixed(&entry.tab_id.len().to_le_bytes(), &reply.tab_id.len().to_le_bytes())
            & ct_eq_fixed(
                &sha256(entry.tab_id.as_bytes()),
                &sha256(reply.tab_id.as_bytes()),
            );
        let auth_ok = ct_eq_fixed(&entry.nonce, &nonce)
            & hex_ok
            & tab_ok
            & ct_eq_fixed(
                &entry.principal.len().to_le_bytes(),
                &caller_principal.len().to_le_bytes(),
            )
            & ct_eq_fixed(
                &sha256(entry.principal.as_bytes()),
                &sha256(caller_principal.as_bytes()),
            );
        if auth_ok == 0 {
            return Err(RelayErr::new(
                StatusCode::FORBIDDEN,
                "E_FORBIDDEN",
                "reply_nonce, tab_id, or principal mismatch",
            ));
        }
        if let Some(p) = g.pending.remove(&reply.req_id) {
            let _ = p.tx.send(reply);
        }
        Ok(())
    }
}

async fn read_json<T: serde::de::DeserializeOwned>(
    req: Request,
    label: &str,
) -> Result<T, RelayErr> {
    let too_big = || {
        RelayErr::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "E_TOO_LARGE",
            format!("{label} exceeds {MAX_UI_DRIVE_BODY_BYTES} bytes"),
        )
    };
    if req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .is_some_and(|n| n > MAX_UI_DRIVE_BODY_BYTES)
    {
        return Err(too_big());
    }
    let bytes = to_bytes(req.into_body(), MAX_UI_DRIVE_BODY_BYTES)
        .await
        .map_err(|_| too_big())?;
    serde_json::from_slice(if bytes.is_empty() { b"{}" } else { &bytes }).map_err(|e| {
        RelayErr::new(
            StatusCode::BAD_REQUEST,
            "E_BAD_REQUEST",
            format!("invalid {label} JSON: {e}"),
        )
    })
}

fn map_reply_err(code: &str) -> (StatusCode, &str) {
    match code {
        "E_TAINTED" | "E_TAINT_BLOCKED" => (StatusCode::FORBIDDEN, "E_TAINTED"),
        "E_CAP_DENIED" | "E_CAPABILITY_DENIED" => (StatusCode::FORBIDDEN, code),
        "E_STALE_TARGET"
        | "E_HUMAN_ACTIVE"
        | "E_ABORTED"
        | "E_CANCELLED"
        | "E_OFFLINE_ONE_WAY"
        | "E_OUTCOME_UNKNOWN" => (StatusCode::CONFLICT, code),
        "E_INVALID_ARGS" | "E_BAD_REQUEST" | "E_DISABLED_WHEN" => (StatusCode::BAD_REQUEST, code),
        "E_NOT_FOUND" => (StatusCode::NOT_FOUND, code),
        "E_TIMEOUT" | "E_CONFIRM_TIMEOUT" => (StatusCode::GATEWAY_TIMEOUT, code),
        "E_TOO_MANY_INFLIGHT" => (StatusCode::TOO_MANY_REQUESTS, code),
        "E_REPLY_TOO_LARGE" => (StatusCode::PAYLOAD_TOO_LARGE, code),
        _ => (StatusCode::BAD_GATEWAY, code),
    }
}

async fn run_drive(
    state: AppState,
    auth: AuthContext,
    fixed_kind: Option<DriveKind>,
    req: Request,
) -> Response {
    run_drive_inner(state, auth, fixed_kind, req)
        .await
        .unwrap_or_else(RelayErr::resp)
}

async fn run_drive_inner(
    state: AppState,
    auth: AuthContext,
    fixed_kind: Option<DriveKind>,
    req: Request,
) -> Result<Response, RelayErr> {
    let resolved = state
        .relay_hub
        .resolve_drive_auth(auth.identity.principal.as_str(), req.headers())?;
    let mut body: DriveReq = read_json(req, "ui drive request").await?;
    let kind = match (fixed_kind, body.kind) {
        (Some(k), None) => k,
        (Some(k), Some(bk)) if k == bk => k,
        (Some(_), Some(_)) => {
            return Err(RelayErr::new(
                StatusCode::BAD_REQUEST,
                "E_BAD_REQUEST",
                "conflicting drive kind",
            ));
        }
        (None, Some(bk)) => bk,
        (None, None) => {
            return Err(RelayErr::new(
                StatusCode::BAD_REQUEST,
                "E_BAD_REQUEST",
                "missing kind (expected state, tools, or call)",
            ));
        }
    };
    if kind == DriveKind::Call && !auth.identity.scope.can_write() {
        return Err(RelayErr::new(
            StatusCode::FORBIDDEN,
            "E_FORBIDDEN",
            "permission denied: call requires write scope",
        ));
    }
    if body.tab_id.as_deref().is_some_and(|t| !is_valid_drive_id(t)) {
        return Err(RelayErr::new(
            StatusCode::BAD_REQUEST,
            "E_BAD_REQUEST",
            "invalid tab_id",
        ));
    }
    if kind == DriveKind::Call {
        if !body.tool.as_deref().is_some_and(is_valid_drive_id) {
            return Err(RelayErr::new(
                StatusCode::BAD_REQUEST,
                "E_INVALID_ARGS",
                "missing or invalid tool name",
            ));
        }
        if !body.args.get_or_insert_with(|| json!({})).is_object()
            || body.args.as_ref().is_some_and(|a| has_proto_key(a, 0))
        {
            return Err(RelayErr::new(
                StatusCode::BAD_REQUEST,
                "E_INVALID_ARGS",
                "args must be a safe JSON object",
            ));
        }
    }
    let pane_scoped = body.filters.get("pane_id").is_some_and(|v| !v.is_null());
    let (tab_id, pre, deadline, rx, _guard) =
        state.relay_hub.dispatch(&resolved, kind, &body)?;
    let reply_res = tokio::select! {
        biased;
        () = state.shutdown.cancelled() => {
            return Err(RelayErr::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "E_ABORTED",
                "store server shutting down",
            )
            .with("tab_id", tab_id.into()));
        }
        res = tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), rx) => res,
    };
    let reply = match reply_res {
        Ok(Ok(r)) => r,
        Ok(Err(_)) if Instant::now() < deadline => {
            return Err(RelayErr::new(
                StatusCode::CONFLICT,
                "E_ABORTED",
                "target UI tab disconnected",
            )
            .with("tab_id", tab_id.into()));
        }
        Ok(Err(_)) | Err(_) => {
            return Err(RelayErr::new(
                StatusCode::GATEWAY_TIMEOUT,
                "E_TIMEOUT",
                "UI drive request timed out",
            )
            .with("tab_id", tab_id.into()));
        }
    };
    let rep_taint = (!pre && reply.surface_tainted)
        || reply.result.as_ref().is_some_and(detect_surface_tainted)
        || reply.snapshot.as_ref().is_some_and(detect_surface_tainted);
    let raw_tools = (kind == DriveKind::Tools && reply.ok).then(|| {
        reply
            .result
            .as_ref()
            .and_then(|v| {
                v.as_array()
                    .or_else(|| v.get("tools").and_then(Value::as_array))
            })
            .cloned()
            .unwrap_or_default()
    });
    let st = state.relay_hub.finish(
        &resolved,
        &tab_id,
        pre,
        raw_tools.as_deref().map(|t| (t, pane_scoped)),
        rep_taint,
    );
    if !reply.ok {
        let (status, code) = map_reply_err(
            reply
                .code
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("E_HANDLER_FAILED"),
        );
        let mut e = RelayErr::new(
            status,
            code,
            reply
                .message
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| code.into()),
        )
        .with("tab_id", tab_id.into())
        .with("surface_tainted", st.into());
        if let Some(op) = reply.client_op_id {
            e = e.with("client_op_id", op.into());
        }
        if let Some(snap) = reply.snapshot {
            e = e.with("snapshot", snap);
        }
        return Err(e);
    }
    Ok(match kind {
        DriveKind::State => json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "tab_id": tab_id,
                "surface_tainted": st,
                "state": reply.result.unwrap_or(Value::Null),
            }),
        ),
        DriveKind::Tools => json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "tab_id": tab_id,
                "surface_tainted": st,
                "tools": clamp_projected_tools(raw_tools.as_deref().unwrap_or(&[]), st, MAX_PROJECTED_TOOLS),
            }),
        ),
        DriveKind::Call => {
            let mut m = Map::from_iter([
                ("ok".into(), true.into()),
                ("tab_id".into(), tab_id.into()),
                ("surface_tainted".into(), st.into()),
                ("result".into(), reply.result.unwrap_or(Value::Null)),
            ]);
            if let Some(op) = reply.client_op_id {
                m.insert("client_op_id".into(), op.into());
            }
            if let Some(oc) = reply.outcome {
                m.insert("outcome".into(), oc.into());
            }
            json_no_store(StatusCode::OK, Value::Object(m))
        }
    })
}

/// `GET /api/v1/relay/clients`
pub(crate) async fn handle_relay_get_clients(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    headers: HeaderMap,
) -> Response {
    let resolved = match state
        .relay_hub
        .resolve_drive_auth(auth.identity.principal.as_str(), &headers)
    {
        Ok(r) => r,
        Err(e) => return e.resp(),
    };
    let tabs = state
        .relay_hub
        .list_live_tabs_for(&resolved.target_principal);
    json_no_store(StatusCode::OK, json!({ "ok": true, "tabs": tabs }))
}

/// `POST /api/v1/relay/clients`
pub(crate) async fn handle_relay_post_clients(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    if let Err(e) = auth.require_write(state.config.read_only) {
        return e.into_response();
    }
    let body: ClientPresenceReq = match read_json(req, "ui client presence").await {
        Ok(b) => b,
        Err(e) => return e.resp(),
    };
    state
        .relay_hub
        .upsert_client(auth.identity.principal.as_str().to_string(), body)
        .map_or_else(RelayErr::resp, |tab| {
            json_no_store(StatusCode::OK, json!({ "ok": true, "tab": tab }))
        })
}

/// `DELETE /api/v1/relay/clients/{tab_id}`
pub(crate) async fn handle_relay_delete_client(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path(tab_id): Path<String>,
) -> Response {
    if let Err(e) = auth.require_write(state.config.read_only) {
        return e.into_response();
    }
    state
        .relay_hub
        .remove_client(auth.identity.principal.as_str(), &tab_id)
        .map_or_else(RelayErr::resp, |removed| {
            json_no_store(StatusCode::OK, json!({ "ok": true, "removed": removed }))
        })
}

/// `POST /api/v1/relay/state`
pub(crate) async fn handle_relay_state(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    run_drive(state, auth, Some(DriveKind::State), req).await
}

/// `POST /api/v1/relay/tools`
pub(crate) async fn handle_relay_tools(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    run_drive(state, auth, Some(DriveKind::Tools), req).await
}

/// `POST /api/v1/relay/call`
pub(crate) async fn handle_relay_call(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    run_drive(state, auth, Some(DriveKind::Call), req).await
}

/// `POST /api/v1/relay/request`
pub(crate) async fn handle_relay_request(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    run_drive(state, auth, None, req).await
}

/// `POST /api/v1/relay/reply` and `POST /api/v1/relay/drive_reply`
pub(crate) async fn handle_relay_reply(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    if let Err(e) = auth.require_write(state.config.read_only) {
        return e.into_response();
    }
    let reply: DriveReply = match read_json(req, "ui drive reply").await {
        Ok(r) => r,
        Err(e) => return e.resp(),
    };
    state
        .relay_hub
        .complete_reply(auth.identity.principal.as_str(), reply)
        .map_or_else(RelayErr::resp, |()| {
            json_no_store(StatusCode::OK, json!({ "ok": true }))
        })
}

/// `POST /api/v1/relay/tokens` — mints a short-TTL delegated turn token for
/// the authenticated human's own tabs (`<= 300 s`).
pub(crate) async fn handle_relay_mint_turn_token(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    req: Request,
) -> Response {
    if !auth.identity.principal.is_human() {
        return ApiError::forbidden().into_response();
    }
    if let Err(e) = auth.require_write(state.config.read_only) {
        return e.into_response();
    }
    let body: MintTurnTokenReq = match read_json(req, "relay turn token request").await {
        Ok(b) => b,
        Err(e) => return e.resp(),
    };
    let ttl_secs = match body.ttl_secs {
        Some(0) => return ApiError::bad_request("ttl_secs must be >= 1").into_response(),
        Some(n) => n.min(MAX_TURN_TOKEN_TTL_SECS),
        None => DEFAULT_TURN_TOKEN_TTL_SECS,
    };
    let turn_id = body
        .turn_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("turn_default")
        .to_string();
    let allowed_caller = match body.allowed_caller.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match Principal::parse(raw) {
            Ok(p) => Some(p.as_str().to_string()),
            Err(e) => return ApiError::bad_request(e).into_response(),
        },
        None => None,
    };
    let spec = TurnTokenSpec {
        turn_id,
        principal: auth.identity.principal.as_str().to_string(),
        allowed_caller,
        actor_label: body.actor_label,
        manifest: body.manifest,
        tainted: body.tainted,
        ttl: Some(Duration::from_secs(ttl_secs)),
    };
    match state.relay_hub.mint_turn_token(spec) {
        Ok(token) => json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "token": token,
                "expires_in": ttl_secs,
                "expires_at_ms": epoch_now_ms().saturating_add((ttl_secs as i64) * 1000),
            }),
        ),
        Err(e) => ApiError::bad_request(e).into_response(),
    }
}

/// `GET /api/v1/relay/events` — authenticated SSE stream delivering
/// `ui_drive_req` frames for connected UI tabs.
pub(crate) async fn handle_relay_events(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let tab_id = match q.get("tab_id").map(String::as_str).map(str::trim) {
        None | Some("") => None,
        Some(raw) => {
            if !is_valid_drive_id(raw) {
                return Err(ApiError::bad_request("invalid tab_id"));
            }
            Some(raw.to_string())
        }
    };
    let visible = !matches!(
        q.get("visible").map(|s| s.trim()),
        Some("0" | "false" | "FALSE")
    );
    let surface_tainted = matches!(
        q.get("surface_tainted").map(|s| s.trim()),
        Some("1" | "true" | "TRUE")
    );
    let view = q
        .get("view")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    state.sse_hub.ensure_tailer(
        state.store.clone(),
        state.server_auth.read_authorizer().cloned(),
        Duration::from_millis(state.config.sse_catchup_poll_ms),
        state.shutdown.clone(),
    );
    state
        .sse_hub
        .catchup(&state.store, state.server_auth.read_authorizer())
        .await?;
    let mut acl_epoch_rx = state.sse_hub.subscribe_acl_epoch();
    let _ = *acl_epoch_rx.borrow_and_update();
    let rev_token = prepare_sse_auth(
        state.auth_backend.as_ref(),
        &auth.identity,
        state.store.backend().as_ref(),
    )
    .await?;

    let (mut drive_rx, guard) = state.relay_hub.connect_sse(
        auth.identity.principal.as_str().to_string(),
        tab_id.clone(),
        visible,
        view,
        surface_tainted,
    )?;

    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(RELAY_SSE_CHANNEL_CAPACITY);
    let shutdown = state.shutdown.clone();
    let stream_shutdown = shutdown.clone();
    let stream_revoke = rev_token.clone();
    let backend = Arc::clone(state.store.backend());
    let server_mu = state.server_auth.is_multi_user();
    let auth_backend = Arc::clone(&state.auth_backend);
    let hb_dur = Duration::from_millis(state.config.sse_heartbeat_ms);
    let rev_dur = Duration::from_millis(state.config.sse_revocation_poll_ms);
    let principal = auth.identity.principal.as_str().to_string();

    let producer = async move {
        let _guard = guard;
        if is_identity_expired(&auth.identity, backend.as_ref())
            || !is_store_member_active_async(&backend, server_mu, &auth.identity, false).await
        {
            return;
        }
        let hello = json!({
            "ok": true,
            "principal": principal,
            "tab_id": tab_id,
        });
        let hello_ev = Event::default()
            .event("hello")
            .data(serde_json::to_string(&hello).unwrap_or_else(|_| "{}".into()));
        if tx.send(Ok(hello_ev)).await.is_err() {
            return;
        }
        let mut hb = tokio::time::interval(hb_dur);
        hb.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut rev = tokio::time::interval(rev_dur);
        rev.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let fence = WatchFenceCtx {
            backend: &backend,
            server_mu,
            identity: &auth.identity,
            revoke_token: rev_token.as_ref(),
        };
        loop {
            let expiry_sleep = expiry_sleep_dur(auth.identity.expires_at_ms, backend.as_ref());
            if expiry_sleep == Some(Duration::ZERO) {
                return;
            }
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => return,
                _ = tx.closed() => return,
                () = wait_cancelled(rev_token.as_ref()) => return,
                () = sleep_opt(expiry_sleep) => {
                    if is_identity_expired(&auth.identity, backend.as_ref()) {
                        return;
                    }
                }
                acl_res = acl_epoch_rx.changed() => {
                    if acl_res.is_err()
                        || matches!(
                            settle_acl_epoch(&fence, &mut acl_epoch_rx, true).await,
                            AclSettle::Closed
                        )
                    {
                        return;
                    }
                }
                _ = rev.tick() => {
                    let now_ms = backend.now_ms();
                    if auth.identity.is_expired_at(now_ms) {
                        return;
                    }
                    if !matches!(
                        check_auth_backend_active(auth_backend.as_ref(), &auth.identity, now_ms)
                            .await,
                        Ok(true)
                    ) {
                        return;
                    }
                    if !is_store_member_active_async(&backend, server_mu, &auth.identity, false)
                        .await
                    {
                        return;
                    }
                }
                maybe = drive_rx.recv() => {
                    let Some(frame) = maybe else { return; };
                    let data = serde_json::to_string(&frame).unwrap_or_else(|_| "{}".into());
                    if !send_fenced_watch_frame_retry(
                        &fence,
                        &mut acl_epoch_rx,
                        &tx,
                        UI_DRIVE_SSE_EVENT,
                        &data,
                    )
                    .await
                    {
                        return;
                    }
                }
                _ = hb.tick() => {
                    let ev = Event::default().event("heartbeat").data("{}");
                    if !send_fenced_watch_heartbeat(&fence, &mut acl_epoch_rx, &tx, Ok(ev)).await {
                        return;
                    }
                }
            }
        }
    };
    spawn_sse_producer(stream_shutdown, stream_revoke, producer);

    let mut resp = Sse::new(ReceiverStream::new(rx))
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(30)))
        .into_response();
    apply_sse_headers(&mut resp);
    Ok(resp)
}

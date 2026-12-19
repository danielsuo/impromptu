//! Authenticated server-side WebMCP UI-drive relay (`ui/SPEC.md` v2.0 §§5.2–5.4).

use crate::asset_pack::fill_os_csprng;
use crate::auth::{extract_bearer_token, is_http_untrusted, resolve_http_caller};
use crate::server::{json_ok, AppState};
use crate::surface_verify::{clamp_projected_tools, clamp_tainted_manifest, classify_projected_tool, detect_surface_tainted, has_proto_key, is_valid_drive_id, CapabilityManifest, UiDoorClass};
use axum::{body::to_bytes, extract::{DefaultBodyLimit, Path, Request, State}, http::{header, HeaderMap, HeaderValue, Method, StatusCode}, response::Response, routing::{delete, get, post}, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, hint::black_box, sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex}, time::{Duration, Instant}};
use tokio::sync::{mpsc, oneshot};

pub const TURN_TOKEN_HEADER: &str = "x-imp-turn-token";
pub const UI_DRIVE_SSE_EVENT: &str = "ui_drive_req";
/// Hard 64 KiB body cap for relay routes (follow-up: align `drive_reply` with `server.ts` 256 KiB).
pub const MAX_UI_DRIVE_BODY_BYTES: usize = 64 * 1024;
pub const MAX_PROJECTED_TOOLS: usize = 32;
pub const MAX_INFLIGHT_PER_TAB: usize = 8;
pub const MAX_INFLIGHT_GLOBAL: usize = 64;
pub const DEFAULT_DRIVE_TIMEOUT_MS: u64 = 10_000;
pub const MAX_DRIVE_TIMEOUT_MS: u64 = 125_000;
const TAB_LEASE_TTL: Duration = Duration::from_secs(90);
const FILTER_KEYS: &[&str] = &["pane_id", "ref", "key", "item_key", "batch_id", "depth", "max_bytes", "cursor"];

#[derive(Debug, Clone)]
pub struct TurnTokenSpec {
    pub turn_id: String, pub principal: String, pub actor_label: Option<String>,
    pub manifest: Option<CapabilityManifest>, pub tainted: bool, pub ttl: Option<Duration>,
}
impl TurnTokenSpec {
    pub fn new(turn_id: impl Into<String>, principal: impl Into<String>) -> Self {
        Self { turn_id: turn_id.into(), principal: principal.into(), actor_label: None, manifest: None, tainted: false, ttl: None }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTabInfo { pub tab_id: String, pub visible: bool, pub view: String, pub title: String, pub last_active_ms: u64, pub surface_tainted: bool }
#[derive(Clone)]
struct TurnGrant {
    digest: [u8; 32], turn_id: String, principal: String, actor_label: Option<String>,
    manifest: Option<CapabilityManifest>, tainted: bool, revoked: bool, expires_at: Option<Instant>,
}
struct SseSink { principal: String, bound_tab: Option<String>, tx: mpsc::Sender<Value> }
struct PendingCall { nonce: [u8; 16], tab_id: String, principal: String, expires_at: Instant, tx: oneshot::Sender<DriveReply> }
struct TabEntry {
    info: UiTabInfo, principal: String, bound_conns: Vec<u64>, dedicated: bool,
    leased_at: Option<Instant>, forced_tainted: bool, tool_doors: HashMap<String, (UiDoorClass, bool)>,
}
impl TabEntry {
    fn new(tab_id: String, principal: String, visible: bool, now_ms: u64, dedicated: bool, leased_at: Option<Instant>) -> Self {
        let info = UiTabInfo { tab_id, visible, view: String::new(), title: String::new(), last_active_ms: now_ms, surface_tainted: false };
        Self { info, principal, bound_conns: Vec::new(), dedicated, leased_at, forced_tainted: false, tool_doors: HashMap::new() }
    }
    fn tainted(&self) -> bool { self.info.surface_tainted || self.forced_tainted }
    fn snapshot(&self) -> UiTabInfo { UiTabInfo { surface_tainted: self.tainted(), ..self.info.clone() } }
    fn is_live(&self, conns: &HashMap<u64, SseSink>, now: Instant) -> bool {
        !self.bound_conns.is_empty() || (!self.dedicated && self.leased_at.is_some_and(|t| now.saturating_duration_since(t) <= TAB_LEASE_TTL)
            && conns.values().any(|c| c.bound_tab.is_none() && c.principal == self.principal))
    }
}
#[derive(Default)]
struct HubInner { grants: Vec<TurnGrant>, tabs: HashMap<String, TabEntry>, conns: HashMap<u64, SseSink>, pending: HashMap<String, PendingCall> }
#[derive(Default)]
pub(crate) struct UiDriveHub { seq: AtomicU64, inner: Mutex<HubInner> }
pub(crate) struct UiDriveConnGuard { hub: Arc<UiDriveHub>, conn_id: u64 }
impl Drop for UiDriveConnGuard { fn drop(&mut self) { self.hub.disconnect_sse(self.conn_id); } }
struct PendingGuard { hub: Arc<UiDriveHub>, req_id: String }
impl Drop for PendingGuard { fn drop(&mut self) { self.hub.lock().pending.remove(&self.req_id); } }
struct DriveErr(Box<(StatusCode, String, String, Map<String, Value>)>);
impl DriveErr {
    fn new(s: StatusCode, c: impl Into<String>, m: impl Into<String>) -> Self { Self(Box::new((s, c.into(), m.into(), Map::new()))) }
    fn with(mut self, k: &str, v: Value) -> Self { self.0.3.insert(k.into(), v); self }
    fn resp(self) -> Response {
        let (st, code, msg, mut m) = *self.0;
        m.extend([("ok".into(), false.into()), ("code".into(), code.into()), ("error".into(), msg.into())]);
        let mut r = json_ok(st, Value::Object(m));
        if st == StatusCode::UNAUTHORIZED { r.headers_mut().insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer")); }
        r
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] { Sha256::digest(bytes).into() }
fn ct_lt_u8(x: u8, limit: u8) -> u8 { black_box(((u16::from(x).wrapping_sub(u16::from(limit))) >> 15) as u8) }
/// Branchless constant-time fixed-array byte equality (`1` if equal, `0` otherwise).
pub(crate) fn ct_eq_fixed<const N: usize>(a: &[u8; N], b: &[u8; N]) -> u8 {
    let mut diff = 0u8;
    for i in 0..N { diff = black_box(diff | black_box(a[i] ^ b[i])); }
    black_box(((u16::from(diff).wrapping_sub(1)) >> 15) as u8)
}
fn ct_eq_str(a: &str, b: &str) -> u8 {
    black_box(ct_eq_fixed(&a.len().to_le_bytes(), &b.len().to_le_bytes()) & ct_eq_fixed(&sha256(a.as_bytes()), &sha256(b.as_bytes())))
}
/// Branchless constant-time 128-bit (32-hex-char) `reply_nonce` decoder returning `(bytes, valid_bit)`.
pub(crate) fn ct_decode_hex16(candidate: &str) -> ([u8; 16], u8) {
    let (bytes, mut decoded) = (candidate.as_bytes(), [0u8; 16]);
    let mut ok = ct_eq_fixed(&bytes.len().to_le_bytes(), &32usize.to_le_bytes());
    for (i, slot) in decoded.iter_mut().enumerate() {
        let mut out = 0u8;
        for j in 0..2 {
            let b = bytes.get(i * 2 + j).copied().unwrap_or(0);
            let (d, h) = (b.wrapping_sub(b'0'), (b | 0x20).wrapping_sub(b'a'));
            let (is_d, is_h) = (ct_lt_u8(d, 10), ct_lt_u8(h, 6));
            out = (out << 4) | (((d & 0u8.wrapping_sub(is_d)) | (h.wrapping_add(10) & 0u8.wrapping_sub(is_h))) & 0x0f);
            ok = black_box(ok & (is_d | is_h));
        }
        *slot = out;
    }
    (decoded, ok)
}
fn clean_text(s: &str, max: usize) -> String { s.chars().filter(|c| !c.is_control()).take(max).collect::<String>().trim().to_string() }
fn norm_tool(tool: &str) -> String { tool.trim().replace('.', "__") }
fn tainted_call_ok(tool: &str, known: &HashMap<String, (UiDoorClass, bool)>) -> bool {
    known.get(&norm_tool(tool)).map_or_else(|| norm_tool(tool) == "ui__inspect", |&(d, safe)| d.is_read_only() && safe)
}
fn merge_door((a, sa): (UiDoorClass, bool), (b, sb): (UiDoorClass, bool)) -> (UiDoorClass, bool) {
    (match (a, b) { (UiDoorClass::OneWay, _) | (_, UiDoorClass::OneWay) => UiDoorClass::OneWay,
        (UiDoorClass::TwoWay, _) | (_, UiDoorClass::TwoWay) => UiDoorClass::TwoWay, _ => UiDoorClass::Read }, sa && sb)
}
fn extract_turn_token(headers: &HeaderMap) -> Result<&str, DriveErr> {
    let mut custom = headers.get_all(TURN_TOKEN_HEADER).iter();
    if let Some(first) = custom.next() {
        if custom.next().is_some() { return Err(DriveErr::new(StatusCode::UNAUTHORIZED, "E_UNAUTHORIZED", "duplicate turn token")); }
        return first.to_str().ok().map(str::trim).filter(|s| !s.is_empty() && !s.bytes().any(|b| b.is_ascii_control()))
            .ok_or_else(|| DriveErr::new(StatusCode::UNAUTHORIZED, "E_UNAUTHORIZED", "invalid turn token"));
    }
    extract_bearer_token(headers).filter(|s| !s.bytes().any(|b| b.is_ascii_control()))
        .ok_or_else(|| DriveErr::new(StatusCode::UNAUTHORIZED, "E_UNAUTHORIZED", "missing turn token"))
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum DriveKind { State, Tools, Call }
#[derive(Default, Deserialize)]
struct DriveReq {
    tab_id: Option<String>, tool: Option<String>, args: Option<Value>,
    expect_epoch: Option<u64>, timeout_ms: Option<u64>, #[serde(flatten)] filters: Map<String, Value>,
}
const fn default_visible() -> bool { true }
#[derive(Deserialize)]
struct ClientPresenceReq {
    tab_id: String, #[serde(default = "default_visible")] visible: bool,
    #[serde(default)] view: String, #[serde(default)] title: String,
    #[serde(default)] last_active_ms: u64, #[serde(default, alias = "surfaceTainted")] surface_tainted: Option<bool>,
}
#[derive(Default, Deserialize)]
struct DriveReply {
    #[serde(default)] req_id: String, #[serde(default)] tab_id: String, reply_nonce: Option<String>,
    #[serde(default)] ok: bool, #[serde(default, alias = "surfaceTainted")] surface_tainted: bool,
    result: Option<Value>, client_op_id: Option<String>, outcome: Option<String>,
    code: Option<String>, message: Option<String>, snapshot: Option<Value>,
}

fn build_frame((req_id, tab_id, nonce): (&str, &str, &str), kind: DriveKind, req: &DriveReq, turn: &TurnGrant, tainted: bool, timeout: Duration) -> Value {
    let mut m: Map<String, Value> = req.filters.iter()
        .filter(|(k, v)| FILTER_KEYS.contains(&k.as_str()) && !v.is_null() && !has_proto_key(v, 0))
        .map(|(k, v)| (k.clone(), v.clone())).collect();
    if let Some(ref t) = req.tool { m.insert("tool".into(), t.clone().into()); }
    if let Some(ref a) = req.args { m.insert("args".into(), a.clone()); }
    if let Some(ep) = req.expect_epoch { m.insert("expect_epoch".into(), ep.into()); }
    let label = clean_text(turn.actor_label.as_deref().unwrap_or(&turn.principal), 96);
    m.extend([
        ("req_id".into(), req_id.into()), ("tab_id".into(), tab_id.into()), ("reply_nonce".into(), nonce.into()),
        ("kind".into(), serde_json::to_value(kind).unwrap_or(Value::Null)),
        ("timeout_ms".into(), (timeout.as_millis() as u64).into()), ("actor_label".into(), label.into()),
    ]);
    if tainted { m.insert("tainted".into(), true.into()); }
    // Omit `manifest` when `turn.manifest` is None so `webmcp/server.ts` clamps the tab ceiling
    // in place without dropping `ceil.reads` or scoped `state.read:<scope>` capabilities.
    if let Some(v) = turn.manifest.as_ref().and_then(|c| serde_json::to_value(clamp_tainted_manifest(c, tainted)).ok()) {
        m.insert("manifest".into(), v);
    }
    Value::Object(m)
}

impl UiDriveHub {
    fn lock(&self) -> std::sync::MutexGuard<'_, HubInner> { self.inner.lock().unwrap_or_else(|e| e.into_inner()) }

    pub(crate) fn mint_turn_token(&self, spec: TurnTokenSpec) -> Result<String, String> {
        let mut raw = [0u8; 32];
        fill_os_csprng(&mut raw)?;
        let tok = format!("impt_{}", hex::encode(raw));
        self.register_turn_token(&tok, spec).map(|()| tok)
    }
    pub(crate) fn register_turn_token(&self, token: &str, spec: TurnTokenSpec) -> Result<(), String> {
        let tok = token.trim();
        if tok.is_empty() || tok.bytes().any(|b| b.is_ascii_control()) || spec.turn_id.trim().is_empty() || spec.principal.trim().is_empty() {
            return Err("turn token, turn_id, and principal must be valid non-empty strings".into());
        }
        let (digest, now, mut g) = (sha256(tok.as_bytes()), Instant::now(), self.lock());
        let expires_at = spec.ttl.map(|d| now.checked_add(d).ok_or_else(|| "turn token ttl overflow".to_string())).transpose()?;
        g.grants.retain(|e| ct_eq_fixed(&e.digest, &digest) == 0);
        if g.grants.len() >= 256 {
            let idx = g.grants.iter().position(|e| e.revoked || e.expires_at.is_some_and(|d| now >= d)).unwrap_or(0);
            g.grants.remove(idx);
        }
        g.grants.push(TurnGrant {
            digest, turn_id: spec.turn_id, principal: spec.principal, actor_label: spec.actor_label,
            manifest: spec.manifest, tainted: spec.tainted, revoked: false, expires_at,
        });
        Ok(())
    }

    pub(crate) fn revoke_turn_token(&self, token: &str) -> bool {
        let d = sha256(token.trim().as_bytes());
        self.lock().grants.iter_mut().fold(false, |h, e| if ct_eq_fixed(&e.digest, &d) == 1 { e.revoked = true; true } else { h })
    }
    pub(crate) fn mark_turn_tainted(&self, turn_id: &str) -> bool {
        self.lock().grants.iter_mut().fold(false, |h, e| if e.turn_id == turn_id { e.tainted = true; true } else { h })
    }
    pub(crate) fn is_turn_tainted(&self, turn_id: &str) -> bool { self.lock().grants.iter().any(|e| e.turn_id == turn_id && e.tainted) }
    pub(crate) fn set_surface_tainted(&self, tab_id: &str, tainted: bool) -> bool {
        self.lock().tabs.get_mut(tab_id).map(|t| t.forced_tainted = tainted).is_some()
    }
    pub(crate) fn pending_count(&self) -> usize { self.lock().pending.len() }
    pub(crate) fn list_live_tabs(&self) -> Vec<UiTabInfo> {
        let (now, mut g) = (Instant::now(), self.lock());
        Self::prune(&mut g, now);
        Self::live_tabs(&g, now)
    }

    fn authorize_turn(&self, headers: &HeaderMap) -> Result<TurnGrant, DriveErr> {
        let (digest, now, g) = (sha256(extract_turn_token(headers)?.as_bytes()), Instant::now(), self.lock());
        let mut matched: Option<usize> = None;
        for (i, e) in g.grants.iter().enumerate() { if ct_eq_fixed(&e.digest, &digest) == 1 { matched = Some(i); } }
        let Some(e) = matched.and_then(|i| g.grants.get(i)) else { return Err(DriveErr::new(StatusCode::UNAUTHORIZED, "E_UNAUTHORIZED", "invalid turn token")) };
        if e.revoked || e.expires_at.is_some_and(|dl| now >= dl) { return Err(DriveErr::new(StatusCode::FORBIDDEN, "E_FORBIDDEN", "turn token revoked or expired")); }
        Ok(TurnGrant { tainted: e.tainted || is_http_untrusted(headers), ..e.clone() })
    }
    pub(crate) fn connect_sse(
        self: &Arc<Self>, principal: String, tab_id: Option<String>, visible: bool, view: Option<String>, tainted: bool,
    ) -> Result<(mpsc::Receiver<Value>, UiDriveConnGuard), (StatusCode, &'static str)> {
        let (now, now_ms, mut g) = (Instant::now(), impromptu_store::epoch_now_ms().max(0) as u64, self.lock());
        Self::prune(&mut g, now);
        let bound_tab = match tab_id {
            None => None,
            Some(t) if !is_valid_drive_id(&t) => return Err((StatusCode::BAD_REQUEST, "invalid tab_id")),
            Some(t) if g.tabs.get(&t).is_some_and(|e| e.principal != principal && e.is_live(&g.conns, now)) => return Err((StatusCode::FORBIDDEN, "tab_id owned by another principal")),
            Some(t) if !g.tabs.contains_key(&t) && g.tabs.len() >= 128 => return Err((StatusCode::TOO_MANY_REQUESTS, "tab limit reached")),
            Some(t) => Some(t),
        };
        let (conn_id, (tx, rx)) = (self.seq.fetch_add(1, Ordering::Relaxed) + 1, mpsc::channel(32));
        if let Some(ref tid) = bound_tab {
            let e = g.tabs.entry(tid.clone()).or_insert_with(|| TabEntry::new(tid.clone(), principal.clone(), visible, now_ms, true, None));
            if e.principal != principal { *e = TabEntry::new(tid.clone(), principal.clone(), visible, now_ms, true, None); }
            (e.dedicated, e.info.visible, e.info.last_active_ms) = (true, visible, now_ms);
            e.info.surface_tainted |= tainted;
            if let Some(ref v) = view { e.info.view = clean_text(v, 128); }
            e.bound_conns.push(conn_id);
        }
        g.conns.insert(conn_id, SseSink { principal, bound_tab, tx });
        Ok((rx, UiDriveConnGuard { hub: Arc::clone(self), conn_id }))
    }
    fn disconnect_sse(&self, conn_id: u64) {
        let (now, mut g) = (Instant::now(), self.lock());
        let Some(sink) = g.conns.remove(&conn_id) else { return };
        if let Some(tid) = sink.bound_tab {
            if let Some(t) = g.tabs.get_mut(&tid) { t.bound_conns.retain(|&id| id != conn_id); }
            if g.tabs.get(&tid).is_some_and(|t| !t.is_live(&g.conns, now)) {
                if g.tabs.get(&tid).is_some_and(|t| t.dedicated) { g.tabs.remove(&tid); }
                g.pending.retain(|_, p| p.tab_id != tid);
            }
        } else if !g.conns.values().any(|c| c.bound_tab.is_none() && c.principal == sink.principal) {
            let ded: Vec<String> = g.tabs.iter().filter(|&(_, t)| !t.bound_conns.is_empty()).map(|(k, _)| k.clone()).collect();
            g.pending.retain(|_, p| p.principal != sink.principal || ded.iter().any(|k| k == &p.tab_id));
        }
    }
    fn upsert_client(&self, principal: String, req: ClientPresenceReq) -> Result<UiTabInfo, DriveErr> {
        if !is_valid_drive_id(&req.tab_id) { return Err(DriveErr::new(StatusCode::BAD_REQUEST, "E_BAD_REQUEST", "invalid tab_id")); }
        let (now, mut g) = (Instant::now(), self.lock());
        Self::prune(&mut g, now);
        if !g.tabs.contains_key(&req.tab_id) && g.tabs.len() >= 128 {
            return Err(DriveErr::new(StatusCode::TOO_MANY_REQUESTS, "E_TOO_MANY_TABS", "tab limit reached"));
        }
        let now_ms = if req.last_active_ms > 0 { req.last_active_ms } else { impromptu_store::epoch_now_ms().max(0) as u64 };
        let e = g.tabs.entry(req.tab_id.clone()).or_insert_with(|| TabEntry::new(req.tab_id, principal.clone(), req.visible, now_ms, false, Some(now)));
        if e.principal != principal { return Err(DriveErr::new(StatusCode::FORBIDDEN, "E_FORBIDDEN", "tab_id owned by another principal")); }
        (e.info.visible, e.info.view, e.info.title, e.info.last_active_ms, e.leased_at) =
            (req.visible, clean_text(&req.view, 128), clean_text(&req.title, 256), now_ms, Some(now));
        if let Some(st) = req.surface_tainted { e.info.surface_tainted = st; }
        Ok(e.snapshot())
    }
    fn remove_client(&self, principal: &str, tab_id: &str) -> Result<bool, DriveErr> {
        let mut g = self.lock();
        if g.tabs.get(tab_id).is_some_and(|t| t.principal != principal) {
            return Err(DriveErr::new(StatusCode::FORBIDDEN, "E_FORBIDDEN", "tab_id owned by another principal"));
        }
        let removed = g.tabs.remove(tab_id).is_some();
        if removed { g.pending.retain(|_, p| p.tab_id != tab_id); }
        Ok(removed)
    }
    fn prune(g: &mut HubInner, now: Instant) {
        g.pending.retain(|_, p| now < p.expires_at);
        g.tabs.retain(|_, t| !t.bound_conns.is_empty() || (!t.dedicated && t.leased_at.is_some_and(|a| now.saturating_duration_since(a) <= TAB_LEASE_TTL)));
    }
    fn live_tabs(g: &HubInner, now: Instant) -> Vec<UiTabInfo> {
        let mut out: Vec<UiTabInfo> = g.tabs.values().filter(|t| t.is_live(&g.conns, now)).map(TabEntry::snapshot).collect();
        out.sort_by(|a, b| a.tab_id.cmp(&b.tab_id));
        out
    }
    fn latch_taint(g: &mut HubInner, digest: &[u8; 32]) {
        for e in &mut g.grants { if ct_eq_fixed(&e.digest, digest) == 1 { e.tainted = true; } }
    }
    fn select_tab(live: &[UiTabInfo], requested: Option<&str>) -> Result<String, DriveErr> {
        if live.is_empty() { return Err(DriveErr::new(StatusCode::SERVICE_UNAVAILABLE, "E_NO_UI_CLIENT", "no live UI client connected")); }
        if let Some(tid) = requested {
            return live.iter().find(|t| t.tab_id == tid).map(|t| t.tab_id.clone()).ok_or_else(|| {
                DriveErr::new(StatusCode::NOT_FOUND, "E_NO_UI_CLIENT", format!("UI tab '{tid}' not connected"))
                    .with("tabs", serde_json::to_value(live).unwrap_or(Value::Null))
            });
        }
        if live.len() == 1 { return Ok(live[0].tab_id.clone()); }
        let vis: Vec<&UiTabInfo> = live.iter().filter(|t| t.visible).collect();
        if vis.len() == 1 { return Ok(vis[0].tab_id.clone()); }
        let tabs = if vis.is_empty() { serde_json::to_value(live) } else { serde_json::to_value(&vis) };
        Err(DriveErr::new(StatusCode::CONFLICT, "E_AMBIGUOUS_CLIENT", "multiple UI tabs connected; pass tab_id").with("tabs", tabs.unwrap_or(Value::Null)))
    }
    fn dispatch(self: &Arc<Self>, turn: &TurnGrant, kind: DriveKind, req: &DriveReq)
        -> Result<(String, bool, Instant, oneshot::Receiver<DriveReply>, PendingGuard), DriveErr>
    {
        let (mut nonce, mut tag) = ([0u8; 16], [0u8; 4]);
        fill_os_csprng(&mut nonce).and_then(|()| fill_os_csprng(&mut tag)).map_err(|e| DriveErr::new(StatusCode::INTERNAL_SERVER_ERROR, "E_INTERNAL", e))?;
        let (now, mut g) = (Instant::now(), self.lock());
        Self::prune(&mut g, now);
        let chosen = Self::select_tab(&Self::live_tabs(&g, now), req.tab_id.as_deref())?;
        let Some(tab) = g.tabs.get(&chosen) else { return Err(DriveErr::new(StatusCode::SERVICE_UNAVAILABLE, "E_NO_UI_CLIENT", "target UI tab disconnected")) };
        let (tab_taint, eff_taint, tname) = (tab.tainted(), turn.tainted || tab.tainted(), req.tool.as_deref().unwrap_or_default());
        if kind == DriveKind::Call && eff_taint && !tainted_call_ok(tname, &tab.tool_doors) {
            if tab_taint { Self::latch_taint(&mut g, &turn.digest); }
            return Err(DriveErr::new(StatusCode::FORBIDDEN, "E_TAINTED", "tainted surface blocks non-read UI call")
                .with("surface_tainted", true.into()).with("tab_id", chosen.into()));
        }
        let is_1w = kind == DriveKind::Call && tab.tool_doors.get(&norm_tool(tname)).is_some_and(|&(d, _)| d == UiDoorClass::OneWay);
        let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(if is_1w { MAX_DRIVE_TIMEOUT_MS } else { DEFAULT_DRIVE_TIMEOUT_MS }).clamp(25, MAX_DRIVE_TIMEOUT_MS));
        if g.pending.len() >= MAX_INFLIGHT_GLOBAL || g.pending.values().filter(|p| p.tab_id == chosen).count() >= MAX_INFLIGHT_PER_TAB {
            return Err(DriveErr::new(StatusCode::TOO_MANY_REQUESTS, "E_TOO_MANY_INFLIGHT", "UI drive in-flight limit reached"));
        }
        if g.pending.values().any(|p| ct_eq_fixed(&p.nonce, &nonce) == 1) {
            return Err(DriveErr::new(StatusCode::INTERNAL_SERVER_ERROR, "E_INTERNAL", "nonce collision"));
        }
        let (req_id, deadline) = (format!("req_{}_{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1, hex::encode(tag)), now + timeout);
        let (frame, bp) = (build_frame((&req_id, &chosen, &hex::encode(nonce)), kind, req, turn, eff_taint, timeout), tab.principal.clone());
        let sinks: Vec<mpsc::Sender<Value>> = if !tab.bound_conns.is_empty() {
            tab.bound_conns.iter().filter_map(|id| g.conns.get(id).map(|c| c.tx.clone())).collect()
        } else {
            g.conns.values().filter(|c| c.bound_tab.is_none() && c.principal == bp).map(|c| c.tx.clone()).collect()
        };
        let (mut sent, mut full) = (0usize, false);
        for s in sinks {
            match s.try_send(frame.clone()) { Ok(()) => sent += 1, Err(mpsc::error::TrySendError::Full(_)) => full = true, Err(_) => {} }
        }
        if sent == 0 {
            return Err(if full { DriveErr::new(StatusCode::TOO_MANY_REQUESTS, "E_TOO_MANY_INFLIGHT", "target UI tab queue full") }
                else { DriveErr::new(StatusCode::SERVICE_UNAVAILABLE, "E_NO_UI_CLIENT", "target UI tab disconnected") });
        }
        let (tx, rx) = oneshot::channel();
        g.pending.insert(req_id.clone(), PendingCall { nonce, tab_id: chosen.clone(), principal: bp, expires_at: deadline, tx });
        Ok((chosen, eff_taint, deadline, rx, PendingGuard { hub: Arc::clone(self), req_id }))
    }
    fn complete_reply(&self, principal: &str, reply: DriveReply) -> Result<(), DriveErr> {
        let (decoded, hex_ok) = ct_decode_hex16(reply.reply_nonce.as_deref().unwrap_or(""));
        if !is_valid_drive_id(&reply.req_id) || !is_valid_drive_id(&reply.tab_id) || hex_ok != 1 {
            return Err(DriveErr::new(StatusCode::FORBIDDEN, "E_BAD_NONCE", "missing or malformed reply credentials"));
        }
        let (now, mut g) = (Instant::now(), self.lock());
        let Some(p) = g.pending.get(&reply.req_id) else {
            let _ = ct_eq_fixed(&[0u8; 16], &decoded);
            return Err(DriveErr::new(StatusCode::NOT_FOUND, "E_UNKNOWN_REQ", "unknown, expired, or consumed req_id"));
        };
        if now >= p.expires_at {
            let _ = (ct_eq_fixed(&p.nonce, &decoded), g.pending.remove(&reply.req_id));
            return Err(DriveErr::new(StatusCode::NOT_FOUND, "E_UNKNOWN_REQ", "drive request expired"));
        }
        if black_box(ct_eq_fixed(&p.nonce, &decoded) & ct_eq_str(&p.tab_id, &reply.tab_id) & ct_eq_str(&p.principal, principal)) != 1 {
            return Err(DriveErr::new(StatusCode::FORBIDDEN, "E_BAD_NONCE", "reply_nonce, tab_id, or principal mismatch"));
        }
        if let Some(taken) = g.pending.remove(&reply.req_id) { let _ = taken.tx.send(reply); }
        Ok(())
    }
    fn finish(&self, turn: &TurnGrant, tab_id: &str, pre: bool, tools: Option<(&[Value], bool)>, rep_taint: bool) -> bool {
        let (mut g, mut tab_taint) = (self.lock(), false);
        if let Some(t) = g.tabs.get_mut(tab_id) {
            if rep_taint { t.info.surface_tainted = true; }
            if let Some((list, pane_scoped)) = tools {
                let mut seen = HashMap::new();
                for (n, d, s) in list.iter().take(256).filter_map(classify_projected_tool) {
                    seen.entry(norm_tool(n)).and_modify(|p| *p = merge_door(*p, (d, s))).or_insert((d, s));
                }
                if !pane_scoped { t.tool_doors.clear(); }
                for (k, v) in seen {
                    if let Some(p) = t.tool_doors.get_mut(&k) { *p = merge_door(*p, v); } else if t.tool_doors.len() < 256 { t.tool_doors.insert(k, v); }
                }
            }
            tab_taint = t.tainted();
        }
        let st = pre || rep_taint || tab_taint;
        if st { Self::latch_taint(&mut g, &turn.digest); }
        st
    }
}

async fn read_json<T: serde::de::DeserializeOwned>(req: Request, label: &str) -> Result<T, DriveErr> {
    let too_big = || DriveErr::new(StatusCode::PAYLOAD_TOO_LARGE, "E_TOO_LARGE", format!("{label} exceeds {MAX_UI_DRIVE_BODY_BYTES} bytes"));
    for hv in req.headers().get_all(header::CONTENT_LENGTH) {
        let n = hv.to_str().ok().and_then(|s| s.trim().parse::<usize>().ok())
            .ok_or_else(|| DriveErr::new(StatusCode::BAD_REQUEST, "E_BAD_REQUEST", "invalid Content-Length"))?;
        if n > MAX_UI_DRIVE_BODY_BYTES { return Err(too_big()); }
    }
    let b = to_bytes(req.into_body(), MAX_UI_DRIVE_BODY_BYTES).await.map_err(|_| too_big())?;
    serde_json::from_slice(if b.is_empty() { b"{}" } else { &b }).map_err(|e| DriveErr::new(StatusCode::BAD_REQUEST, "E_BAD_REQUEST", format!("invalid {label} JSON: {e}")))
}
fn map_reply_err(code: &str) -> (StatusCode, &str) {
    match code {
        "E_TAINTED" | "E_TAINT_BLOCKED" => (StatusCode::FORBIDDEN, "E_TAINTED"),
        "E_CAP_DENIED" | "E_CAPABILITY_DENIED" => (StatusCode::FORBIDDEN, code),
        "E_STALE_TARGET" | "E_HUMAN_ACTIVE" | "E_ABORTED" | "E_CANCELLED" | "E_OFFLINE_ONE_WAY" | "E_OUTCOME_UNKNOWN" => (StatusCode::CONFLICT, code),
        "E_INVALID_ARGS" | "E_BAD_REQUEST" | "E_DISABLED_WHEN" => (StatusCode::BAD_REQUEST, code),
        "E_NOT_FOUND" => (StatusCode::NOT_FOUND, code),
        "E_TIMEOUT" | "E_CONFIRM_TIMEOUT" => (StatusCode::GATEWAY_TIMEOUT, code),
        "E_TOO_MANY_INFLIGHT" => (StatusCode::TOO_MANY_REQUESTS, code),
        "E_REPLY_TOO_LARGE" => (StatusCode::PAYLOAD_TOO_LARGE, code),
        _ => (StatusCode::BAD_GATEWAY, code),
    }
}
fn caller(h: &HeaderMap) -> Result<String, DriveErr> { resolve_http_caller(h).map(|c| c.principal).map_err(|e| DriveErr::new(e.0, "E_FORBIDDEN", e.1)) }
pub(crate) fn is_turn_authed_drive_request(method: &Method, path: &str) -> bool {
    (*method == Method::POST && matches!(path, "/api/ui/state" | "/api/ui/tools" | "/api/ui/call")) || (*method == Method::GET && path == "/api/ui/clients")
}

async fn handle_drive(state: AppState, kind: DriveKind, req: Request) -> Response {
    handle_drive_inner(state, kind, req).await.unwrap_or_else(DriveErr::resp)
}
async fn handle_drive_inner(state: AppState, kind: DriveKind, req: Request) -> Result<Response, DriveErr> {
    let turn = state.ui_drive.authorize_turn(req.headers())?;
    let mut body: DriveReq = read_json(req, "ui drive request").await?;
    if body.tab_id.as_deref().is_some_and(|t| !is_valid_drive_id(t)) {
        return Err(DriveErr::new(StatusCode::BAD_REQUEST, "E_BAD_REQUEST", "invalid tab_id"));
    }
    if kind == DriveKind::Call {
        if !body.tool.as_deref().is_some_and(is_valid_drive_id) {
            return Err(DriveErr::new(StatusCode::BAD_REQUEST, "E_INVALID_ARGS", "missing or invalid tool name"));
        }
        if !body.args.get_or_insert_with(|| json!({})).is_object() || body.args.as_ref().is_some_and(|a| has_proto_key(a, 0)) {
            return Err(DriveErr::new(StatusCode::BAD_REQUEST, "E_INVALID_ARGS", "args must be a safe JSON object"));
        }
    }
    let pane_scoped = body.filters.get("pane_id").is_some_and(|v| !v.is_null());
    let (tab_id, pre, deadline, rx, _guard) = state.ui_drive.dispatch(&turn, kind, &body)?;
    let reply = match tokio::time::timeout_at(tokio::time::Instant::from_std(deadline), rx).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) if Instant::now() < deadline => return Err(DriveErr::new(StatusCode::CONFLICT, "E_ABORTED", "target UI tab disconnected").with("tab_id", tab_id.into())),
        Ok(Err(_)) | Err(_) => return Err(DriveErr::new(StatusCode::GATEWAY_TIMEOUT, "E_TIMEOUT", "UI drive request timed out").with("tab_id", tab_id.into())),
    };
    let rep_taint = (!pre && reply.surface_tainted) || reply.result.as_ref().is_some_and(detect_surface_tainted) || reply.snapshot.as_ref().is_some_and(detect_surface_tainted);
    let raw_tools = (kind == DriveKind::Tools && reply.ok).then(|| {
        reply.result.as_ref().and_then(|v| v.as_array().or_else(|| v.get("tools").and_then(Value::as_array))).cloned().unwrap_or_default()
    });
    let st = state.ui_drive.finish(&turn, &tab_id, pre, raw_tools.as_deref().map(|t| (t, pane_scoped)), rep_taint);
    if !reply.ok {
        let (status, code) = map_reply_err(reply.code.as_deref().filter(|s| !s.is_empty()).unwrap_or("E_HANDLER_FAILED"));
        let mut e = DriveErr::new(status, code, reply.message.filter(|s| !s.is_empty()).unwrap_or_else(|| code.into())).with("tab_id", tab_id.into()).with("surface_tainted", st.into());
        if let Some(op) = reply.client_op_id { e = e.with("client_op_id", op.into()); }
        if let Some(snap) = reply.snapshot { e = e.with("snapshot", snap); }
        return Err(e);
    }
    Ok(match kind {
        DriveKind::State => json_ok(StatusCode::OK, json!({ "ok": true, "tab_id": tab_id, "surface_tainted": st, "state": reply.result.unwrap_or(Value::Null) })),
        DriveKind::Tools => json_ok(StatusCode::OK, json!({ "ok": true, "tab_id": tab_id, "surface_tainted": st, "tools": clamp_projected_tools(raw_tools.as_deref().unwrap_or(&[]), st, MAX_PROJECTED_TOOLS) })),
        DriveKind::Call => {
            let mut m = Map::from_iter([("ok".into(), true.into()), ("tab_id".into(), tab_id.into()), ("surface_tainted".into(), st.into()), ("result".into(), reply.result.unwrap_or(Value::Null))]);
            if let Some(op) = reply.client_op_id { m.insert("client_op_id".into(), op.into()); }
            if let Some(oc) = reply.outcome { m.insert("outcome".into(), oc.into()); }
            json_ok(StatusCode::OK, Value::Object(m))
        }
    })
}

async fn get_clients(State(s): State<AppState>, h: HeaderMap) -> Response {
    if !s.cfg.auth_token.as_deref().is_some_and(|exp| crate::auth::is_request_authenticated(&h, exp)) {
        if let Err(e) = s.ui_drive.authorize_turn(&h) { return e.resp(); }
    }
    json_ok(StatusCode::OK, json!({ "ok": true, "tabs": s.ui_drive.list_live_tabs() }))
}
async fn post_clients(State(s): State<AppState>, req: Request) -> Response {
    let bp = match caller(req.headers()) { Ok(p) => p, Err(e) => return e.resp() };
    read_json(req, "ui client presence").await.and_then(|b| s.ui_drive.upsert_client(bp, b)).map_or_else(DriveErr::resp, |t| json_ok(StatusCode::OK, json!({ "ok": true, "tab": t })))
}
async fn delete_client(State(s): State<AppState>, h: HeaderMap, Path(id): Path<String>) -> Response {
    caller(&h).and_then(|bp| s.ui_drive.remove_client(&bp, &id)).map_or_else(DriveErr::resp, |r| json_ok(StatusCode::OK, json!({ "ok": true, "removed": r })))
}
async fn post_reply(State(s): State<AppState>, req: Request) -> Response {
    let bp = match caller(req.headers()) { Ok(p) => p, Err(e) => return e.resp() };
    read_json(req, "ui drive reply").await.and_then(|r| s.ui_drive.complete_reply(&bp, r)).map_or_else(DriveErr::resp, |()| json_ok(StatusCode::OK, json!({ "ok": true })))
}
pub(crate) fn routes(state: AppState) -> Router {
    Router::new().route("/api/ui/clients", get(get_clients).post(post_clients)).route("/api/ui/clients/{tab_id}", delete(delete_client))
        .route("/api/ui/state", post(|State(s): State<AppState>, r| handle_drive(s, DriveKind::State, r)))
        .route("/api/ui/tools", post(|State(s): State<AppState>, r| handle_drive(s, DriveKind::Tools, r)))
        .route("/api/ui/call", post(|State(s): State<AppState>, r| handle_drive(s, DriveKind::Call, r)))
        .route("/api/ui/drive_reply", post(post_reply)).with_state(state).layer(DefaultBodyLimit::disable())
}

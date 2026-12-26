//! Single-RTT cold/warm bootstrap endpoint `GET /api/boot?view=&channel=`
//! (`specs/instant-local-ui.md` §3.2 X1, §5.2 `M1.1`, `INV-PERF-BOOT-05`, `INV-PERF-CACHE-01`).
//!
//! Multiplexes `{ as_of_seq, store_uid, schema_version, domain_revs, viewer_revs,
//! chrome_summary, active_seed }` in one authenticated response strictly bounded to
//! `<= 60 KiB` gzip / `<= 240 KiB` raw, with an `O(1)` pre-query `If-None-Match` check
//! against [`crate::rev_table::DomainRevTable`] (`0` SQLite/RPC hits when unchanged).

use axum::{
    body::{to_bytes, Bytes},
    extract::{Extension, Query, State},
    http::{header, HeaderMap, Method, Uri},
    response::{IntoResponse, Response},
};
use flate2::{write::GzEncoder, Compression};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io::Write,
};

use crate::{
    api_feed::{ChannelsQueryParams, FeedQueryParams},
    api_tasks_view::ViewerIdentity,
    auth::AuthContext,
    multistore::MountedStore,
    rev_table::{
        build_domain_not_modified, compute_domain_qhash, ensure_rev_table_fresh, feed_domain,
        format_domain_rev_etag, resolve_viewer_principal, viewer_principal_hash, DomainRevTable,
    },
    server::{
        build_private_weak_etag_response, compute_viewer_etag_scope, if_none_match_weak,
        ApiErr, AppState,
    },
};

/// Hard `INV-PERF-BOOT-05` compressed wire ceiling (`60 KiB` gzip).
pub(crate) const MAX_BOOT_GZIP_BYTES: usize = 60 * 1024;
/// Hard `INV-PERF-BOOT-05` decoded JSON ceiling (`240 KiB` raw).
pub(crate) const MAX_BOOT_RAW_BYTES: usize = 240 * 1024;

const BOOT_FEED_SEED_LIMIT: usize = 25;
const BOOT_TASKS_SEED_LIMIT: usize = 40;
const BOOT_INBOX_SEED_LIMIT: usize = 40;
const MAX_INTERNAL_SEED_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BootView {
    Chat,
    Tasks,
    Inbox,
    Waiting,
    Agents,
    Flywheel,
    Quota,
    Models,
    Settings,
    Plugins,
    Diff,
    Views,
    None,
}

impl BootView {
    pub(crate) fn parse(raw: Option<&str>) -> Result<Self, ApiErr> {
        let norm = raw.map(str::trim).unwrap_or("").to_ascii_lowercase();
        match norm.as_str() {
            "" | "chat" | "feed" | "swarm" => Ok(Self::Chat),
            "tasks" => Ok(Self::Tasks),
            "inbox" => Ok(Self::Inbox),
            "waiting" => Ok(Self::Waiting),
            "agents" => Ok(Self::Agents),
            "flywheel" => Ok(Self::Flywheel),
            "quota" => Ok(Self::Quota),
            "models" => Ok(Self::Models),
            "settings" => Ok(Self::Settings),
            "plugins" => Ok(Self::Plugins),
            "diff" => Ok(Self::Diff),
            "views" => Ok(Self::Views),
            "none" => Ok(Self::None),
            other => Err(ApiErr::bad(format!("unsupported boot view: {other}"))),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Tasks => "tasks",
            Self::Inbox => "inbox",
            Self::Waiting => "waiting",
            Self::Agents => "agents",
            Self::Flywheel => "flywheel",
            Self::Quota => "quota",
            Self::Models => "models",
            Self::Settings => "settings",
            Self::Plugins => "plugins",
            Self::Diff => "diff",
            Self::Views => "views",
            Self::None => "none",
        }
    }
}

/// Canonical `GET /api/boot` response envelope (`specs/instant-local-ui.md` §5.2 `M1.1`).
#[derive(Debug, Serialize)]
struct BootPayload {
    as_of_seq: u64,
    store_uid: String,
    schema_version: u64,
    domain_revs: BTreeMap<String, u64>,
    viewer_revs: BTreeMap<String, u64>,
    chrome_summary: Value,
    active_seed: Value,
}

fn digest_rev_vectors(
    domain_revs: &BTreeMap<String, u64>,
    viewer_revs: &BTreeMap<String, u64>,
    extra: &[u64],
) -> String {
    let mut h = Sha256::new();
    h.update(b"imp-boot-revs-v1\0");
    h.update((domain_revs.len() as u64).to_le_bytes());
    for (k, v) in domain_revs {
        h.update((k.len() as u32).to_le_bytes());
        h.update(k.as_bytes());
        h.update(v.to_le_bytes());
    }
    h.update((viewer_revs.len() as u64).to_le_bytes());
    for (k, v) in viewer_revs {
        h.update((k.len() as u32).to_le_bytes());
        h.update(k.as_bytes());
        h.update(v.to_le_bytes());
    }
    for v in extra {
        h.update(v.to_le_bytes());
    }
    let d = h.finalize();
    let mut out = String::with_capacity(16);
    for b in &d[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn compute_boot_etag(
    table: &DomainRevTable,
    store_id: &str,
    meta: &crate::rev_table::RevStoreMeta,
    viewer_scope: &str,
    target_view: (BootView, &str),
    revs: (&BTreeMap<String, u64>, &BTreeMap<String, u64>),
) -> String {
    let (view, eff_channel) = target_view;
    let (domain_revs, viewer_revs) = revs;
    let domain_sum = domain_revs
        .values()
        .copied()
        .chain([table.channel_registry_rev(), table.stalled_actor_rev()])
        .fold(0u64, u64::saturating_add);
    let viewer_sum = viewer_revs.values().copied().fold(0u64, u64::saturating_add);
    let rev_vec = digest_rev_vectors(
        domain_revs,
        viewer_revs,
        &[table.channel_registry_rev(), table.stalled_actor_rev()],
    );
    let qhash = compute_domain_qhash(
        store_id,
        &meta.store_uid,
        meta.schema_version,
        &[
            ("view", view.as_str()),
            ("ch", eff_channel),
            ("rv", rev_vec.as_str()),
        ],
    );
    format_domain_rev_etag("boot", &meta.store_uid, viewer_scope, domain_sum, viewer_sum, &qhash)
}

/// Strips conditional-GET and compression headers before invoking an in-process read handler so
/// the sub-handler always returns uncompressed cached `200 OK` JSON while preserving viewer/auth.
fn seed_subrequest_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = headers.clone();
    out.remove(header::IF_NONE_MATCH);
    out.remove(header::IF_MODIFIED_SINCE);
    out.remove(header::ACCEPT_ENCODING);
    out
}

async fn decode_seed_response(resp: Response, label: &str) -> Result<Value, ApiErr> {
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), MAX_INTERNAL_SEED_BYTES)
        .await
        .map_err(|e| ApiErr::from(format!("read {label} seed body: {e}")))?;
    if !status.is_success() {
        let msg = String::from_utf8_lossy(&bytes);
        return Err(ApiErr(status, format!("{label} seed failed: {msg}")));
    }
    serde_json::from_slice(&bytes)
        .map_err(|e| ApiErr::from(format!("decode {label} seed json: {e}")))
}

fn store_query_map(store_id: &str, extra: &[(&str, String)]) -> HashMap<String, String> {
    let mut m = HashMap::with_capacity(extra.len() + 1);
    m.insert("store_id".to_string(), store_id.to_string());
    for (k, v) in extra {
        m.insert((*k).to_string(), v.clone());
    }
    m
}

async fn build_active_seed(
    state: &AppState,
    target: &MountedStore,
    headers: &HeaderMap,
    auth: Option<Extension<AuthContext>>,
    view: BootView,
    eff_channel: &str,
) -> Result<Value, ApiErr> {
    let sub_headers = seed_subrequest_headers(headers);
    let sid = target.store_id.as_str();
    match view {
        BootView::Chat => {
            let ch_resp = crate::api_feed::handle_get_channels(
                State(state.clone()),
                Method::GET,
                sub_headers.clone(),
                auth.clone(),
                Query(ChannelsQueryParams {
                    store_id: Some(target.store_id.clone()),
                }),
            )
            .await
            .into_response();
            let channels_val = decode_seed_response(ch_resp, "channels").await?;
            let feed_resp = crate::api_feed::handle_get_feed(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(FeedQueryParams {
                    store_id: Some(target.store_id.clone()),
                    channel: Some(eff_channel.to_string()),
                    limit: Some(BOOT_FEED_SEED_LIMIT),
                    ..Default::default()
                }),
            )
            .await
            .into_response();
            let mut feed_val = decode_seed_response(feed_resp, "feed").await?;
            // Avoid duplicating channel metadata inside both `active_seed.channels` and `feed`.
            if let Some(obj) = feed_val.as_object_mut() {
                obj.remove("channels");
            }
            let channels = channels_val
                .get("channels")
                .cloned()
                .unwrap_or_else(|| json!([]));
            Ok(json!({
                "view": view.as_str(),
                "store_id": sid,
                "channel": eff_channel,
                "channels": channels,
                "feed": feed_val,
            }))
        }
        BootView::Tasks => {
            let pairs = vec![
                ("store_id".to_string(), target.store_id.clone()),
                ("limit".to_string(), BOOT_TASKS_SEED_LIMIT.to_string()),
            ];
            let resp = crate::api_tasks::handle_get_tasks(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(pairs),
            )
            .await?;
            let data = decode_seed_response(resp, "tasks").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "tasks": data }))
        }
        BootView::Inbox => {
            let q = store_query_map(sid, &[("limit", BOOT_INBOX_SEED_LIMIT.to_string())]);
            let resp = crate::api_inbox::handle_get_inbox(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(q),
            )
            .await?;
            let data = decode_seed_response(resp, "inbox").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "inbox": data }))
        }
        BootView::Waiting => {
            let resp = crate::api::handle_get_waiting(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(store_query_map(sid, &[])),
            )
            .await?;
            let data = decode_seed_response(resp, "waiting").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "waiting": data }))
        }
        BootView::Agents => {
            let resp = crate::api_agents::handle_get_agents(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(store_query_map(sid, &[])),
            )
            .await?;
            let data = decode_seed_response(resp, "agents").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "agents": data }))
        }
        BootView::Flywheel => {
            let resp = crate::api_flywheel_health_hot::handle_get_flywheel_health(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(store_query_map(sid, &[])),
            )
            .await?;
            let data = decode_seed_response(resp, "flywheel").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "flywheel": data }))
        }
        BootView::Quota => {
            let resp = crate::api::handle_get_quota_summary(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(store_query_map(sid, &[])),
            )
            .await?;
            let data = decode_seed_response(resp, "quota").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "quota": data }))
        }
        BootView::Models => {
            let resp = crate::api_agents::handle_get_models_catalog(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(store_query_map(sid, &[])),
            )
            .await?;
            let data = decode_seed_response(resp, "models").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "models": data }))
        }
        BootView::Settings => {
            let uri = Uri::from_static("/api/settings?view=values");
            let resp = crate::api_settings::handle_get_settings(
                State(state.clone()),
                Method::GET,
                uri,
                sub_headers,
                auth,
            )
            .await;
            let data = decode_seed_response(resp, "settings").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "settings": data }))
        }
        BootView::Plugins => {
            let resp = crate::api_ops::handle_get_plugins(
                State(state.clone()),
                Method::GET,
                sub_headers,
                auth,
                Query(store_query_map(sid, &[])),
            )
            .await?;
            let data = decode_seed_response(resp, "plugins").await?;
            Ok(json!({ "view": view.as_str(), "store_id": sid, "plugins": data }))
        }
        BootView::Diff | BootView::Views | BootView::None => {
            Ok(json!({ "view": view.as_str(), "store_id": sid }))
        }
    }
}

fn gzip_encode(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(raw).map_err(|e| format!("gzip boot: {e}"))?;
    enc.finish().map_err(|e| format!("gzip boot finish: {e}"))
}

fn try_fit_boot_budget(raw: &[u8]) -> Result<Option<Option<Bytes>>, String> {
    if raw.len() > MAX_BOOT_RAW_BYTES {
        return Ok(None);
    }
    // Payloads well below `60 KiB` raw never need trimming and compress strictly within budget.
    if raw.len() <= MAX_BOOT_GZIP_BYTES - 2048 {
        return Ok(Some(None));
    }
    let gz = gzip_encode(raw)?;
    if gz.len() <= MAX_BOOT_GZIP_BYTES {
        // Reuse the verified gzip buffer directly on the wire to avoid double-compressing and
        // guarantee exact parity with the `60 KiB` wire ceiling even on high-entropy payloads.
        Ok(Some(Some(Bytes::from(gz))))
    } else {
        Ok(None)
    }
}

fn shrink_len(cur: usize) -> usize {
    if cur <= 1 {
        0
    } else {
        (cur * 2) / 3
    }
}

fn trim_feed_posts(feed: &mut Map<String, Value>) -> bool {
    let Some(posts) = feed.get_mut("posts").and_then(Value::as_array_mut) else {
        return false;
    };
    if posts.is_empty() {
        return false;
    }
    // `/api/feed` orders `posts` chronologically (oldest -> newest) and anchors `next_cursor` at
    // `posts.first()`, so drop older entries from the front to preserve the newest messages.
    let keep = shrink_len(posts.len());
    let drop_count = posts.len().saturating_sub(keep);
    let last_dropped_cursor = drop_count
        .checked_sub(1)
        .and_then(|idx| posts.get(idx))
        .and_then(|p| {
            let ts = p.get("created_at").and_then(Value::as_i64)?;
            let id = p.get("id").and_then(Value::as_str)?;
            Some(json!({ "before_ts": ts, "before_id": id }))
        });
    posts.drain(..drop_count);
    let kept_ids: BTreeSet<String> = posts
        .iter()
        .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
        .collect();
    let cursor = posts
        .first()
        .and_then(|oldest| {
            let ts = oldest.get("created_at").and_then(Value::as_i64)?;
            let id = oldest.get("id").and_then(Value::as_str)?;
            Some(json!({ "before_ts": ts, "before_id": id }))
        })
        .or(last_dropped_cursor);
    feed.insert("has_more".to_string(), Value::Bool(true));
    if let Some(cur) = cursor {
        feed.insert("next_cursor".to_string(), cur);
    }
    if let Some(nt) = feed.get_mut("node_tags").and_then(Value::as_array_mut) {
        nt.retain(|entry| {
            entry
                .get("node_id")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                .is_some_and(|id| kept_ids.contains(id))
        });
    }
    for map_key in ["node_tags", "reply_summaries", "reactions", "derived_goals"] {
        if let Some(m) = feed.get_mut(map_key).and_then(Value::as_object_mut) {
            m.retain(|k, _| kept_ids.contains(k));
        }
    }
    if let Some(edges) = feed.get_mut("edges").and_then(Value::as_array_mut) {
        edges.retain(|e| {
            let src = e.get("src").and_then(Value::as_str).unwrap_or("");
            let dst = e.get("dst").and_then(Value::as_str).unwrap_or("");
            kept_ids.contains(src) || kept_ids.contains(dst)
        });
    }
    true
}

fn trim_nested_array(seed: &mut Map<String, Value>, outer: &str, inner: &str) -> bool {
    let Some(obj) = seed.get_mut(outer).and_then(Value::as_object_mut) else {
        return false;
    };
    let Some(arr) = obj.get_mut(inner).and_then(Value::as_array_mut) else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    let keep = shrink_len(arr.len());
    arr.truncate(keep);
    obj.insert("truncated".to_string(), Value::Bool(true));
    true
}

fn trim_active_seed_step(active_seed: &mut Value, eff_channel: &str) -> bool {
    let Some(seed) = active_seed.as_object_mut() else {
        return false;
    };
    if let Some(feed) = seed.get_mut("feed").and_then(Value::as_object_mut) {
        if trim_feed_posts(feed) {
            seed.insert("seed_truncated".to_string(), Value::Bool(true));
            return true;
        }
    }
    if let Some(chs) = seed.get_mut("channels").and_then(Value::as_array_mut) {
        if chs.len() > 1 {
            let keep = shrink_len(chs.len()).max(1);
            let mut active = chs
                .iter()
                .find(|c| c.get("id").and_then(Value::as_str) == Some(eff_channel))
                .cloned();
            chs.truncate(keep);
            if let Some(act) = active.take() {
                if !chs
                    .iter()
                    .any(|c| c.get("id").and_then(Value::as_str) == Some(eff_channel))
                {
                    chs[keep - 1] = act;
                }
            }
            seed.insert("seed_truncated".to_string(), Value::Bool(true));
            return true;
        }
    }
    for (outer, inner) in [
        ("tasks", "tasks"),
        ("tasks", "items"),
        ("inbox", "items"),
        ("waiting", "items"),
        ("agents", "agents"),
        ("models", "models"),
        ("models", "providers"),
        ("plugins", "plugins"),
        ("quota", "profiles"),
        ("quota", "items"),
    ] {
        if trim_nested_array(seed, outer, inner) {
            seed.insert("seed_truncated".to_string(), Value::Bool(true));
            return true;
        }
    }
    // Final fallback if a single non-array seed blob (e.g. giant settings/flywheel payload)
    // breaches `60 KiB` gzip / `240 KiB` raw: drop the domain payload key while keeping
    // `{ view, store_id, seed_truncated: true }` so the client can fetch the full route directly.
    for key in [
        "feed", "channels", "tasks", "inbox", "waiting", "agents", "flywheel", "quota", "models",
        "settings", "plugins",
    ] {
        if seed.remove(key).is_some() {
            seed.insert("seed_truncated".to_string(), Value::Bool(true));
            return true;
        }
    }
    false
}

fn encode_within_boot_budget(
    payload: &mut BootPayload,
    eff_channel: &str,
) -> Result<(Vec<u8>, Option<Bytes>), String> {
    loop {
        let raw = serde_json::to_vec(payload).map_err(|e| format!("encode boot json: {e}"))?;
        if let Some(pre_gzip) = try_fit_boot_budget(&raw)? {
            return Ok((raw, pre_gzip));
        }
        if !trim_active_seed_step(&mut payload.active_seed, eff_channel) {
            let gz = gzip_encode(&raw).ok().map(Bytes::from);
            return Ok((raw, gz));
        }
    }
}

/// Pre-warms the critical `/api/boot` read caches (`DomainRevTable`, `ChromeSummary`, and the
/// default `main` feed head when `auth_token` is unset) before `/readyz` flips to `200`.
pub(crate) async fn warm_boot_caches(state: &AppState, target: &MountedStore) {
    let _ = ensure_rev_table_fresh(state, target, true, true).await;
    let headers = HeaderMap::new();
    let viewer = ViewerIdentity::from_request(&state.cfg, &headers);
    let chrome_fut = crate::sse::compute_chrome_summary_cached(
        &state.cfg,
        &state.read_cache,
        &target.store_path,
        &target.store_id,
        &target.store,
        &viewer,
    );
    let feed_fut = async {
        if state.cfg.auth_token.is_none() {
            let _ = crate::api_feed::handle_get_feed(
                State(state.clone()),
                Method::GET,
                headers,
                None,
                Query(FeedQueryParams {
                    store_id: Some(target.store_id.clone()),
                    channel: Some(impromptu_swarm::MAIN_CHANNEL.to_string()),
                    limit: Some(BOOT_FEED_SEED_LIMIT),
                    ..Default::default()
                }),
            )
            .await;
        }
    };
    let _ = tokio::join!(chrome_fut, feed_fut);
}

/// `GET /api/boot?view=&channel=&store_id=` — single-RTT bootstrap with `O(1)` pre-query `304`.
async fn compute_boot_chrome_summary(
    s: &AppState,
    t: &MountedStore,
    table: &DomainRevTable,
    headers: &HeaderMap,
    as_of_seq: u64,
) -> Result<Value, ApiErr> {
    let viewer = ViewerIdentity::from_request(&s.cfg, headers);
    let (raw, _) = crate::sse::compute_chrome_summary_cached(
        &s.cfg,
        &s.read_cache,
        &t.store_path,
        &t.store_id,
        &t.store,
        &viewer,
    )
    .await?;
    let revs = crate::chrome_summary::ChromeExtrasRevs::capture(table);
    let extras = s
        .read_cache
        .chrome_extras
        .get_or_refresh(
            crate::chrome_summary::ChromeExtrasReq {
                cfg: &s.cfg,
                store: &t.store,
                store_path: &t.store_path,
                store_id: &t.store_id,
                viewer: &viewer,
                now_ms: impromptu_store::epoch_now_ms(),
            },
            revs,
            crate::chrome_summary::ChromeExtrasDirty::default(),
        )
        .await?
        .value;
    let (_, framed) =
        crate::chrome_summary::splice_chrome_summary_frame(as_of_seq, &raw, &extras)
            .ok_or_else(|| ApiErr::from("failed to splice chrome_summary".to_string()))?;
    serde_json::from_str(&framed).map_err(|e| ApiErr::from(format!("decode chrome_summary: {e}")))
}

pub(crate) async fn finish_boot_response(
    state: AppState,
    target: MountedStore,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    req_view: (BootView, Option<&str>),
) -> Result<Response, ApiErr> {
    let (view, req_channel) = req_view;
    let auth_ref = auth.as_ref().map(|e| &e.0);

    // Reconcile out-of-process SQLite/telemetry/config mutations only when file metadata moved;
    // when untouched, this returns in `O(1)` with zero SQLite queries or `blocking(...)` spawns.
    let table = ensure_rev_table_fresh(&state, &target, true, true).await?;
    let mut eff_channel = req_channel
        .map(|c| table.resolve_effective_channel(c))
        .unwrap_or_else(|| impromptu_swarm::MAIN_CHANNEL.to_string());
    let mut feed_key = feed_domain(&eff_channel);

    // Snapshot watermark + revision maps BEFORE assembling projections so any concurrent commit
    // with `seq > as_of_seq` is cleanly replayed by the client's SSE stream without gaps.
    let mut meta = table.meta_snapshot();
    let mut ddl_gen = table.ddl_reset_gen();
    let mut domain_revs = table.domain_revs_snapshot(&[feed_key.as_str()]);
    let principal = resolve_viewer_principal(&state.cfg, &headers, auth_ref);
    let principal_hash = viewer_principal_hash(&principal);
    let mut viewer_revs = table.viewer_revs_snapshot(&principal_hash);
    let viewer_scope = compute_viewer_etag_scope(&state.cfg, &headers, auth_ref);
    let mut etag = compute_boot_etag(
        &table,
        &target.store_id,
        &meta,
        &viewer_scope,
        (view, &eff_channel),
        (&domain_revs, &viewer_revs),
    );

    if (method == Method::GET || method == Method::HEAD)
        && headers.contains_key(header::IF_NONE_MATCH)
        && if_none_match_weak(&headers, &etag)
    {
        table.record_prequery_304_hit();
        return Ok(build_domain_not_modified(&etag, false));
    }

    // Run one-time idempotent plugin-registry seeding BEFORE taking the pre-read revision snapshot
    // so cold-start request #1 includes post-seed `plugins`/`channels` revs without ever adopting
    // post-read `domain_revs` (preventing TOCTOU over concurrent settings/plugins/models/quota writes).
    if !table.plugins_table_seeded() {
        let (cache, cfg, st_clone, sp_clone) = (
            std::sync::Arc::clone(&state.read_cache),
            state.cfg.clone(),
            target.store.clone(),
            target.store_path.clone(),
        );
        let _ = crate::server::blocking(move || {
            let _ = cache.get_or_seed_plugin_registry(
                &st_clone,
                &sp_clone,
                cfg.config_path.as_deref(),
                &cfg.plugin_roots,
                &cfg.builtin_plugin_roots,
                &cfg.embedded_plugin_assets,
            );
            Ok(())
        })
        .await;
        eff_channel = req_channel
            .map(|c| table.resolve_effective_channel(c))
            .unwrap_or_else(|| impromptu_swarm::MAIN_CHANNEL.to_string());
        feed_key = feed_domain(&eff_channel);
        meta = table.meta_snapshot();
        ddl_gen = table.ddl_reset_gen();
        domain_revs = table.domain_revs_snapshot(&[feed_key.as_str()]);
        viewer_revs = table.viewer_revs_snapshot(&principal_hash);
        etag = compute_boot_etag(
            &table,
            &target.store_id,
            &meta,
            &viewer_scope,
            (view, &eff_channel),
            (&domain_revs, &viewer_revs),
        );
    }

    let chrome_summary =
        compute_boot_chrome_summary(&state, &target, &table, &headers, meta.head_seq).await?;
    let active_seed = Box::pin(build_active_seed(
        &state,
        &target,
        &headers,
        auth,
        view,
        &eff_channel,
    ))
    .await?;

    // Absorb ONLY a one-time idempotent `ensure_table` `schema_version` advance when every single
    // domain rev, viewer rev, `head_seq`, `store_uid`, and `ddl_reset_gen` stayed identical across
    // the read — never adopting post-read `domain_revs` from concurrent non-event mutations.
    let post_meta = table.meta_snapshot();
    let (schema_version, out_etag) = if post_meta.schema_version != meta.schema_version
        && table.ddl_reset_gen() == ddl_gen
        && post_meta.store_uid == meta.store_uid
        && post_meta.head_seq == meta.head_seq
        && table.domain_revs_snapshot(&[feed_key.as_str()]) == domain_revs
        && table.viewer_revs_snapshot(&principal_hash) == viewer_revs
    {
        let refreshed = compute_boot_etag(
            &table,
            &target.store_id,
            &post_meta,
            &viewer_scope,
            (view, &eff_channel),
            (&domain_revs, &viewer_revs),
        );
        (post_meta.schema_version, refreshed)
    } else {
        (meta.schema_version, etag)
    };

    let mut payload = BootPayload {
        as_of_seq: meta.head_seq,
        store_uid: meta.store_uid,
        schema_version,
        domain_revs,
        viewer_revs,
        chrome_summary,
        active_seed,
    };
    let (raw, pre_gzip) = encode_within_boot_budget(&mut payload, &eff_channel)?;
    Ok(build_private_weak_etag_response(
        &method,
        &headers,
        out_etag,
        Bytes::from(raw),
        pre_gzip,
    ))
}

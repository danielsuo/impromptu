//! Single-RTT `GET /api/boot?view=&channel=&store_id=` route (`specs/instant-local-ui.md` §5.2 M1.1).
//!
//! Returns `{ as_of_seq, store_uid, schema_version, domain_revs, viewer_revs, chrome_summary,
//! active_seed }` in one authenticated HTTP round-trip (`<= 60 KB` gzipped) with `O(1)` pre-query
//! `304 Not Modified` short-circuiting against [`crate::rev_table::DomainRevTable`]. Per-view
//! seed assembly and bounded payload projection live in [`crate::boot_seed`].

use crate::auth::AuthContext;
use crate::boot_seed::{BootView, finish_boot_response};
use crate::multistore::{extract_store_id_param, resolve_target_store};
use crate::server::{ApiErr, AppState};
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, Method};
use axum::response::Response;
use std::collections::HashMap;

pub(crate) async fn handle_get_boot(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
) -> Result<Response, ApiErr> {
    let view = BootView::parse(q.get("view").map(String::as_str))?;
    let sid = extract_store_id_param(&q, None)?;
    let target = resolve_target_store(&state, sid.as_deref())?;
    let channel = q.get("channel").map(String::as_str);
    finish_boot_response(state, target, method, headers, auth, (view, channel)).await
}

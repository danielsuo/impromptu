//! Read-only RPC-source hydration and door-gated `POST /api/views/action` relay
//! for declarative `imp.view@1` views (zero `impromptu_views` dependency).

use super::{
    clean_id, disabled_resp, find_unshadowed_projected_for_ctx, forbidden, internal_err, ReqCtx,
};
use crate::auth::AuthContext;
use crate::plugins::disabled_plugin_names_or_warn;
use crate::server::{blocking, ApiErr, AppState};
use crate::surface_verify::{clamp_tainted_manifest, is_taint_safe_capability, VerifiedViewSpec};
use crate::view_compiler::{UiDocument, UiNode, UiRoot};
use axum::body::{to_bytes, Bytes};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::Extension;
use impromptu_services::blocks::is_proto_segment;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const MAX_RENDER_PARAMS_BYTES: usize = 4096;
const MAX_RPC_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const MAX_RPC_STRING_BYTES: usize = 512;

fn strip_node_commands(node: &mut UiNode, keep: &BTreeSet<String>) {
    node.on.retain(|_, b| keep.contains(&b.command));
    if let Some(ref mut children) = node.children {
        for ch in children {
            strip_node_commands(ch, keep);
        }
    }
    if let Some(ref mut each) = node.each {
        strip_node_commands(&mut each.template, keep);
    }
}

pub(crate) fn clamp_doc_read_only(doc: &mut UiDocument) {
    doc.commands.retain(|c| {
        c.door == "read"
            && !c.op.contains_key("call")
            && c.capabilities.iter().all(|cap| is_taint_safe_capability(cap))
    });
    let keep: BTreeSet<String> = doc.commands.iter().map(|c| c.id.clone()).collect();
    if let UiRoot::Node(ref mut root) = doc.root {
        strip_node_commands(root, &keep);
    }
    for n in &mut doc.nodes {
        strip_node_commands(n, &keep);
    }
    if let Some(mf) = doc.capabilities.take() {
        doc.capabilities = Some(clamp_tainted_manifest(&mf, true));
    }
}

/// Parses optional `?params=<json>` query overrides strictly scoped to declared `spec.params`.
pub(super) fn parse_render_param_overrides(
    raw: Option<&str>,
    spec: &Value,
) -> Result<BTreeMap<String, Value>, ApiErr> {
    let Some(txt) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(BTreeMap::new());
    };
    if txt.len() > MAX_RENDER_PARAMS_BYTES {
        return Err(ApiErr::bad("query 'params' exceeds 4096 bytes"));
    }
    let parsed: Value = serde_json::from_str(txt)
        .map_err(|e| ApiErr::bad(format!("invalid query 'params' JSON: {e}")))?;
    let Some(obj) = parsed.as_object() else {
        return Err(ApiErr::bad("query 'params' must be a JSON object"));
    };
    let declared = spec.get("params").and_then(Value::as_object);
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        if is_proto_segment(k) || !declared.is_some_and(|d| d.contains_key(k)) {
            continue;
        }
        let ok = match v {
            Value::String(s) => s.len() <= 256,
            Value::Bool(_) => true,
            Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
            Value::Array(a) => a.len() <= 64 && a.iter().all(|x| x.as_str().is_some_and(|s| s.len() <= 128)),
            Value::Null | Value::Object(_) => false,
        };
        if ok {
            out.insert(k.clone(), v.clone());
        }
    }
    Ok(out)
}

fn scalar_param_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) if n.as_f64().is_some_and(f64::is_finite) => Some(n.to_string()),
        _ => None,
    }
}

fn collect_referenced_top_keys(v: &Value, out: &mut BTreeSet<String>) {
    match v {
        Value::String(s) => {
            let t = s.trim();
            if let Some(rest) = t.strip_prefix("$row.").or_else(|| t.strip_prefix("$selected.")) {
                if let Some(first) = rest.split('.').next().filter(|k| !k.is_empty() && !is_proto_segment(k)) {
                    out.insert(first.to_string());
                }
            }
        }
        Value::Array(a) => {
            for x in a { collect_referenced_top_keys(x, out); }
        }
        Value::Object(m) => {
            for x in m.values() { collect_referenced_top_keys(x, out); }
        }
        _ => {}
    }
}

fn trim_value(v: &Value, depth: usize) -> Value {
    if depth > 4 {
        return Value::Null;
    }
    match v {
        Value::String(s) if s.len() > MAX_RPC_STRING_BYTES => {
            let mut end = MAX_RPC_STRING_BYTES;
            while end > 0 && !s.is_char_boundary(end) { end -= 1; }
            Value::String(format!("{}…", &s[..end]))
        }
        Value::Object(m) => Value::Object(
            m.iter()
                .filter(|(k, _)| !is_proto_segment(k))
                .map(|(k, x)| (k.clone(), trim_value(x, depth + 1)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().take(16).map(|x| trim_value(x, depth + 1)).collect()),
        other => other.clone(),
    }
}

fn project_row(row: &Value, keep: &BTreeSet<String>) -> Value {
    let Some(obj) = row.as_object() else { return trim_value(row, 0) };
    let mut out = Map::new();
    for (k, v) in obj {
        if !is_proto_segment(k) && (keep.is_empty() || keep.contains(k)) {
            out.insert(k.clone(), trim_value(v, 0));
        }
    }
    Value::Object(out)
}

fn project_rpc_payload(payload: &Value, rows_path: Option<&str>, keep: &BTreeSet<String>) -> Value {
    let Some(rp) = rows_path.map(str::trim).filter(|s| !s.is_empty()) else {
        return match payload {
            Value::Array(a) => Value::Array(a.iter().map(|r| project_row(r, keep)).collect()),
            Value::Object(_) => project_row(payload, keep),
            _ => Value::Null,
        };
    };
    let segs: Vec<&str> = rp.split('.').collect();
    let mut cur = payload;
    for seg in &segs {
        let Some(next) = cur.get(*seg) else { return Value::Null };
        cur = next;
    }
    let mut wrapped = match cur {
        Value::Array(a) => Value::Array(a.iter().map(|r| project_row(r, keep)).collect()),
        Value::Object(_) => project_row(cur, keep),
        _ => Value::Null,
    };
    for seg in segs.into_iter().rev() {
        wrapped = Value::Object(Map::from_iter([(seg.to_string(), wrapped)]));
    }
    wrapped
}

fn manifest_grants_read(granted: Option<&Value>, scope: &str) -> bool {
    let req = format!("state.read:{scope}");
    granted
        .and_then(|g| g.get("capabilities"))
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .any(|c| c == req || c == "state.read")
        })
}

async fn read_json_response(resp: Response) -> Option<Value> {
    if resp.status() != StatusCode::OK {
        return None;
    }
    let bytes = to_bytes(resp.into_body(), MAX_RPC_RESPONSE_BYTES).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

async fn plugin_is_disabled(ctx: &ReqCtx<'_>, plugin: &str) -> Result<bool, ApiErr> {
    let st = ctx.target.store.clone();
    let cfg_path = ctx.s.cfg.config_path.clone();
    let name = plugin.to_string();
    blocking(move || Ok(disabled_plugin_names_or_warn(&st, cfg_path.as_deref()).contains(&name))).await
}

/// Verifies an `imp.view@1` spec, resolves `?params=` overrides, and hydrates read-only
/// `rpc.endpoint` snapshots before `compile_render_payload` runs on the blocking pool.
pub(super) async fn prepare_view_render_inputs(
    ctx: &ReqCtx<'_>,
    headers: &HeaderMap,
    auth: Option<&Extension<AuthContext>>,
    spec: &Value,
    granted_manifest: Option<&Value>,
    raw_params: Option<&str>,
    eff_tainted: bool,
) -> Result<(BTreeMap<String, Value>, BTreeMap<String, Value>), ApiErr> {
    let param_overrides = parse_render_param_overrides(raw_params, spec)?;
    let has_rpc = spec
        .get("sources")
        .and_then(Value::as_object)
        .is_some_and(|m| m.values().any(|s| s.pointer("/rpc/endpoint").is_some()));
    if !has_rpc {
        return Ok((BTreeMap::new(), param_overrides));
    }
    let raw = serde_json::to_string(spec)
        .map_err(|e| ApiErr::bad(format!("failed to encode ViewSpec: {e}")))?;
    let verified = crate::surface_verify::verify_view_spec_json(&raw, eff_tainted).map_err(|ds| {
        let msg = ds.iter().take(3).map(|d| format!("{} [{}]: {}", d.path, d.code, d.message)).collect::<Vec<_>>().join("; ");
        ApiErr::bad(format!("invalid ViewSpec: {msg}"))
    })?;
    let rpc_payloads =
        snapshot_rpc_sources(ctx, headers, auth, &verified, granted_manifest, &param_overrides).await?;
    Ok((rpc_payloads, param_overrides))
}

/// Rejects duplicate JSON object keys (including duplicate `$.spec.sources`) on `views/class_save`.
pub(super) fn reject_duplicate_save_keys(bytes: &[u8]) -> Result<(), ApiErr> {
    let txt = std::str::from_utf8(bytes).map_err(|e| ApiErr::bad(format!("invalid UTF-8: {e}")))?;
    if let Err(ds) = crate::surface_verify::parse_json_no_duplicate_keys(txt) {
        let msg = ds.iter().take(3).map(|d| format!("{} [{}]: {}", d.path, d.code, d.message)).collect::<Vec<_>>().join("; ");
        return Err(ApiErr::bad(msg));
    }
    Ok(())
}

/// Hydrates bounded, read-only, allowlisted same-origin `rpc.endpoint` sources in-process,
/// deduplicating identical `(endpoint, query)` fetches and projecting rows to referenced keys.
pub(super) async fn snapshot_rpc_sources(
    ctx: &ReqCtx<'_>,
    headers: &HeaderMap,
    auth: Option<&Extension<AuthContext>>,
    verified: &VerifiedViewSpec,
    granted_manifest: Option<&Value>,
    param_overrides: &BTreeMap<String, Value>,
) -> Result<BTreeMap<String, Value>, ApiErr> {
    let has_rpc = verified.spec.sources.values().any(|s| s.rpc.as_ref().and_then(|r| r.endpoint.as_deref()).is_some());
    if !has_rpc {
        return Ok(BTreeMap::new());
    }
    let mut eff_params: BTreeMap<String, Value> = verified
        .spec
        .params
        .iter()
        .map(|(k, d)| (k.clone(), d.default.clone()))
        .collect();
    for (k, v) in param_overrides {
        eff_params.insert(k.clone(), v.clone());
    }
    let mut keep = BTreeSet::new();
    if let Ok(spec_json) = serde_json::to_value(&verified.spec) {
        collect_referenced_top_keys(&spec_json, &mut keep);
    }
    let mut clean_headers = headers.clone();
    clean_headers.remove(header::ACCEPT_ENCODING);
    clean_headers.remove(header::IF_NONE_MATCH);
    clean_headers.remove(header::IF_MODIFIED_SINCE);

    type RpcFetchKey = (String, Vec<(String, String)>);
    let mut fetched: HashMap<RpcFetchKey, Option<Value>> = HashMap::new();
    let mut fw_disabled: Option<bool> = None;
    let mut out = BTreeMap::new();

    for (name, src) in &verified.spec.sources {
        let Some(rpc) = src.rpc.as_ref() else { continue };
        let Some(ep) = rpc.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let is_fw = matches!(
            ep,
            "/api/flywheel/dashboard" | "/api/flywheel/health" | "/api/flywheel/triage"
        );
        if !is_fw {
            continue;
        }
        if !manifest_grants_read(granted_manifest, "flywheel") {
            return Err(forbidden(format!(
                "E_CAPABILITY_DENIED: source '{name}' requires granted 'state.read:flywheel'"
            )));
        }
        let disabled = match fw_disabled {
            Some(d) => d,
            None => {
                let d = plugin_is_disabled(ctx, "flywheel").await?;
                fw_disabled = Some(d);
                d
            }
        };
        if disabled {
            continue;
        }
        let mut qmap = HashMap::new();
        for (qk, qv) in &rpc.query {
            if matches!(qk.as_str(), "store" | "store_id") || is_proto_segment(qk) {
                continue;
            }
            let resolved = if let Some(pk) = qv.trim().strip_prefix("$params.") {
                eff_params.get(pk).and_then(scalar_param_str).unwrap_or_default()
            } else {
                qv.clone()
            };
            let trimmed = resolved.trim();
            if !trimmed.is_empty() {
                qmap.insert(qk.clone(), trimmed.to_string());
            }
        }
        qmap.insert("store_id".to_string(), ctx.target.store_id.clone());
        let mut sorted: Vec<(String, String)> = qmap.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        sorted.sort();
        let cache_key = (ep.to_string(), sorted);
        let payload = if let Some(hit) = fetched.get(&cache_key) {
            hit.clone()
        } else {
            let resp_res = match ep {
                "/api/flywheel/dashboard" => {
                    crate::api_flywheel_hot::handle_get_flywheel_dashboard(
                        State(ctx.s.clone()),
                        Method::GET,
                        clean_headers.clone(),
                        Query(qmap),
                    )
                    .await
                }
                "/api/flywheel/health" => {
                    crate::api_flywheel_health_hot::handle_get_flywheel_health(
                        State(ctx.s.clone()),
                        Method::GET,
                        clean_headers.clone(),
                        auth.cloned(),
                        Query(qmap),
                    )
                    .await
                }
                "/api/flywheel/triage" => {
                    crate::flywheel_rpc::handle_get_flywheel_triage(
                        State(ctx.s.clone()),
                        Method::GET,
                        clean_headers.clone(),
                        auth.cloned(),
                        Query(qmap),
                    )
                    .await
                }
                _ => continue,
            };
            let val = match resp_res {
                Ok(resp) => read_json_response(resp).await,
                Err(_) => None,
            };
            fetched.insert(cache_key, val.clone());
            val
        };
        if let Some(val) = payload {
            out.insert(name.clone(), project_rpc_payload(&val, rpc.rows_path.as_deref(), &keep));
        }
    }
    Ok(out)
}

async fn verify_class_action_grant(ctx: &ReqCtx<'_>, class_id: &str, method: &str) -> Result<(), ApiErr> {
    let cid = clean_id(class_id, "class_id")?;
    let cls_val = if let Some(rec) = find_unshadowed_projected_for_ctx(ctx, &cid).await? {
        rec.get("class").cloned()
    } else {
        let mut p = ctx.store_map();
        p.insert("class_id".into(), json!(cid));
        let got = ctx.call("views/class_get", "view_class_get", Value::Object(p)).await?;
        if got.pointer("/record/class/page").is_some()
            || got.pointer("/record/owner").and_then(Value::as_str) == Some("local:widgets")
            || matches!(
                got.pointer("/record/class/origin").and_then(Value::as_str),
                Some("builtin" | "plugin")
            )
        {
            return Err(ApiErr::not_found(format!("view_class '{cid}' not found")));
        }
        got.pointer("/record/class").cloned()
    };
    let Some(cls) = cls_val else {
        return Err(ApiErr::not_found(format!("view_class '{cid}' not found")));
    };
    if matches!(cls.get("lifecycle").and_then(Value::as_str), Some("trashed" | "deleted")) {
        return Err(ApiErr::not_found(format!("view_class '{cid}' is not active")));
    }
    if cls.get("tainted").and_then(Value::as_bool) == Some(true)
        || cls.get("ring").and_then(Value::as_str) == Some("ring3b")
    {
        return Err(forbidden("E_TAINT_BLOCKED: tainted / Ring 3b views cannot invoke actions"));
    }
    let ring = cls.get("ring").and_then(Value::as_str).unwrap_or("");
    let first_party = matches!(ring, "ring1a" | "ring1b");
    if !first_party && cls.get("origin").and_then(Value::as_str) == Some("plugin") {
        let target_plugin = method.split('.').next().unwrap_or("");
        if cls.get("plugin").and_then(Value::as_str) != Some(target_plugin) {
            return Err(forbidden(format!(
                "E_CAPABILITY_DENIED: sandboxed plugin view '{cid}' cannot invoke '{target_plugin}' actions"
            )));
        }
    }
    let req_cap = format!("plugin.action:{method}");
    let granted = cls
        .pointer("/granted_manifest/capabilities")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().filter_map(Value::as_str).any(|c| c == req_cap));
    if !granted {
        return Err(forbidden(format!(
            "E_CAPABILITY_DENIED: view_class '{cid}' lacks granted capability '{req_cap}'"
        )));
    }
    Ok(())
}

fn require_confirmed_one_way(
    label: &str,
    door: &str,
    offline: bool,
    confirmed: bool,
) -> Result<(), ApiErr> {
    if offline {
        return Err(forbidden("E_OFFLINE_ONE_WAY: one-way actions fail closed while offline"));
    }
    if door != "one-way" || !confirmed {
        return Err(forbidden(format!(
            "E_CAPABILITY_DENIED: {label} requires confirmed one-way door"
        )));
    }
    Ok(())
}

async fn triage_requires_one_way(
    ctx: &ReqCtx<'_>,
    action: &str,
    binding_id: &str,
    requested_executor: Option<&str>,
) -> Result<bool, ApiErr> {
    if !matches!(action, "accept" | "reject") {
        return Ok(false);
    }
    let st = ctx.target.store.clone();
    let cfg_path = ctx.s.cfg.config_path.clone();
    let user_overlay = crate::api_settings::resolve_settings_paths(&ctx.s.cfg)
        .user_path
        .filter(|up| cfg_path.as_ref() != Some(up));
    let act = action.to_string();
    let bid = binding_id.to_string();
    let req_exec = requested_executor
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    blocking(move || {
        let (executors, sources) = crate::flywheel_index::load_flywheel_routing_strict(
            cfg_path.as_deref(),
            user_overlay.as_deref(),
        )
        .map_err(internal_err)?;
        let is_external = |id: Option<&str>| {
            id.map(str::trim).filter(|s| !s.is_empty()).is_some_and(|clean| {
                executors
                    .iter()
                    .find(|e| e.id.eq_ignore_ascii_case(clean))
                    .is_some_and(|e| e.kind.eq_ignore_ascii_case("external"))
            })
        };
        let node = st.node_get(&bid).map_err(ApiErr::from)?.filter(|n| !n.deleted);
        let body_str = |k: &str| {
            node.as_ref()
                .and_then(|n| n.body.get(k))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let bound_exec = body_str("executor_name");
        let has_execution_id = body_str("execution_id").is_some();
        if act == "reject" {
            return Ok(has_execution_id && is_external(bound_exec));
        }
        // `triage.rs` keeps an already-dispatched binding's `executor_name` on accept.
        if has_execution_id && is_external(bound_exec) {
            return Ok(true);
        }
        let enabled_exec = |id: &str| {
            executors
                .iter()
                .find(|e| e.enabled && e.id.eq_ignore_ascii_case(id))
                .map(|e| e.id.as_str())
        };
        let fallback_exec = || {
            let src_name = body_str("source_name")?;
            let from_src = sources
                .iter()
                .find(|s| s.id.eq_ignore_ascii_case(src_name))
                .and_then(|s| enabled_exec(&s.executor));
            let from_self = || {
                (src_name.starts_with("health:") || src_name.eq_ignore_ascii_case("shift_left"))
                    .then(|| {
                        sources
                            .iter()
                            .find(|s| s.enabled && s.kind == "self")
                            .and_then(|s| enabled_exec(&s.executor))
                    })
                    .flatten()
            };
            let default_exec = || {
                executors
                    .iter()
                    .find(|e| e.enabled && (e.kind == "impromptu" || e.id == "impromptu"))
                    .or_else(|| executors.iter().find(|e| e.enabled))
                    .map(|e| e.id.as_str())
            };
            from_src.or_else(from_self).or_else(default_exec)
        };
        let eff_exec = req_exec.as_deref().or(bound_exec).or_else(fallback_exec);
        Ok(is_external(eff_exec))
    })
    .await
}

/// Door-gated `POST /api/views/action` relay for declarative `imp.view@1` / `imp.doc@1`
/// `callAction` invocations. Routes verified first-party plugin actions to their existing
/// auth/idempotency-checked handlers and delegates remaining targets to legacy widget actions.
pub(super) async fn handle_view_action(
    State(s): State<AppState>,
    headers: HeaderMap,
    auth: Option<Extension<AuthContext>>,
    Query(q): Query<HashMap<String, String>>,
    bytes: Bytes,
) -> Result<Response, ApiErr> {
    let Some((ctx, body)) = ReqCtx::open_write(&s, &headers, auth.as_ref(), &q, &bytes, "views/action").await?
    else {
        return Ok(disabled_resp());
    };
    if body.get("tainted").and_then(Value::as_bool) == Some(true) {
        return Err(forbidden("E_TAINT_BLOCKED: tainted views cannot invoke mutating actions"));
    }
    let door = body.get("door").and_then(Value::as_str).unwrap_or("");
    if !matches!(door, "read" | "two-way" | "one-way") {
        return Err(ApiErr::bad("action 'door' must be read, two-way, or one-way"));
    }
    let offline = body.get("offline").and_then(Value::as_bool) == Some(true);
    let confirmed = body.get("confirmed").and_then(Value::as_bool) == Some(true);
    if door == "one-way" && offline {
        return Err(forbidden("E_OFFLINE_ONE_WAY: one-way actions fail closed while offline"));
    }
    if door == "one-way" && !confirmed {
        return Err(forbidden("E_CAPABILITY_DENIED: one-way actions require explicit confirmation"));
    }
    let method = body.get("method").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let mut parts = method.splitn(3, '.');
    let (Some(plugin), Some(kind), Some(action)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(ApiErr::bad(format!("invalid action method '{method}'")));
    };
    if !impromptu_core::plugin::is_valid_plugin_ident(plugin)
        || !impromptu_core::plugin::is_valid_plugin_ident(kind)
        || action.is_empty()
        || action.split('.').any(|seg| seg.is_empty() || is_proto_segment(seg))
    {
        return Err(ApiErr::bad(format!("invalid action method '{method}'")));
    }
    let cid = body
        .get("class_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiErr::bad("action 'class_id' is required"))?;
    verify_class_action_grant(&ctx, cid, method).await?;
    let args = match body.get("args") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err(ApiErr::bad("action 'args' must be an object")),
    };
    let client_op_id = body
        .get("client_op_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut fwd_q = HashMap::new();
    fwd_q.insert("store_id".to_string(), ctx.target.store_id.clone());

    if plugin == "flywheel" {
        if plugin_is_disabled(&ctx, "flywheel").await? {
            return Err(ApiErr::not_found("E_PLUGIN_DISABLED: plugin 'flywheel' is disabled"));
        }
        if door == "read" {
            return Err(forbidden("E_CAPABILITY_DENIED: flywheel actions require a mutating door"));
        }
        let is_reserved_arg = |k: &str| {
            matches!(
                k,
                "caller_principal"
                    | "store_path"
                    | "store"
                    | "store_id"
                    | "http_envelope"
                    | "confirmed"
                    | "confirm_token"
            )
        };
        match (kind, action) {
            (
                "control",
                "pause_dispatch"
                | "resume_dispatch"
                | "reset_breaker"
                | "pause_train"
                | "resume_train"
                | "kick_train"
                | "unpark_task"
                | "repark_task",
            ) => {
                let requires_one_way = action == "reset_breaker"
                    || (action == "kick_train"
                        && args.get("override_culprit_rev").is_some_and(|v| !v.is_null()));
                if requires_one_way {
                    require_confirmed_one_way(action, door, offline, confirmed)?;
                }
                let mut payload = Map::new();
                for (k, v) in args {
                    if !v.is_null() && !is_proto_segment(&k) && !is_reserved_arg(&k) {
                        payload.insert(k, v);
                    }
                }
                payload.insert("action".into(), json!(action));
                if requires_one_way {
                    payload.insert("confirmed".into(), json!(true));
                }
                if let Some(op) = client_op_id {
                    payload.insert("client_op_id".into(), json!(op));
                }
                let raw = Bytes::from(serde_json::to_vec(&Value::Object(payload)).map_err(|e| ApiErr::bad(e.to_string()))?);
                return crate::flywheel_rpc::handle_post_flywheel_control(
                    State(s),
                    headers,
                    auth,
                    Query(fwd_q),
                    raw,
                )
                .await;
            }
            ("triage", "accept" | "defer" | "reject" | "reopen") => {
                let binding_id = args
                    .get("binding_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| ApiErr::bad("Select a triage item with a binding_id first"))?
                    .to_string();
                if matches!(action, "accept" | "reject") {
                    crate::flywheel_rpc::require_flywheel_write_caller(
                        &ctx.s.cfg,
                        &ctx.target.store,
                        &headers,
                        auth.as_ref().map(|e| &e.0),
                    )?;
                    let req_exec = args.get("executor").and_then(Value::as_str);
                    if triage_requires_one_way(&ctx, action, &binding_id, req_exec).await? {
                        require_confirmed_one_way(
                            &format!("triage.{action} on an external executor"),
                            door,
                            offline,
                            confirmed,
                        )?;
                    }
                }
                let mut payload = Map::new();
                for (k, v) in args {
                    if k != "binding_id" && !v.is_null() && !is_proto_segment(&k) && !is_reserved_arg(&k) {
                        payload.insert(k, v);
                    }
                }
                payload.insert("action".into(), json!(action));
                if let Some(op) = client_op_id {
                    payload.insert("client_op_id".into(), json!(op));
                }
                let raw = Bytes::from(serde_json::to_vec(&Value::Object(payload)).map_err(|e| ApiErr::bad(e.to_string()))?);
                return crate::flywheel_rpc::handle_post_flywheel_triage(
                    State(s),
                    headers,
                    auth,
                    AxumPath(binding_id),
                    Query(fwd_q),
                    raw,
                )
                .await;
            }
            ("health", "run") => {
                let mut payload = Map::new();
                if let Some(sid) = args.get("suite_id").and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()) {
                    payload.insert("suite_id".into(), json!(sid));
                }
                if let Some(od) = args.get("only_due").and_then(Value::as_bool) {
                    payload.insert("only_due".into(), json!(od));
                }
                let raw = Bytes::from(serde_json::to_vec(&Value::Object(payload)).map_err(|e| ApiErr::bad(e.to_string()))?);
                return crate::api_flywheel_health_hot::handle_post_flywheel_health_run(
                    State(s),
                    Query(fwd_q),
                    headers,
                    auth,
                    raw,
                )
                .await;
            }
            _ => {}
        }
    }

    let mut widget_body = json!({ "action": action, "payload": Value::Object(args) });
    if let Some(op) = client_op_id {
        widget_body["client_op_id"] = json!(op);
    }
    let raw = Bytes::from(serde_json::to_vec(&widget_body).map_err(|e| ApiErr::bad(e.to_string()))?);
    crate::api_ops::handle_post_plugin_widget_action(
        State(s),
        headers,
        AxumPath((plugin.to_string(), kind.to_string())),
        Query(fwd_q),
        raw,
    )
    .await
}

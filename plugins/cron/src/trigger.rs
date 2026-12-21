//! Store-backed runtime trigger nodes (`kind = "cron_trigger"`), per-tenant `Source` listener
//! specs, and `core::rpc` / tool registrations for `plugins/cron/`.

use crate::contract::{
    TOOL_CRON_TRIGGER_DELETE, TOOL_CRON_TRIGGER_GET, TOOL_CRON_TRIGGER_LIST,
    TOOL_CRON_TRIGGER_PAUSE, TOOL_CRON_TRIGGER_RESUME, TOOL_CRON_TRIGGER_UPSERT,
};
pub use crate::contract::{
    CronJobConfig, CronTriggerNode, ListenerKind, SignalIngestReq, SignalIngestRes,
    TriggerDeleteReq, TriggerDeleteRes, TriggerGetReq, TriggerKeyReq, TriggerListReq,
    TriggerListRes, TriggerScopeKey, TriggerStatus, TriggerUpsertReq, RPC_SIGNAL_INGEST,
    RPC_TRIGGER_DELETE, RPC_TRIGGER_GET, RPC_TRIGGER_LIST, RPC_TRIGGER_PAUSE, RPC_TRIGGER_RESUME,
    RPC_TRIGGER_UPSERT,
};
use crate::schedule::CronExpr;
use crate::{epoch_now_ms, CronRuntime};
use impromptu_core::config::opt_trimmed;
use impromptu_core::plugin::HostContext;
use impromptu_turn::plugin::PluginBuilder;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::{Func, Output};
use impromptu_turn::{DoorClass, FuncToolExt};
use impromptu_store::{
    Caller, Node, NodePutReq, NodeQuery, RpcStoreOpener, Store, StoreEvent, StoreEventKind,
    StoreOpener, StoreTarget,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

pub const CRON_TRIGGER_KIND: &str = "cron_trigger";
pub const DEFAULT_TENANT_ID: &str = "default";
pub const CRON_TRIGGER_TAG_ROOT: &str = "cron_trigger";
pub const CRON_TRIGGER_ID_PREFIX: &str = "cron_trigger:";

pub fn normalize_tenant_id(raw: Option<&str>) -> Result<String, String> {
    let Some(trimmed) = opt_trimmed(raw) else {
        return Ok(DEFAULT_TENANT_ID.to_string());
    };
    if trimmed.len() > 64 {
        return Err(format!("invalid tenant_id '{trimmed}': exceeds 64 bytes"));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "invalid tenant_id '{trimmed}': expected [A-Za-z0-9_.-]"
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_trigger_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid [cron] trigger: empty `name`".into());
    }
    if trimmed.len() > 128 {
        return Err(format!(
            "invalid [cron] trigger '{trimmed}': name exceeds 128 bytes"
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
    {
        return Err(format!(
            "invalid [cron] trigger '{trimmed}': expected [A-Za-z0-9_.:-]"
        ));
    }
    Ok(trimmed.to_string())
}

pub fn trigger_node_id(tenant_id: &str, name: &str) -> String {
    format!("{CRON_TRIGGER_ID_PREFIX}{tenant_id}:{name}")
}

pub fn trigger_tags(
    tenant_id: &str,
    source_kind: ListenerKind,
    status: TriggerStatus,
) -> Vec<String> {
    vec![
        CRON_TRIGGER_TAG_ROOT.to_string(),
        format!("tenant:{tenant_id}"),
        format!("source:{}", source_kind.as_str()),
        format!("status:{}", status.as_str()),
    ]
}

pub fn effective_source_kind(job: &CronJobConfig) -> ListenerKind {
    job.source_kind.unwrap_or(if job.signal_only {
        ListenerKind::Signal
    } else {
        ListenerKind::Schedule
    })
}

pub fn effective_status(job: &CronJobConfig) -> TriggerStatus {
    job.status.unwrap_or(TriggerStatus::Active)
}

pub fn validate_job_config(j: &CronJobConfig) -> Result<CronJobConfig, String> {
    let name = validate_trigger_name(&j.name)?;
    let tenant_id = normalize_tenant_id(j.tenant_id.as_deref())?;
    let source_kind = effective_source_kind(j);
    let status = effective_status(j);

    if j.signal_only && (j.every_secs > 0 || j.cron.is_some()) {
        return Err(format!(
            "invalid [cron] job '{name}': `signal_only = true` conflicts with `every_secs` or `cron`"
        ));
    }
    if j.cron.is_some() && j.every_secs > 0 {
        return Err(format!(
            "invalid [cron] job '{name}': cannot set both `cron` and `every_secs > 0`"
        ));
    }
    if let Some(expr) = j.cron.as_deref() {
        CronExpr::parse(expr).map_err(|e| format!("invalid [cron] job '{name}': {e}"))?;
    } else if j.every_secs == 0 && !j.signal_only && !source_kind.is_passive_source() {
        return Err(format!(
            "invalid [cron] job '{name}': must set `every_secs > 0`, `cron`, `signal_only = true`, or a passive `source_kind`"
        ));
    }
    if j.max_ticks == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': max_ticks must be > 0"
        ));
    }
    if j.digest_window_ms == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': digest_window_ms must be > 0"
        ));
    }
    if j.max_digest_items == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': max_digest_items must be > 0"
        ));
    }
    if j.max_digest_bytes == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': max_digest_bytes must be > 0"
        ));
    }
    if j.idle_backoff_multiplier == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': idle_backoff_multiplier must be > 0"
        ));
    }
    if j.max_idle_backoff_secs == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': max_idle_backoff_secs must be > 0"
        ));
    }
    if j.stale_presence_ms == Some(0) {
        return Err(format!(
            "invalid [cron] job '{name}': stale_presence_ms must be > 0"
        ));
    }

    let mut normalized = j.clone();
    normalized.name = name;
    normalized.tenant_id = Some(tenant_id);
    normalized.source_kind = Some(source_kind);
    normalized.status = Some(status);
    if source_kind.is_passive_source() && normalized.every_secs == 0 && normalized.cron.is_none() {
        normalized.signal_only = true;
    }
    Ok(normalized)
}

pub fn validate_jobs(jobs: &[CronJobConfig]) -> Result<Vec<CronJobConfig>, String> {
    let mut seen = HashSet::with_capacity(jobs.len());
    let mut out = Vec::with_capacity(jobs.len());
    for raw in jobs {
        let norm = validate_job_config(raw)?;
        let key = TriggerScopeKey::new(
            norm.tenant_id.as_deref().unwrap_or(DEFAULT_TENANT_ID),
            &norm.name,
        );
        if !seen.insert(key.clone()) {
            return Err(format!(
                "invalid [cron] job '{}': duplicate job name for tenant '{}'",
                key.name, key.tenant_id
            ));
        }
        out.push(norm);
    }
    Ok(out)
}

pub fn job_from_upsert_req(req: TriggerUpsertReq) -> Result<CronJobConfig, String> {
    let raw = CronJobConfig {
        name: req.name,
        tenant_id: req.tenant_id,
        source_kind: req.source_kind,
        source_config: req.source_config,
        status: req.status,
        every_secs: req.every_secs,
        cron: req.cron,
        prompt: req.prompt,
        cmd: req.cmd,
        max_ticks: req.max_ticks,
        filter: req.filter,
        dedup_key: req.dedup_key,
        digest_window_ms: req.digest_window_ms,
        max_digest_items: req.max_digest_items,
        max_digest_bytes: req.max_digest_bytes,
        signal_only: req.signal_only,
        presence_aware: req.presence_aware,
        urgent: req.urgent,
        idle_backoff_multiplier: req.idle_backoff_multiplier,
        max_idle_backoff_secs: req.max_idle_backoff_secs,
        stale_presence_ms: req.stale_presence_ms,
        auto_title: req.auto_title,
    };
    validate_job_config(&raw)
}

pub fn encode_trigger_body(job: &CronJobConfig) -> Result<Value, String> {
    let norm = validate_job_config(job)?;
    let tenant_id = norm.tenant_id.as_deref().unwrap_or(DEFAULT_TENANT_ID);
    let source_kind = effective_source_kind(&norm);
    let status = effective_status(&norm);
    let tags = trigger_tags(tenant_id, source_kind, status);
    Ok(json!({
        "title": format!("{tenant_id}:{}", norm.name),
        "tenant_id": tenant_id,
        "name": norm.name,
        "source_kind": source_kind,
        "status": status.as_str(),
        "tags": tags,
        "spec": norm,
    }))
}

pub fn decode_trigger_node(node: &Node) -> Result<CronTriggerNode, String> {
    if !node.has_tag(CRON_TRIGGER_KIND) {
        return Err(format!(
            "node '{}' lacks tag '{CRON_TRIGGER_KIND}' (tags={:?})",
            node.id, node.tags
        ));
    }
    let mut job: CronJobConfig = if let Some(spec) = node.body.get("spec") {
        serde_json::from_value(spec.clone())
            .map_err(|e| format!("invalid cron_trigger node '{}' spec: {e}", node.id))?
    } else {
        serde_json::from_value(node.body.clone())
            .map_err(|e| format!("invalid cron_trigger node '{}': {e}", node.id))?
    };

    if job.name.trim().is_empty() {
        if let Some(n) = node.body.get("name").and_then(Value::as_str) {
            job.name = n.to_string();
        } else if let Some(rest) = node.id.strip_prefix(CRON_TRIGGER_ID_PREFIX) {
            if let Some((_, nm)) = rest.split_once(':') {
                job.name = nm.to_string();
            }
        }
    }
    if job
        .tenant_id
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        if let Some(t) = node.body.get("tenant_id").and_then(Value::as_str) {
            job.tenant_id = Some(t.to_string());
        } else if !node.owner.trim().is_empty() {
            job.tenant_id = Some(node.owner.clone());
        }
    }
    if job.status.is_none() {
        if let Some(st) = node.body.get("status") {
            if let Ok(parsed) = serde_json::from_value::<TriggerStatus>(st.clone()) {
                job.status = Some(parsed);
            }
        }
    }
    if job.source_kind.is_none() {
        if let Some(sk) = node.body.get("source_kind") {
            if let Ok(parsed) = serde_json::from_value::<ListenerKind>(sk.clone()) {
                job.source_kind = Some(parsed);
            }
        }
    }

    let norm = validate_job_config(&job)?;
    let tenant_id = norm
        .tenant_id
        .clone()
        .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string());
    let source_kind = effective_source_kind(&norm);
    let status = effective_status(&norm);
    let tags = trigger_tags(&tenant_id, source_kind, status);
    Ok(CronTriggerNode {
        id: node.id.clone(),
        tenant_id,
        name: norm.name.clone(),
        source_kind,
        status,
        version: node.version,
        updated_at_ms: node.updated_at,
        tags,
        job: norm,
    })
}

fn resolve_target_node_id(
    id: Option<&str>,
    tenant_id: Option<&str>,
    name: Option<&str>,
) -> Result<(String, String, String), String> {
    if let Some(explicit_id) = opt_trimmed(id) {
        let rest = explicit_id
            .strip_prefix(CRON_TRIGGER_ID_PREFIX)
            .ok_or_else(|| {
                format!(
                    "invalid cron trigger id '{explicit_id}': expected '{CRON_TRIGGER_ID_PREFIX}<tenant_id>:<name>'"
                )
            })?;
        let (raw_t, raw_n) = rest.split_once(':').ok_or_else(|| {
            format!(
                "invalid cron trigger id '{explicit_id}': expected '{CRON_TRIGGER_ID_PREFIX}<tenant_id>:<name>'"
            )
        })?;
        let tn = normalize_tenant_id(Some(raw_t))?;
        let nm = validate_trigger_name(raw_n)?;
        if let Some(req_t) = opt_trimmed(tenant_id) {
            let norm_req_t = normalize_tenant_id(Some(&req_t))?;
            if norm_req_t != tn {
                return Err(format!(
                    "trigger id '{explicit_id}' belongs to tenant '{tn}', does not match tenant_id '{norm_req_t}'"
                ));
            }
        }
        if let Some(req_n) = opt_trimmed(name) {
            let norm_req_n = validate_trigger_name(&req_n)?;
            if norm_req_n != nm {
                return Err(format!(
                    "trigger id '{explicit_id}' has name '{nm}', does not match name '{norm_req_n}'"
                ));
            }
        }
        return Ok((trigger_node_id(&tn, &nm), tn, nm));
    }
    let tn = normalize_tenant_id(tenant_id)?;
    let raw_name = opt_trimmed(name).ok_or_else(|| "missing trigger `name` or `id`".to_string())?;
    let nm = validate_trigger_name(&raw_name)?;
    Ok((trigger_node_id(&tn, &nm), tn, nm))
}

pub fn store_put_trigger(
    store: &Store,
    caller: &Caller,
    job: &CronJobConfig,
    expected_version: Option<u64>,
) -> Result<CronTriggerNode, String> {
    let norm = validate_job_config(job)?;
    let tenant_id = norm.tenant_id.as_deref().unwrap_or(DEFAULT_TENANT_ID);
    let id = trigger_node_id(tenant_id, &norm.name);
    let body = encode_trigger_body(&norm)?;
    let effective_caller = if caller.principal.trim().is_empty() {
        Caller::new(tenant_id)
    } else {
        caller.clone()
    };
    let node = store.node_put(
        &effective_caller,
        NodePutReq {
            id: Some(id),
            tags: vec![CRON_TRIGGER_KIND.into()],
            body,
            expected_version,
        },
    )?;
    decode_trigger_node(&node)
}

pub fn store_set_trigger_status(
    store: &Store,
    caller: &Caller,
    key: &TriggerKeyReq,
    status: TriggerStatus,
) -> Result<CronTriggerNode, String> {
    let (id, _, _) = resolve_target_node_id(
        key.id.as_deref(),
        key.tenant_id.as_deref(),
        key.name.as_deref(),
    )?;
    let existing = store
        .node_get(&id)?
        .filter(|n| !n.deleted)
        .ok_or_else(|| format!("cron trigger '{id}' not found"))?;
    let mut decoded = decode_trigger_node(&existing)?;
    decoded.job.status = Some(status);
    let expected = key.expected_version.or(Some(existing.version));
    store_put_trigger(store, caller, &decoded.job, expected)
}

pub fn store_delete_trigger(
    store: &Store,
    caller: &Caller,
    req: &TriggerDeleteReq,
) -> Result<TriggerDeleteRes, String> {
    let (id, tenant_id, name) = resolve_target_node_id(
        req.id.as_deref(),
        req.tenant_id.as_deref(),
        req.name.as_deref(),
    )?;
    let Some(existing) = store.node_get(&id)? else {
        return Ok(TriggerDeleteRes {
            deleted: false,
            id,
            tenant_id,
            name,
        });
    };
    if existing.deleted {
        return Ok(TriggerDeleteRes {
            deleted: false,
            id,
            tenant_id,
            name,
        });
    }
    if !existing.has_tag(CRON_TRIGGER_KIND) {
        return Err(format!(
            "node '{id}' lacks tag '{CRON_TRIGGER_KIND}' (tags={:?})",
            existing.tags
        ));
    }
    let effective_caller = if caller.principal.trim().is_empty() {
        Caller::new(&tenant_id)
    } else {
        caller.clone()
    };
    let deleted = store.node_delete(&effective_caller, &id, req.expected_version)?;
    Ok(TriggerDeleteRes {
        deleted,
        id,
        tenant_id,
        name,
    })
}

pub fn store_get_trigger(
    store: &Store,
    req: &TriggerGetReq,
) -> Result<Option<CronTriggerNode>, String> {
    let (id, _, _) = resolve_target_node_id(
        req.id.as_deref(),
        req.tenant_id.as_deref(),
        req.name.as_deref(),
    )?;
    let Some(node) = store.node_get(&id)? else {
        return Ok(None);
    };
    if node.deleted {
        return Ok(None);
    }
    decode_trigger_node(&node).map(Some)
}

pub fn store_list_triggers(
    store: &Store,
    req: &TriggerListReq,
) -> Result<Vec<CronTriggerNode>, String> {
    let tenant_filter = req
        .tenant_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| normalize_tenant_id(Some(s)))
        .transpose()?;
    let nodes = store.node_query(NodeQuery {
        tags: vec![CRON_TRIGGER_KIND.into()],
        limit: Some(1024),
        ..Default::default()
    })?;
    let mut out = Vec::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let Ok(decoded) = decode_trigger_node(&node) else {
            continue;
        };
        if let Some(ref tf) = tenant_filter {
            if &decoded.tenant_id != tf {
                continue;
            }
        }
        if let Some(sk) = req.source_kind {
            if decoded.source_kind != sk {
                continue;
            }
        }
        if let Some(st) = req.status {
            if decoded.status != st {
                continue;
            }
        }
        out.push(decoded);
    }
    out.sort_by_key(CronTriggerNode::scope_key);
    Ok(out)
}

pub fn is_cron_trigger_store_event(ev: &StoreEvent) -> bool {
    match StoreEventKind::parse(&ev.kind) {
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            ev.payload
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(CRON_TRIGGER_KIND)))
                || ev.target.contains(CRON_TRIGGER_ID_PREFIX)
                || ev
                    .payload
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with(CRON_TRIGGER_ID_PREFIX))
        }
        Some(StoreEventKind::NodeDeleted) => true,
        _ => false,
    }
}

pub fn open_store_from_hello(
    host: &HostContext,
    cfg_path: Option<&Path>,
) -> Result<Option<Store>, String> {
    let raw_target = opt_trimmed(host.store_target.as_deref())
        .or_else(|| opt_trimmed(std::env::var("IMP_STORE_TARGET").ok().as_deref()))
        .or_else(|| opt_trimmed(std::env::var("IMP_STORE_PATH").ok().as_deref()));
    let Some(sp) = raw_target else {
        return Ok(None);
    };
    let resolved_cfg = cfg_path
        .map(Path::to_path_buf)
        .or_else(|| host.config_path.clone())
        .or_else(|| opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()).map(Into::into));
    let opener = RpcStoreOpener::from_config_path(resolved_cfg.as_deref())?;
    let tgt = StoreTarget::parse(&sp)?;
    let store = opener
        .open(&tgt)
        .map_err(|e| format!("cron store open '{sp}': {e}"))?;
    Ok(Some(store))
}

fn map_rpc_err(msg: String) -> RpcError {
    RpcError::new(RpcErrorCode::InvalidParams, msg)
}

pub fn register_trigger_rpcs_and_tools(
    builder: PluginBuilder,
    rt: Arc<CronRuntime>,
) -> PluginBuilder {
    let rt_upsert_rpc = Arc::clone(&rt);
    let rt_pause_rpc = Arc::clone(&rt);
    let rt_resume_rpc = Arc::clone(&rt);
    let rt_delete_rpc = Arc::clone(&rt);
    let rt_get_rpc = Arc::clone(&rt);
    let rt_list_rpc = Arc::clone(&rt);
    let rt_sig_rpc = Arc::clone(&rt);

    let rt_upsert_tool = Arc::clone(&rt);
    let rt_pause_tool = Arc::clone(&rt);
    let rt_resume_tool = Arc::clone(&rt);
    let rt_delete_tool = Arc::clone(&rt);
    let rt_get_tool = Arc::clone(&rt);
    let rt_list_tool = Arc::clone(&rt);

    builder
        .rpc_method(RPC_TRIGGER_UPSERT, move |req: TriggerUpsertReq| {
            let rt = Arc::clone(&rt_upsert_rpc);
            async move { rt.upsert_trigger(req).map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_PAUSE, move |req: TriggerKeyReq| {
            let rt = Arc::clone(&rt_pause_rpc);
            async move { rt.pause_trigger(req).map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_RESUME, move |req: TriggerKeyReq| {
            let rt = Arc::clone(&rt_resume_rpc);
            async move { rt.resume_trigger(req).map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_DELETE, move |req: TriggerDeleteReq| {
            let rt = Arc::clone(&rt_delete_rpc);
            async move { rt.delete_trigger(req).map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_GET, move |req: TriggerGetReq| {
            let rt = Arc::clone(&rt_get_rpc);
            async move { rt.get_trigger(req).map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_LIST, move |req: Option<TriggerListReq>| {
            let rt = Arc::clone(&rt_list_rpc);
            async move {
                rt.list_triggers(req.unwrap_or_default())
                    .map(|triggers| TriggerListRes { triggers })
                    .map_err(map_rpc_err)
            }
        })
        .rpc_method(RPC_SIGNAL_INGEST, move |req: SignalIngestReq| {
            let rt = Arc::clone(&rt_sig_rpc);
            async move { rt.enqueue_signal_req(req, epoch_now_ms()) }
        })
        .tool_func(Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_UPSERT,
            "Create or update a Store-backed cron trigger or per-tenant Source listener at runtime.",
            DoorClass::TwoWay,
            move |args: TriggerUpsertReq, _inp| {
                let rt = Arc::clone(&rt_upsert_tool);
                async move {
                    let node = rt.upsert_trigger(args)?;
                    Ok(Output::text(json!(node).to_string()))
                }
            },
        ))
        .tool_func(Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_PAUSE,
            "Pause an active Store-backed cron trigger or per-tenant listener without restarting.",
            DoorClass::TwoWay,
            move |args: TriggerKeyReq, _inp| {
                let rt = Arc::clone(&rt_pause_tool);
                async move {
                    let node = rt.pause_trigger(args)?;
                    Ok(Output::text(json!(node).to_string()))
                }
            },
        ))
        .tool_func(Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_RESUME,
            "Resume a paused Store-backed cron trigger or per-tenant listener at runtime.",
            DoorClass::TwoWay,
            move |args: TriggerKeyReq, _inp| {
                let rt = Arc::clone(&rt_resume_tool);
                async move {
                    let node = rt.resume_trigger(args)?;
                    Ok(Output::text(json!(node).to_string()))
                }
            },
        ))
        .tool_func(Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_DELETE,
            "Delete a Store-backed cron trigger or per-tenant listener node.",
            DoorClass::OneWay,
            move |args: TriggerDeleteReq, _inp| {
                let rt = Arc::clone(&rt_delete_tool);
                async move {
                    let res = rt.delete_trigger(args)?;
                    Ok(Output::text(json!(res).to_string()))
                }
            },
        ))
        .tool_func(Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_GET,
            "Fetch a Store-backed cron trigger or per-tenant listener by ID or (tenant_id, name).",
            DoorClass::Read,
            move |args: TriggerGetReq, _inp| {
                let rt = Arc::clone(&rt_get_tool);
                async move {
                    let res = rt.get_trigger(args)?;
                    Ok(Output::text(json!(res).to_string()))
                }
            },
        ))
        .tool_func(Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_LIST,
            "List Store-backed cron triggers and per-tenant listeners with optional filters.",
            DoorClass::Read,
            move |args: TriggerListReq, _inp| {
                let rt = Arc::clone(&rt_list_tool);
                async move {
                    let triggers = rt.list_triggers(args)?;
                    Ok(Output::text(json!(TriggerListRes { triggers }).to_string()))
                }
            },
        ))
}

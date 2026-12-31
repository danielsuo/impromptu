//! Store-backed runtime trigger nodes (`kind = "cron_trigger"`), per-tenant `Source` listener
//! specs, and `core::rpc` / tool registrations for `packages/automations/`.

use crate::contract::{
    TOOL_CRON_TRIGGER_DELETE, TOOL_CRON_TRIGGER_GET, TOOL_CRON_TRIGGER_LIST,
    TOOL_CRON_TRIGGER_PAUSE, TOOL_CRON_TRIGGER_RESUME, TOOL_CRON_TRIGGER_UPSERT,
};
pub use crate::contract::{
    CronJobConfig, CronTriggerNode, ListenerKind, QuietHours, SignalIngestReq, SignalIngestRes,
    TriggerDeleteReq, TriggerDeleteRes, TriggerGetReq, TriggerKeyReq, TriggerListReq,
    TriggerListRes, TriggerScopeKey, TriggerStatus, TriggerUpsertReq, RPC_SIGNAL_INGEST,
    RPC_TRIGGER_DELETE, RPC_TRIGGER_GET, RPC_TRIGGER_LIST, RPC_TRIGGER_PAUSE, RPC_TRIGGER_RESUME,
    RPC_TRIGGER_UPSERT,
};
use crate::filter::CronFilter;
use crate::schedule::{parse_iana_tz, CronExpr};
use crate::{epoch_now_ms, CronRuntime};
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::plugin::{
    HostContext, PluginBuilder, PluginPeerSlot, ToolCallEnvelope, ToolCallResult,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::state::{
    cas_conflict, redact_store_uri, redact_uri_passwords_in_text, Caller, CommitOp, Node,
    NodePutReq, NodeQuery, PluginStoreHost, Precondition, StoreBackend, StoreBackendExt,
    StoreEvent, StoreEventKind, StoreTarget, OMITTED_ACTOR, STORE_BACKEND_ENV_TARGET,
};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt,
};
use impromptu_core::{Context, Event, Func, Input, Output, StateFn};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

pub const CRON_TRIGGER_KIND: &str = "cron_trigger";
pub const DEFAULT_TENANT_ID: &str = "default";
pub const CRON_TRIGGER_TAG_ROOT: &str = "cron_trigger";
pub const CRON_TRIGGER_ID_PREFIX: &str = "cron_trigger:";
pub const SOURCE_CONFIG_SCOPE_ID_KEY: &str = "scope_id";
pub const MAX_TRIGGER_SCOPE_ID_LEN: usize = 128;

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

/// Returns `true` when a job carries neither a shell `cmd` nor a non-empty `prompt`.
pub fn is_shell_free_job(job: &CronJobConfig) -> bool {
    job.cmd.is_none() && job.prompt.as_deref().is_none_or(|p| p.trim().is_empty())
}

/// Validates a non-empty, bounded `source_config.scope_id` identifier.
pub fn validate_trigger_scope_id(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid source_config.scope_id: must be a non-empty string".into());
    }
    if trimmed.len() > MAX_TRIGGER_SCOPE_ID_LEN {
        return Err(format!(
            "invalid source_config.scope_id '{trimmed}': exceeds {MAX_TRIGGER_SCOPE_ID_LEN} bytes"
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "invalid source_config.scope_id '{trimmed}': must not contain whitespace or control characters"
        ));
    }
    Ok(trimmed.to_string())
}

/// Resolves the canonical `scope_id` emitted on Store-backed cron events from
/// `source_config.scope_id`, falling back to `node.tenant_id` (default `"default"`).
pub fn resolve_trigger_scope_id(node: &CronTriggerNode) -> String {
    node.job
        .source_config
        .get(SOURCE_CONFIG_SCOPE_ID_KEY)
        .and_then(Value::as_str)
        .and_then(|s| opt_trimmed(Some(s)))
        .or_else(|| opt_trimmed(Some(&node.tenant_id)))
        .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string())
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

    let normalized_tz = match j.tz.as_deref() {
        Some(raw_tz) => Some(
            parse_iana_tz(raw_tz)
                .map_err(|e| format!("invalid [cron] job '{name}': {e}"))?
                .name()
                .to_string(),
        ),
        None => None,
    };
    let normalized_quiet_hours = match j.quiet_hours.as_ref() {
        Some(qh) => Some(
            qh.parse()
                .map_err(|e| format!("invalid [cron] job '{name}': {e}"))?
                .to_config(),
        ),
        None => None,
    };

    let mut normalized = j.clone();
    normalized.name = name;
    normalized.tenant_id = Some(tenant_id);
    normalized.source_kind = Some(source_kind);
    normalized.status = Some(status);
    normalized.tz = normalized_tz;
    normalized.quiet_hours = normalized_quiet_hours;
    if normalized.emit_to_store {
        if let Some(raw_scope) = normalized.source_config.get(SOURCE_CONFIG_SCOPE_ID_KEY) {
            if !raw_scope.is_null() {
                let s = raw_scope.as_str().ok_or_else(|| {
                    format!(
                        "invalid [cron] job '{}': source_config.scope_id must be a string",
                        normalized.name
                    )
                })?;
                let clean = validate_trigger_scope_id(s)
                    .map_err(|e| format!("invalid [cron] job '{}': {e}", normalized.name))?;
                normalized
                    .source_config
                    .insert(SOURCE_CONFIG_SCOPE_ID_KEY.to_string(), Value::String(clean));
            }
        }
        // Shell-free scheduled triggers (e.g. `cos:managed` with `cmd = None, prompt = None`)
        // produce empty text on every tick; default `filter.non_empty = false` unless the caller
        // explicitly opted into `non_empty = true`.
        if source_kind == ListenerKind::Schedule
            && !normalized.signal_only
            && is_shell_free_job(&normalized)
        {
            let filter = normalized.filter.get_or_insert_with(CronFilter::default);
            filter.non_empty.get_or_insert(false);
        }
    }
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
        tz: req.tz,
        quiet_hours: req.quiet_hours,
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
        emit_to_store: req.emit_to_store,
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
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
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
    let decoded = decode_trigger_node(&existing)?;
    let expected = key.expected_version.unwrap_or(existing.version);
    let new_status_tag = format!("status:{}", status.as_str());

    // Patch only status fields and `status:*` tags in place so sibling-owned fields
    // (e.g. `agents` `quota_reset` metadata, `spec.signal_only: false`) and tags
    // (e.g. `agent_session:*`, `cos:managed`) survive pause/resume.
    let mut patch = serde_json::Map::new();
    patch.insert("status".into(), Value::String(status.as_str().into()));
    if existing.body.get("spec").is_some_and(Value::is_object) {
        patch.insert("spec".into(), json!({ "status": status.as_str() }));
    }
    if let Some(arr) = existing.body.get("tags").and_then(Value::as_array) {
        let mut next_tags: Vec<Value> = arr
            .iter()
            .filter(|v| !v.as_str().is_some_and(|t| t.starts_with("status:")))
            .cloned()
            .collect();
        next_tags.push(Value::String(new_status_tag.clone()));
        patch.insert("tags".into(), Value::Array(next_tags));
    }

    let mut ops = vec![CommitOp::PatchNode {
        id: id.clone(),
        patch: Value::Object(patch),
        actor: OMITTED_ACTOR.into(),
    }];
    if existing.tags.iter().any(|t| t.starts_with("status:")) {
        let stale: Vec<String> = existing
            .tags
            .iter()
            .filter(|t| t.starts_with("status:") && t.as_str() != new_status_tag)
            .cloned()
            .collect();
        if !stale.is_empty() {
            ops.push(CommitOp::RemoveTags {
                id: id.clone(),
                tags: stale,
                actor: OMITTED_ACTOR.into(),
            });
        }
        if !existing.tags.iter().any(|t| t == &new_status_tag) {
            ops.push(CommitOp::AddTags {
                id: id.clone(),
                tags: vec![new_status_tag],
                actor: OMITTED_ACTOR.into(),
            });
        }
    }

    let effective_caller = if caller.principal.trim().is_empty() {
        Caller::new(&decoded.tenant_id)
    } else {
        caller.clone()
    };
    let res = store
        .commit_as(
            &effective_caller,
            &[Precondition::NodeVersion {
                id: id.clone(),
                expected,
            }],
            &ops,
        )
        .map_err(String::from)?;
    let updated = match res.nodes.into_iter().last() {
        Some(n) if n.id == id => n,
        _ => store
            .node_get(&id)?
            .filter(|n| !n.deleted)
            .ok_or_else(|| format!("cron trigger '{id}' missing after status update"))?,
    };
    decode_trigger_node(&updated)
}

pub fn store_delete_trigger(
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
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
    store: &dyn StoreBackend,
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

/// Process-local trigger map used strictly when `CronRuntime` runs storeless without a
/// host-injected [`PluginStoreHost`] or configured `store_target`.
#[derive(Default)]
pub(crate) struct EphemeralTriggerStore {
    nodes: StdMutex<BTreeMap<String, CronTriggerNode>>,
}

impl EphemeralTriggerStore {
    fn put(
        &self,
        job: &CronJobConfig,
        expected_version: Option<u64>,
    ) -> Result<CronTriggerNode, String> {
        let norm = validate_job_config(job)?;
        let tenant_id = norm
            .tenant_id
            .clone()
            .unwrap_or_else(|| DEFAULT_TENANT_ID.to_string());
        let id = trigger_node_id(&tenant_id, &norm.name);
        let source_kind = effective_source_kind(&norm);
        let status = effective_status(&norm);
        let tags = trigger_tags(&tenant_id, source_kind, status);
        let mut map = self.nodes.lock().unwrap_or_else(|e| e.into_inner());
        let cur = map.get(&id).map_or(0, |n| n.version);
        if let Some(exp) = expected_version {
            if exp != cur {
                return Err(cas_conflict("node", &id, exp, cur));
            }
        }
        let node = CronTriggerNode {
            id: id.clone(),
            tenant_id,
            name: norm.name.clone(),
            source_kind,
            status,
            version: cur.saturating_add(1),
            updated_at_ms: i64::try_from(epoch_now_ms()).unwrap_or(i64::MAX),
            tags,
            job: norm,
        };
        map.insert(id, node.clone());
        Ok(node)
    }

    fn get(&self, req: &TriggerGetReq) -> Result<Option<CronTriggerNode>, String> {
        let (id, _, _) =
            resolve_target_node_id(req.id.as_deref(), req.tenant_id.as_deref(), req.name.as_deref())?;
        Ok(self.nodes.lock().unwrap_or_else(|e| e.into_inner()).get(&id).cloned())
    }

    fn set_status(
        &self,
        key: &TriggerKeyReq,
        status: TriggerStatus,
    ) -> Result<CronTriggerNode, String> {
        let (id, _, _) =
            resolve_target_node_id(key.id.as_deref(), key.tenant_id.as_deref(), key.name.as_deref())?;
        let mut existing = self
            .nodes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&id)
            .cloned()
            .ok_or_else(|| format!("cron trigger '{id}' not found"))?;
        existing.job.status = Some(status);
        let expected = key.expected_version.or(Some(existing.version));
        self.put(&existing.job, expected)
    }

    fn delete(&self, req: &TriggerDeleteReq) -> Result<TriggerDeleteRes, String> {
        let (id, tenant_id, name) =
            resolve_target_node_id(req.id.as_deref(), req.tenant_id.as_deref(), req.name.as_deref())?;
        let mut map = self.nodes.lock().unwrap_or_else(|e| e.into_inner());
        let Some(existing) = map.get(&id) else {
            return Ok(TriggerDeleteRes { deleted: false, id, tenant_id, name });
        };
        if let Some(exp) = req.expected_version {
            if exp != existing.version {
                return Err(cas_conflict("node", &id, exp, existing.version));
            }
        }
        map.remove(&id);
        Ok(TriggerDeleteRes { deleted: true, id, tenant_id, name })
    }

    fn list(&self, req: &TriggerListReq) -> Result<Vec<CronTriggerNode>, String> {
        let tenant_filter = req
            .tenant_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| normalize_tenant_id(Some(s)))
            .transpose()?;
        let map = self.nodes.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<CronTriggerNode> = map
            .values()
            .filter(|n| tenant_filter.as_ref().is_none_or(|tf| &n.tenant_id == tf))
            .filter(|n| req.source_kind.is_none_or(|sk| n.source_kind == sk))
            .filter(|n| req.status.is_none_or(|st| n.status == st))
            .cloned()
            .collect();
        out.sort_by_key(CronTriggerNode::scope_key);
        Ok(out)
    }
}

#[derive(Clone)]
pub(crate) enum TriggerTarget {
    Backend(Arc<dyn StoreBackend>),
    Ephemeral(Arc<EphemeralTriggerStore>),
}

impl TriggerTarget {
    pub(crate) fn put(
        &self,
        caller: &Caller,
        job: &CronJobConfig,
        expected_version: Option<u64>,
    ) -> Result<CronTriggerNode, String> {
        match self {
            Self::Backend(s) => store_put_trigger(s.as_ref(), caller, job, expected_version),
            Self::Ephemeral(e) => e.put(job, expected_version),
        }
    }

    pub(crate) fn set_status(
        &self,
        caller: &Caller,
        key: &TriggerKeyReq,
        status: TriggerStatus,
    ) -> Result<CronTriggerNode, String> {
        match self {
            Self::Backend(s) => store_set_trigger_status(s.as_ref(), caller, key, status),
            Self::Ephemeral(e) => e.set_status(key, status),
        }
    }

    pub(crate) fn delete(
        &self,
        caller: &Caller,
        req: &TriggerDeleteReq,
    ) -> Result<TriggerDeleteRes, String> {
        match self {
            Self::Backend(s) => store_delete_trigger(s.as_ref(), caller, req),
            Self::Ephemeral(e) => e.delete(req),
        }
    }

    pub(crate) fn get(&self, req: &TriggerGetReq) -> Result<Option<CronTriggerNode>, String> {
        match self {
            Self::Backend(s) => store_get_trigger(s.as_ref(), req),
            Self::Ephemeral(e) => e.get(req),
        }
    }

    pub(crate) fn list(&self, req: &TriggerListReq) -> Result<Vec<CronTriggerNode>, String> {
        match self {
            Self::Backend(s) => store_list_triggers(s.as_ref(), req),
            Self::Ephemeral(e) => e.list(req),
        }
    }
}

pub fn is_cron_trigger_store_event(ev: &StoreEvent) -> bool {
    match StoreEventKind::parse(&ev.kind) {
        Some(
            StoreEventKind::NodePut
            | StoreEventKind::NodeTagsAdded
            | StoreEventKind::NodeTagsRemoved,
        ) => {
            let trimmed_target = ev.target.trim();
            let target_id = trimmed_target
                .strip_prefix("node:")
                .unwrap_or(trimmed_target);
            ev.payload
                .get("tags")
                .and_then(Value::as_array)
                .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some(CRON_TRIGGER_KIND)))
                || target_id.starts_with(CRON_TRIGGER_ID_PREFIX)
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
    store_host: &dyn PluginStoreHost,
) -> Result<Option<Arc<dyn StoreBackend>>, String> {
    let raw_target = opt_trimmed(host.store_target.as_deref())
        .or_else(|| opt_trimmed(std::env::var(STORE_BACKEND_ENV_TARGET).ok().as_deref()))
        .or_else(|| opt_trimmed(std::env::var("IMP_STORE_PATH").ok().as_deref()));
    let Some(sp) = raw_target else {
        return Ok(None);
    };
    let resolved_cfg = cfg_path
        .map(Path::to_path_buf)
        .or_else(|| host.config_path.clone())
        .or_else(|| opt_trimmed(std::env::var("IMP_CONFIG_PATH").ok().as_deref()).map(Into::into));
    let tgt = StoreTarget::parse(&sp).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let store = store_host
        .open_from_config(&tgt, resolved_cfg.as_deref())
        .map_err(|e| {
            format!(
                "cron store open '{}': {}",
                redact_store_uri(&sp),
                redact_uri_passwords_in_text(&e)
            )
        })?;
    Ok(Some(store))
}

fn map_rpc_err(msg: String) -> RpcError {
    RpcError::new(RpcErrorCode::InvalidParams, msg)
}

async fn run_blocking_cron<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("cron worker join: {e}"))?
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

    let builder = builder
        .rpc_method(RPC_TRIGGER_UPSERT, move |req: TriggerUpsertReq| {
            let rt = Arc::clone(&rt_upsert_rpc);
            async move { run_blocking_cron(move || rt.upsert_trigger(req)).await.map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_PAUSE, move |req: TriggerKeyReq| {
            let rt = Arc::clone(&rt_pause_rpc);
            async move { run_blocking_cron(move || rt.pause_trigger(req)).await.map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_RESUME, move |req: TriggerKeyReq| {
            let rt = Arc::clone(&rt_resume_rpc);
            async move { run_blocking_cron(move || rt.resume_trigger(req)).await.map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_DELETE, move |req: TriggerDeleteReq| {
            let rt = Arc::clone(&rt_delete_rpc);
            async move { run_blocking_cron(move || rt.delete_trigger(req)).await.map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_GET, move |req: TriggerGetReq| {
            let rt = Arc::clone(&rt_get_rpc);
            async move { run_blocking_cron(move || rt.get_trigger(req)).await.map_err(map_rpc_err) }
        })
        .rpc_method(RPC_TRIGGER_LIST, move |req: Option<TriggerListReq>| {
            let rt = Arc::clone(&rt_list_rpc);
            async move {
                let req = req.unwrap_or_default();
                run_blocking_cron(move || rt.list_triggers(req))
                    .await
                    .map(|triggers| TriggerListRes { triggers })
                    .map_err(map_rpc_err)
            }
        })
        .rpc_method(RPC_SIGNAL_INGEST, move |req: SignalIngestReq| {
            let rt = Arc::clone(&rt_sig_rpc);
            async move {
                tokio::task::spawn_blocking(move || rt.enqueue_signal_req(req, epoch_now_ms()))
                    .await
                    .map_err(|e| {
                        RpcError::new(RpcErrorCode::InternalError, format!("cron worker join: {e}"))
                    })?
            }
        });
    let builder = crate::automation::register_automation_rpcs(builder, Arc::clone(&rt));
    let mut tool_funcs = vec![
        Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_UPSERT,
            "Create or update a Store-backed cron trigger or per-tenant Source listener at runtime.",
            DoorClass::TwoWay,
            move |args: TriggerUpsertReq, inp| {
                let rt = Arc::clone(&rt_upsert_tool);
                run_blocking_cron(move || {
                    let node = rt.upsert_trigger_for_turn(args, Some(&inp))?;
                    Ok(Output::text(json!(node).to_string()))
                })
            },
        ),
        Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_PAUSE,
            "Pause an active Store-backed cron trigger or per-tenant listener without restarting.",
            DoorClass::TwoWay,
            move |args: TriggerKeyReq, inp| {
                let rt = Arc::clone(&rt_pause_tool);
                run_blocking_cron(move || {
                    let node = rt.pause_trigger_for_turn(args, Some(&inp))?;
                    Ok(Output::text(json!(node).to_string()))
                })
            },
        ),
        Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_RESUME,
            "Resume a paused Store-backed cron trigger or per-tenant listener at runtime.",
            DoorClass::TwoWay,
            move |args: TriggerKeyReq, inp| {
                let rt = Arc::clone(&rt_resume_tool);
                run_blocking_cron(move || {
                    let node = rt.resume_trigger_for_turn(args, Some(&inp))?;
                    Ok(Output::text(json!(node).to_string()))
                })
            },
        ),
        Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_DELETE,
            "Delete a Store-backed cron trigger or per-tenant listener node.",
            DoorClass::OneWay,
            move |args: TriggerDeleteReq, inp| {
                let rt = Arc::clone(&rt_delete_tool);
                run_blocking_cron(move || {
                    let res = rt.delete_trigger_for_turn(args, Some(&inp))?;
                    Ok(Output::text(json!(res).to_string()))
                })
            },
        ),
        Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_GET,
            "Fetch a Store-backed cron trigger or per-tenant listener by ID or (tenant_id, name).",
            DoorClass::Read,
            move |args: TriggerGetReq, inp| {
                let rt = Arc::clone(&rt_get_tool);
                run_blocking_cron(move || {
                    let res = rt.get_trigger_for_turn(args, Some(&inp))?;
                    Ok(Output::text(json!(res).to_string()))
                })
            },
        ),
        Func::tool_typed_null_safe_with_door(
            TOOL_CRON_TRIGGER_LIST,
            "List Store-backed cron triggers and per-tenant listeners with optional filters.",
            DoorClass::Read,
            move |args: TriggerListReq, inp| {
                let rt = Arc::clone(&rt_list_tool);
                run_blocking_cron(move || {
                    let triggers = rt.list_triggers_for_turn(args, Some(&inp))?;
                    Ok(Output::text(json!(TriggerListRes { triggers }).to_string()))
                })
            },
        ),
    ];
    tool_funcs.extend(crate::automation::automation_tool_funcs(rt));
    let decls: Vec<_> = tool_funcs.iter().map(|f| tool_decl_from_func(f, None)).collect();
    let tool_map: Arc<BTreeMap<String, Func>> =
        Arc::new(tool_funcs.into_iter().map(|f| (f.name.clone(), f)).collect());
    let slot = builder.slot().clone();
    builder
        .tool_decls_extend(decls)
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            let slot = slot.clone();
            async move { invoke_cron_tool(func, env, slot, cancel).await }
        })
}

async fn invoke_cron_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    slot: PluginPeerSlot,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<ToolCallResult, RpcError> {
    let Some(func) = func else {
        return Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("{}: unknown tool '{}'", crate::contract::PLUGIN_NAME, env.name),
        ));
    };
    let mut inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn);
    let mut ctx = Context::default();
    ctx.cancel = cancel;
    if !env.trusted.is_empty() {
        ctx.set_trusted_map(Arc::new(env.trusted));
    }
    inp = inp.with_ctx(Arc::new(ctx));
    let state_fn: StateFn = Arc::new(move |key: String| {
        let slot = slot.clone();
        Box::pin(async move { slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func
        .invoke(inp, Some(state_fn))
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    let parts = out.parts();
    let text = match &out.value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    Ok(ToolCallResult { text, parts, state_patch: out.state_patch })
}

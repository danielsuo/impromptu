use impromptu_core::plugin::PreparedSpec;
use super::super::emit::apply_callback_result_scoped;
use super::child::{is_sensitive_env_var, run_oneshot_command};
use impromptu_core::plugin::supervisor::PluginChildHandle;
use super::super::{
    tool_decl_from_func, Capability, EventHandleResult, EventParams, OnTimeout, PluginSpec,
    ToolCallParams, ToolCallResult, ToolDecl, ToolsListResult, DEFAULT_TOOL_TIMEOUT_MS,
    METHOD_EVENT_HANDLE, METHOD_EVENT_OBSERVE, METHOD_TOOLS_CALL,
};
use impromptu_core::redact::redact_secrets;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use crate::{
    lock_or_recover, Context, ContextToolExt, ContextTurnExt, DoorClass, EventQueue, Func,
    FuncToolExt, InputTurnExt, NestedSideEffects, Output, OutputTurnExt, Part, StatePatch,
    ToolCall, TrustedConfig, TurnState as State, TURN_DONE_EVENT, TURN_ERROR_EVENT,
    TURN_START_EVENT,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio_util::sync::CancellationToken;

/// Host-owned `Context::trusted()` keys forwarded out-of-band (never inside model-writable `args`)
/// on host-to-plugin `tools/call` and blocking `event/handle` RPCs so forked `inproc://` workers
/// stay isolated across shared plugin runtimes.
const FORWARDED_TRUSTED_KEYS: &[&str] = &[
    "workspace_cwd",
    "spawn_cwd",
    "spawn_env",
    "fs_jail_roots",
    "shell_jail_root",
    "principal",
    "agent_id",
    "spawn_id",
    "role",
    "timeout_secs",
    "trace_id",
    "turn_store",
    "call_context",
];

fn sanitize_spawn_env_value(val: &Value) -> Option<Value> {
    let obj = val.as_object()?;
    let mut clean = serde_json::Map::new();
    for (k, v) in obj {
        let Some(s) = v.as_str() else { continue };
        if k.is_empty()
            || k.contains('=')
            || k.contains('\0')
            || s.contains('\0')
            || k.eq_ignore_ascii_case("IMP_STORE_ADMIN_TOKEN")
            || k.eq_ignore_ascii_case("IMP_STORE_AUTH_TOKEN")
            || is_sensitive_env_var(k)
        {
            continue;
        }
        clean.insert(k.clone(), Value::String(s.to_string()));
    }
    (!clean.is_empty()).then_some(Value::Object(clean))
}

pub(crate) fn extract_forwarded_trusted(ctx: Option<&Context>) -> BTreeMap<String, Value> {
    let Some(ctx) = ctx else {
        return BTreeMap::new();
    };
    let trusted = ctx.trusted();
    let mut out = BTreeMap::new();
    for &key in FORWARDED_TRUSTED_KEYS {
        let Some(val) = trusted.get(key).filter(|v| !v.is_null()) else {
            continue;
        };
        if key == "spawn_env" {
            if let Some(clean) = sanitize_spawn_env_value(val) {
                out.insert(key.to_string(), clean);
            }
        } else {
            out.insert(key.to_string(), val.clone());
        }
    }
    out
}

pub(crate) fn extract_callback_trusted(ctx: Option<&Context>) -> BTreeMap<String, Value> {
    let mut out = extract_forwarded_trusted(ctx);
    if !out.contains_key("turn_store") {
        if let Some(pending) = ctx.and_then(TrustedConfig::pending_trace_turn_store) {
            out.insert("turn_store".to_string(), pending);
        }
    }
    if let Some(c) = ctx {
        let host_trusted = c.trusted();
        if let Some(host_stores) = host_trusted.get("stores") {
            if let Some(ts) = out.get_mut("turn_store") {
                if let Ok(Some((_, tier, _))) =
                    TrustedConfig::parse_turn_store_partition(Some(ts), Some(host_stores))
                {
                    if tier == TrustedConfig::TRUST_TIER_SHARED {
                        if let Some(obj) = ts.as_object_mut() {
                            if obj.get("origin_profile").and_then(Value::as_str).map(str::trim)
                                == Some("personal")
                            {
                                obj.insert("origin_profile".into(), Value::String("shared".into()));
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

pub(crate) fn is_turn_cleanup_event(kind: &str) -> bool {
    matches!(kind, TURN_DONE_EVENT | TURN_ERROR_EVENT)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct WireTurnStoreScope {
    origin_alias: String,
    origin_uid: String,
    origin_profile: String,
    origin_remote: bool,
    acl_hash: String,
    allowed_read: Vec<String>,
    allowed_write: Vec<String>,
    initiating_principal: String,
    provenance: String,
    partition_key: Option<String>,
}

fn redact_store_text(raw: &str) -> String {
    if !raw.contains("://") {
        return redact_secrets(raw);
    }
    // Scrub up to the final '@' inside each URI authority so passwords containing '@' never leak,
    // then delegate query-parameter and registered-secret scrubbing to `redact_secrets`.
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let auth_start = sep + 3;
        out.push_str(&raw[cursor..auth_start]);
        let mut end = auth_start;
        while end < bytes.len() {
            let b = bytes[end];
            if matches!(b, b'/' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b')' | b',' | b';')
                || b.is_ascii_whitespace()
            {
                break;
            }
            end += 1;
        }
        let authority = &raw[auth_start..end];
        if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
            if let Some((user, _)) = userinfo.split_once(':') {
                out.push_str(user);
                out.push_str(":<redacted>@");
                out.push_str(hostport);
            } else {
                out.push_str(authority);
            }
        } else {
            out.push_str(authority);
        }
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    redact_secrets(&out)
}

fn parse_wire_turn_store(raw: &Value) -> Result<WireTurnStoreScope, String> {
    let scope: WireTurnStoreScope = serde_json::from_value(raw.clone()).map_err(|e| {
        let scrubbed = redact_store_text(&e.to_string());
        format!("permission denied: malformed trusted turn_store scope: {scrubbed}")
    })?;
    let _ = (
        &scope.origin_uid,
        &scope.origin_profile,
        scope.origin_remote,
        &scope.acl_hash,
        &scope.initiating_principal,
        &scope.provenance,
        &scope.partition_key,
    );
    if scope.origin_alias.trim().is_empty() {
        return Err("permission denied: trusted turn_store scope missing origin_alias".into());
    }
    if scope.origin_alias != scope.origin_alias.trim()
        || !TrustedConfig::is_valid_store_alias(&scope.origin_alias)
    {
        let scrubbed = redact_store_text(&scope.origin_alias);
        return Err(format!(
            "permission denied: trusted turn_store scope has invalid origin_alias '{scrubbed}'"
        ));
    }
    TrustedConfig::normalize_acl_hash(&scope.acl_hash)?;
    if !matches!(scope.origin_profile.trim(), "personal" | "shared" | "") {
        return Err(
            "permission denied: trusted turn_store scope has invalid origin_profile".into(),
        );
    }
    Ok(scope)
}

pub(crate) fn validate_turn_store_for_callback(
    raw_scope: Option<&Value>,
    host_stores: Option<&Value>,
) -> Result<(), String> {
    let Some(raw) = raw_scope.filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let _ = parse_wire_turn_store(raw)?;
    let _ = TrustedConfig::parse_turn_store_partition(Some(raw), host_stores)?;
    Ok(())
}

fn validate_turn_store_for_tool_call(
    ctx: Option<&Context>,
    args: &Value,
    door: DoorClass,
) -> Result<(), String> {
    let Some(ctx) = ctx else {
        return Ok(());
    };
    let trusted = ctx.trusted();
    let Some(raw_scope) = trusted.get("turn_store").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let scope = parse_wire_turn_store(raw_scope)?;
    let stores = match trusted.get("stores") {
        None | Some(Value::Null) => None,
        Some(Value::Object(m)) => Some(m),
        Some(_) => return Err("permission denied: malformed trusted stores map".into()),
    };
    if let Some(map) = stores {
        if !map.contains_key(&scope.origin_alias) {
            return Err(format!("permission denied: unknown store '{}'", scope.origin_alias));
        }
    }
    let Some(Value::String(raw_store)) = args.get("store") else {
        return Ok(());
    };
    let trimmed = raw_store.trim();
    if trimmed.is_empty() {
        return Err("permission denied: store alias must not be empty".into());
    }
    let alias = trimmed.strip_prefix("store:").unwrap_or(trimmed);
    if alias != alias.trim() || !TrustedConfig::is_valid_store_alias(alias) {
        let scrubbed = redact_store_text(raw_store);
        return Err(format!("permission denied: invalid store alias '{scrubbed}'"));
    }
    if let Some(map) = stores {
        if !map.contains_key(alias) {
            return Err(format!("permission denied: unknown store '{alias}'"));
        }
    }
    match door {
        DoorClass::Read => {
            if !scope.allowed_read.iter().any(|a| a == alias) {
                return Err(format!(
                    "permission denied: read from store '{alias}' is outside turn_store.allowed_read (origin='{}')",
                    scope.origin_alias
                ));
            }
        }
        DoorClass::TwoWay | DoorClass::OneWay => {
            if alias != scope.origin_alias && !scope.allowed_write.iter().any(|a| a == alias) {
                return Err(format!(
                    "permission denied: write to store '{alias}' is outside turn_store.allowed_write (origin='{}')",
                    scope.origin_alias
                ));
            }
            if let Some(mode_val) = stores.and_then(|m| m.get(alias)).and_then(|e| e.get("mode")) {
                match mode_val {
                    Value::Null => {}
                    Value::String(m) if m.eq_ignore_ascii_case("rw") => {}
                    Value::String(m) if m.eq_ignore_ascii_case("ro") => {
                        return Err(format!(
                            "permission denied: store '{alias}' is mounted read-only (mode=ro)"
                        ));
                    }
                    other => {
                        let scrubbed = redact_store_text(&other.to_string());
                        return Err(format!(
                            "permission denied: store '{alias}' has invalid trusted mode {scrubbed}"
                        ));
                    }
                }
            }
            if !scope.allowed_write.iter().any(|a| a == alias) {
                return Err(format!(
                    "permission denied: write to store '{alias}' is outside turn_store.allowed_write (origin='{}')",
                    scope.origin_alias
                ));
            }
        }
    }
    Ok(())
}

pub(crate) use impromptu_core::plugin::lifecycle::{EventEnvelope, ToolCallEnvelope};

pub(crate) async fn invoke_tool_call(
    handle: &PluginChildHandle,
    spec_opt: Option<&PluginSpec>,
    tname: &str,
    args: Value,
    turn: u64,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Output, String> {
    let env = ToolCallEnvelope {
        name: tname.to_string(),
        args,
        turn,
        trusted: BTreeMap::new(),
    };
    invoke_tool_call_envelope(handle, spec_opt, env, timeout, cancel).await
}

async fn invoke_tool_call_envelope(
    handle: &PluginChildHandle,
    spec_opt: Option<&PluginSpec>,
    env: ToolCallEnvelope,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Output, String> {
    use super::super::emit::{validate_state_keys, validate_state_keys_for_spec};
    let res = if env.trusted.is_empty() {
        handle
            .request::<ToolCallParams, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: env.name.clone(), args: env.args, turn: env.turn },
                timeout,
                cancel,
            )
            .await
            .map_err(|e| format!("plugin '{}' tool '{}': {e}", handle.plugin_name(), env.name))?
    } else {
        handle
            .peer()
            .call_typed::<ToolCallEnvelope, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &env,
                Some(timeout),
                cancel.cloned(),
            )
            .await
            .map_err(|e| format!("plugin '{}' tool '{}': {e}", handle.plugin_name(), env.name))?
    };
    let mut out = Output::text(res.text.unwrap_or_default()).with_parts(res.parts);
    if !res.state_patch.is_empty() {
        match spec_opt {
            Some(sp) => validate_state_keys_for_spec(sp, res.state_patch.keys())?,
            None => validate_state_keys(handle.plugin_name(), res.state_patch.keys())?,
        }
        out = out.with_directive(crate::TurnDirective {
            mutations: vec![crate::TurnMutation::StatePatch(res.state_patch.clone())],
            ..Default::default()
        });
        out.state_patch = res.state_patch;
    }
    Ok(out)
}

struct CompactCallCtx<'a> {
    turn_store: Option<&'a Value>,
    timeout: Duration,
    cancel: Option<&'a CancellationToken>,
}

async fn maybe_escalate_compact(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    params: &EventParams,
    state: Option<&State>,
    reply: EventHandleResult,
    call: CompactCallCtx<'_>,
) -> Result<Output, String> {
    if reply.compact {
        if let Some(st) = state {
            let state_meta_only = State { messages: Arc::default(), ..st.clone() };
            let mut cparams = json!({
                "messages": *st.messages,
                "kind": params.kind,
                "payload": params.payload,
                "state": serde_json::to_value(&state_meta_only).ok(),
            });
            if let Some(ts) = call.turn_store {
                cparams["trusted"] = json!({ "turn_store": ts });
            }
            let cres: Value = handle
                .request("context/compact", &cparams, call.timeout, call.cancel)
                .await
                .map_err(|e| format!("plugin '{}' context/compact: {e}", handle.plugin_name()))?;
            let patch: Option<StatePatch> = cres
                .get("patch")
                .filter(|v| !v.is_null())
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| format!("invalid context/compact patch: {e}"))?;
            let patch = match patch {
                Some(p) => Some(p),
                None => {
                    let messages = cres
                        .get("messages")
                        .cloned()
                        .map(serde_json::from_value)
                        .transpose()
                        .map_err(|e| format!("invalid context/compact messages: {e}"))?
                        .unwrap_or_default();
                    Some(StatePatch { replace_messages: Some(messages), ..Default::default() })
                }
            };
            let retry = cres.get("retry").and_then(Value::as_bool).unwrap_or(false);
            let merged = EventHandleResult {
                next: reply.next,
                patch: patch.or(reply.patch),
                state: reply.state,
                state_patch: reply.state_patch,
                emit: reply.emit,
                retry: reply.retry || retry,
                compact: false,
                decision: reply.decision,
            };
            return apply_callback_result_scoped(
                &spec.name,
                spec.is_store_scope(),
                &spec.allowed,
                &spec.emit_allow,
                state.map(|s| &s.plugin_state),
                merged,
                Some(spec),
            );
        }
    }
    apply_callback_result_scoped(
        &spec.name,
        spec.is_store_scope(),
        &spec.allowed,
        &spec.emit_allow,
        state.map(|s| &s.plugin_state),
        reply,
        Some(spec),
    )
}

const MAX_TURN_START_SYSTEM_CACHE_ENTRIES: usize = 32;

/// Cached `(prepend_system, append_system)` additions for one `turn.start` scope key.
type SystemPromptAdditions = (Option<String>, Option<String>);

/// Per-callback last-known-good `(prepend_system, append_system)` cache for blocking
/// `turn.start` callbacks configured with `on_timeout = "fail_open"`.
///
/// The turn engine resets `system_prompt` to the base prompt before dispatching `turn.start`, so
/// replaying only the last validated system-prompt additions on `RpcErrorCode::Timeout` prevents
/// transient plugin timeouts from stripping/re-adding large frozen blocks and busting KV caches.
#[derive(Default)]
pub(crate) struct TurnStartSystemCache {
    entries: Mutex<BTreeMap<String, SystemPromptAdditions>>,
}

impl TurnStartSystemCache {
    fn actor_prefix(trusted: &BTreeMap<String, Value>) -> String {
        let field = |k: &str| trusted.get(k).and_then(Value::as_str).unwrap_or("");
        format!("{}\0{}\0{}\0", field("spawn_id"), field("principal"), field("role"))
    }

    fn scope_key(
        trusted: &BTreeMap<String, Value>,
        host_stores: Option<&Value>,
    ) -> Option<String> {
        let prefix = Self::actor_prefix(trusted);
        match TrustedConfig::parse_turn_store_partition(trusted.get("turn_store"), host_stores)
            .ok()?
        {
            None => Some(format!(
                "{prefix}\0{}\0{}",
                TrustedConfig::TRUST_TIER_OWNER,
                TrustedConfig::DEFAULT_ACL_HASH
            )),
            Some((alias, tier, acl)) => Some(format!("{prefix}{alias}\0{tier}\0{acl}")),
        }
    }

    pub(crate) fn clear_for(
        &self,
        trusted: &BTreeMap<String, Value>,
        host_stores: Option<&Value>,
    ) {
        let mut map = lock_or_recover(&self.entries);
        if trusted.get("turn_store").is_some_and(|v| !v.is_null()) {
            if let Some(key) = Self::scope_key(trusted, host_stores) {
                map.remove(&key);
                return;
            }
        }
        let prefix = Self::actor_prefix(trusted);
        map.retain(|k, _| !k.starts_with(&prefix));
    }

    fn record(&self, key: String, prepend: Option<String>, append: Option<String>) {
        let mut map = lock_or_recover(&self.entries);
        if prepend.is_none() && append.is_none() {
            map.remove(&key);
            return;
        }
        if !map.contains_key(&key) {
            while map.len() >= MAX_TURN_START_SYSTEM_CACHE_ENTRIES {
                let evict = map
                    .keys()
                    .find(|k| !k.starts_with('\0'))
                    .or_else(|| map.keys().next())
                    .cloned();
                let Some(evict) = evict else { break };
                map.remove(&evict);
            }
        }
        map.insert(key, (prepend, append));
    }

    fn replay_output(&self, key: &str) -> Option<Output> {
        let (prepend_system, append_system) = lock_or_recover(&self.entries).get(key)?.clone();
        if prepend_system.is_none() && append_system.is_none() {
            return None;
        }
        Some(Output::default().with_patch(StatePatch {
            prepend_system,
            append_system,
            ..Default::default()
        }))
    }
}

pub(crate) struct BlockingCallbackOpts<'a> {
    pub timeout: Duration,
    pub on_timeout: OnTimeout,
    pub cancel: Option<&'a CancellationToken>,
    pub turn_start_cache: Option<&'a TurnStartSystemCache>,
    pub host_stores: Option<&'a Value>,
}

const ASYNC_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) async fn send_async_trusted(
    handle: &PluginChildHandle,
    params: EventParams,
    trusted: BTreeMap<String, Value>,
    cancel: Option<&CancellationToken>,
) {
    if trusted.is_empty() {
        handle.send_async(params, cancel).await;
        return;
    }
    let env = EventEnvelope::from_parts(&params, trusted);
    let _ = handle
        .request::<EventEnvelope, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &env,
            ASYNC_CALLBACK_TIMEOUT,
            cancel,
        )
        .await;
}

pub(crate) async fn send_observe_trusted(
    handle: &PluginChildHandle,
    params: EventParams,
    trusted: BTreeMap<String, Value>,
    cancel: Option<&CancellationToken>,
) {
    if trusted.is_empty() {
        handle.send_observe(params, cancel).await;
        return;
    }
    let env = EventEnvelope::from_parts(&params, trusted);
    handle.notify(METHOD_EVENT_OBSERVE, &env, cancel).await;
}

pub(crate) fn try_observe_trusted(
    handle: &PluginChildHandle,
    params: EventParams,
    trusted: BTreeMap<String, Value>,
) {
    if trusted.is_empty() {
        handle.try_observe(params);
        return;
    }
    let env = EventEnvelope::from_parts(&params, trusted);
    handle.try_notify(METHOD_EVENT_OBSERVE, &env);
}

pub(crate) async fn invoke_blocking_callback(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    params: EventParams,
    state: Option<&State>,
    opts: BlockingCallbackOpts<'_>,
) -> Result<Output, String> {
    invoke_blocking_callback_trusted(handle, spec, params, BTreeMap::new(), state, opts).await
}

pub(crate) async fn invoke_blocking_callback_trusted(
    handle: &PluginChildHandle,
    spec: &PluginSpec,
    params: EventParams,
    trusted: BTreeMap<String, Value>,
    state: Option<&State>,
    opts: BlockingCallbackOpts<'_>,
) -> Result<Output, String> {
    let BlockingCallbackOpts { timeout, on_timeout, cancel, turn_start_cache, host_stores } = opts;
    if let Err(err) = validate_turn_store_for_callback(trusted.get("turn_store"), host_stores) {
        if is_turn_cleanup_event(&params.kind) {
            return Ok(Output::default());
        }
        return Err(err);
    }
    let lkg = turn_start_cache
        .filter(|_| params.kind == TURN_START_EVENT && on_timeout == OnTimeout::FailOpen)
        .and_then(|cache| {
            TurnStartSystemCache::scope_key(&trusted, host_stores).map(|k| (cache, k))
        });
    let compact_turn_store = trusted.get("turn_store").filter(|v| !v.is_null()).cloned();
    let res = if trusted.is_empty() {
        handle
            .request::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE, &params, timeout, cancel)
            .await
    } else {
        let env = EventEnvelope::from_parts(&params, trusted);
        handle
            .peer()
            .call_typed::<EventEnvelope, EventHandleResult>(
                METHOD_EVENT_HANDLE,
                &env,
                Some(timeout),
                cancel.cloned(),
            )
            .await
    };
    match res {
        Ok(reply) => {
            let sys_pair = lkg.as_ref().map(|_| {
                reply
                    .patch
                    .as_ref()
                    .map(|p| (p.prepend_system.clone(), p.append_system.clone()))
                    .unwrap_or((None, None))
            });
            let out = maybe_escalate_compact(
                handle,
                spec,
                &params,
                state,
                reply,
                CompactCallCtx { turn_store: compact_turn_store.as_ref(), timeout, cancel },
            )
            .await?;
            if let (Some((cache, key)), Some((prepend, append))) = (lkg, sys_pair) {
                cache.record(key, prepend, append);
            }
            Ok(out)
        }
        Err(e) if e.error_code() == Some(RpcErrorCode::Timeout) => match on_timeout {
            OnTimeout::FailOpen => {
                if let Some(replayed) = lkg.as_ref().and_then(|(c, k)| c.replay_output(k)) {
                    eprintln!(
                        "[plugin:{}] turn.start timed out after {}ms; replaying last-known-good system prompt",
                        handle.plugin_name(),
                        timeout.as_millis()
                    );
                    Ok(replayed)
                } else {
                    Ok(Output::default())
                }
            }
            OnTimeout::FailClosed => {
                Err(format!("plugin '{}' event/handle: {e}", handle.plugin_name()))
            }
        },
        Err(e) if e.error_code() == Some(RpcErrorCode::InvalidParams) => Err(e.message),
        Err(e) => Err(format!("plugin '{}' event/handle: {e}", handle.plugin_name())),
    }
}

async fn invoke_oneshot_tool(
    cmd: &[String],
    spec: &PluginSpec,
    call: &ToolCallEnvelope,
    timeout: Duration,
    cancel: Option<&tokio_util::sync::CancellationToken>,
) -> Result<Output, String> {
    let tname = call.name.as_str();
    let stdin_bytes = serde_json::to_vec(&json!({
        "name": tname,
        "args": call.args,
        "turn": call.turn,
    }))
    .map_err(|e| e.to_string())?;
    let eff_cwd = call
        .trusted
        .get("spawn_cwd")
        .or_else(|| call.trusted.get("workspace_cwd"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let cwd_ref = eff_cwd.as_deref().unwrap_or(&spec.cwd);
    let mut merged_env;
    let env_ref = if let Some(obj) = call.trusted.get("spawn_env").and_then(Value::as_object) {
        merged_env = spec.env.clone();
        for (k, v) in obj {
            if let Some(s) = v.as_str() {
                merged_env.insert(k.clone(), s.to_string());
            }
        }
        &merged_env
    } else {
        &spec.env
    };
    let (code, stdout, stderr) =
        run_oneshot_command(cmd, cwd_ref, env_ref, &stdin_bytes, timeout, cancel)
            .await?
            .map_err(|e| format!("tool '{tname}' failed: {e}"))?;
    let trimmed = stdout.trim_end_matches(['\r', '\n']);
    if code != 0 {
        let detail = if stderr.trim().is_empty() {
            trimmed
        } else {
            stderr.trim()
        };
        return Err(format!("tool '{tname}' exited {code}: {detail}"));
    }
    if trimmed.is_empty() {
        return Ok(Output::default());
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) {
        if let Some(err) = obj.get("error").filter(|v| !v.is_null()) {
            let msg = err.as_str().map(str::to_string).unwrap_or_else(|| err.to_string());
            return Err(format!("tool '{tname}' error: {msg}"));
        }
        if obj.contains_key("parts") || obj.contains_key("text") {
            let mut parts = obj
                .get("parts")
                .and_then(|v| serde_json::from_value::<Vec<Part>>(v.clone()).ok())
                .unwrap_or_default();
            if let Some(text) = obj.get("text").and_then(Value::as_str) {
                if parts.is_empty() {
                    return Ok(Output::text(text));
                }
                parts.insert(0, Part::Text { text: text.to_string() });
            }
            return Ok(Output::default().with_parts(parts));
        }
    }
    Ok(Output::text(trimmed))
}

struct ActiveToolSession {
    ctx: AsyncMutex<Context>,
    queue: EventQueue,
    stop: CancellationToken,
    turn: u64,
    next_step: AtomicU64,
    initial_plugin_state: Mutex<BTreeMap<String, Value>>,
    parent_effects: Option<Arc<NestedSideEffects>>,
}

impl ActiveToolSession {
    fn drain_side_effects(
        &self,
        child: &Context,
    ) -> (bool, BTreeMap<String, Option<Value>>, Vec<crate::Event>) {
        let child_state = child.turn_state();
        let tainted = child_state.tainted;
        let mut baseline = lock_or_recover(&self.initial_plugin_state);
        let mut state_patch = BTreeMap::new();
        for (k, v) in &child_state.plugin_state {
            if baseline.get(k) != Some(v) {
                state_patch.insert(k.clone(), Some(v.clone()));
                baseline.insert(k.clone(), v.clone());
            }
        }
        let removed: Vec<String> = baseline
            .keys()
            .filter(|k| !child_state.plugin_state.contains_key(*k))
            .cloned()
            .collect();
        for k in removed {
            baseline.remove(&k);
            state_patch.insert(k, None);
        }
        let mut emit = Vec::new();
        while let Some(ev) = self.queue.try_pop() {
            if !matches!(ev.kind.as_str(), "model.call" | "tool.exec") {
                emit.push(ev);
            }
        }
        (tainted, state_patch, emit)
    }

    fn flush_to_parent(&self, child: &Context) {
        if let Some(ref effects) = self.parent_effects {
            let (tainted, state_patch, emit) = self.drain_side_effects(child);
            if tainted || !state_patch.is_empty() || !emit.is_empty() {
                effects.record(tainted, state_patch, emit);
            }
        }
    }
}

struct ActiveSessionGuard {
    active: Arc<Mutex<BTreeMap<String, Arc<ActiveToolSession>>>>,
    plugin: String,
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        lock_or_recover(&self.active).remove(&self.plugin);
    }
}

/// Deferred tool bridge wired by [`super::ExecPlugins`] so `tools.invoke`-capable OOP
/// plugins invoke host tools exclusively through [`Context::invoke_tool_checked`], enforcing
/// `ToolPolicy`, `DoorClass`, `tainted` clamping, and `tool.call`/`tool.done` hooks with zero
/// self-recursion.
#[derive(Default)]
pub(crate) struct ContextToolBridge {
    active: Arc<Mutex<BTreeMap<String, Arc<ActiveToolSession>>>>,
    gates: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    blocked_tools: Mutex<BTreeSet<String>>,
}

impl ContextToolBridge {
    pub(crate) fn block_tools(&self, names: impl IntoIterator<Item = String>) {
        lock_or_recover(&self.blocked_tools).extend(names);
    }

    fn plugin_gate(&self, plugin: &str) -> Arc<AsyncMutex<()>> {
        lock_or_recover(&self.gates)
            .entry(plugin.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn blocked_snapshot(&self) -> BTreeSet<String> {
        lock_or_recover(&self.blocked_tools).clone()
    }

    fn install_session(
        &self,
        plugin: &str,
        parent: &Context,
        turn: u64,
    ) -> (Arc<ActiveToolSession>, ActiveSessionGuard, bool) {
        let blocked = self.blocked_snapshot();
        let mut child = parent.clone();
        let parent_effects = child.take_nested_effects();
        child.funcs.retain(|f| !f.is_tool() || !blocked.contains(&f.name));
        let mut child_state = child.turn_state();
        child_state
            .tool_specs
            .retain(|v| v["name"].as_str().is_none_or(|n| !blocked.contains(n)));
        let was_tainted = child_state.tainted;
        let initial_plugin_state = child_state.plugin_state.clone();
        child.set_turn_state(child_state);
        let stop = child.cancel.child_token();
        let session = Arc::new(ActiveToolSession {
            ctx: AsyncMutex::new(child),
            queue: EventQueue::default(),
            stop,
            turn,
            next_step: AtomicU64::new(0),
            initial_plugin_state: Mutex::new(initial_plugin_state),
            parent_effects,
        });
        lock_or_recover(&self.active).insert(plugin.to_string(), session.clone());
        let guard = ActiveSessionGuard { active: self.active.clone(), plugin: plugin.to_string() };
        (session, guard, was_tainted)
    }

    pub(crate) async fn list_tools(&self, plugin: &str) -> Result<ToolsListResult, RpcError> {
        let session = lock_or_recover(&self.active).get(plugin).cloned();
        let blocked = self.blocked_snapshot();
        let Some(sess) = session else {
            return Err(RpcError::new(
                RpcErrorCode::InternalError,
                format!("no active tool session for plugin '{plugin}'"),
            ));
        };
        let ctx = sess.ctx.lock().await;
        let allowed = ctx.authorized_tool_names();
        let ordered: BTreeMap<String, ToolDecl> = ctx
            .funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .filter(|f| !blocked.contains(&f.name))
            .filter(|f| allowed.as_ref().is_none_or(|names| names.iter().any(|n| n == &f.name)))
            .map(|f| (f.name.clone(), tool_decl_from_func(f, None)))
            .collect();
        let tools = ordered.into_values().collect();
        Ok(ToolsListResult { tools })
    }

    pub(crate) async fn call_tool(
        &self,
        plugin: &str,
        params: ToolCallParams,
    ) -> Result<ToolCallResult, RpcError> {
        let session = lock_or_recover(&self.active).get(plugin).cloned();
        let blocked = self.blocked_snapshot();
        let tname = params.name.trim().to_string();
        if blocked.contains(&tname) {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("nested tools.invoke tool call '{tname}' is forbidden"),
            ));
        }
        let Some(sess) = session else {
            return Err(RpcError::new(
                RpcErrorCode::InternalError,
                format!("no active tool session for plugin '{plugin}'"),
            ));
        };
        let step = sess.next_step.fetch_add(1, Ordering::Relaxed) + 1;
        let call = ToolCall {
            id: format!("plugin-{plugin}-{step}"),
            name: tname,
            args: params.args,
            signature: None,
        };
        let mut ctx = sess.ctx.lock().await;
        let invoke_res = ctx
            .invoke_tool_checked(call, sess.turn, step, &sess.queue, &sess.stop)
            .await;
        // Flush monotonic `tainted`, `plugin_state_patch` diffs, and emitted events into the
        // parent accumulator immediately so even subsequent JS throws, timeouts, or
        // cancellations cannot bypass taint clamping or drop side effects.
        sess.flush_to_parent(&ctx);
        let res = invoke_res.map_err(|p| {
            RpcError::new(
                RpcErrorCode::Cancelled,
                p.reason.halt_error().unwrap_or("tool invocation preempted"),
            )
        })?;
        match res.output {
            Ok(text) => {
                Ok(ToolCallResult { text: Some(text), parts: res.parts, ..Default::default() })
            }
            Err(err) => {
                let is_policy = err.contains("blocked by")
                    || err.contains("tainted turn")
                    || err.contains("not allowed")
                    || err.contains("max_door")
                    || err.contains("one-way")
                    || err.contains("denied");
                let code =
                    if is_policy { RpcErrorCode::Forbidden } else { RpcErrorCode::InternalError };
                Err(RpcError::new(code, err))
            }
        }
    }
}

pub(crate) fn register_tool_proxy(
    ctx: &mut Context,
    p: &PreparedSpec,
    t: &ToolDecl,
    tool_bridge: Option<Arc<ContextToolBridge>>,
) -> Result<(), String> {
    if ctx.funcs.iter().any(|f| f.is_tool() && f.name == t.name) {
        return Err(format!("plugin tool '{}' collides with existing tool", t.name));
    }
    let handle = p.handle.clone();
    let oneshot_cmd = t.command.clone();
    if handle.is_none() && oneshot_cmd.is_none() {
        return Ok(());
    }
    let params = if t.parameters.is_null() {
        json!({"type": "object", "properties": {}})
    } else {
        t.parameters.clone()
    };
    let spec = json!({
        "name": t.name,
        "description": t.description,
        "parameters": params,
    });
    let tname = t.name.clone();
    let allow_sub = p.spec.allow_in_subagent;
    let p_spec = p.spec.clone();
    let live_groups = p.live_groups.clone();
    let can_invoke_tools = p.spec.allowed.allows(Capability::ToolsInvoke);
    let timeout = Duration::from_millis(t.timeout_ms.unwrap_or(DEFAULT_TOOL_TIMEOUT_MS).max(1));
    let door = super::super::ToolDeclTurnExt::effective_door(t);
    let mut func = Func::tool_with_state(spec.clone(), move |inp, state| {
        let (handle, oneshot_cmd, tname, p_spec, live_groups, tool_bridge) = (
            handle.clone(),
            oneshot_cmd.clone(),
            tname.clone(),
            p_spec.clone(),
            live_groups.clone(),
            tool_bridge.clone(),
        );
        async move {
            if !allow_sub && inp.ctx().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                return Err(format!("plugin tool '{tname}' is disabled in sub-agents"));
            }
            if !p_spec.groups.is_empty()
                && !p_spec.is_tool_enabled_with(&tname, &lock_or_recover(&live_groups))
            {
                return Err(format!("plugin tool '{tname}' is disabled by group policy"));
            }
            validate_turn_store_for_tool_call(inp.ctx(), inp.payload(), door)?;
            let cancel = inp.ctx().map(|c| &c.cancel);
            let turn = inp.turn();
            let call = ToolCallEnvelope {
                name: tname.clone(),
                args: inp.payload().clone(),
                turn,
                trusted: extract_forwarded_trusted(inp.ctx()),
            };
            if let Some(ref cmd) = oneshot_cmd {
                return invoke_oneshot_tool(cmd, &p_spec, &call, timeout, cancel).await;
            }
            let Some(ref h) = handle else {
                return Err(format!("plugin tool '{tname}' has no active handle"));
            };
            let active_session = if can_invoke_tools {
                match (tool_bridge.as_ref(), inp.ctx()) {
                    (Some(cb), Some(parent)) => {
                        let gate = cb.plugin_gate(&p_spec.name);
                        let gate_guard = gate.lock_owned().await;
                        let (sess, guard, was_tainted) =
                            cb.install_session(&p_spec.name, parent, turn);
                        Some((gate_guard, sess, guard, was_tainted))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let call_res = {
                let _state_guard = h.enter_state(state, false);
                invoke_tool_call_envelope(h, Some(&p_spec), call, timeout, cancel).await
            };
            if let Some((_gate_guard, sess, _guard, was_tainted)) = active_session {
                let child = sess.ctx.lock().await;
                if sess.parent_effects.is_some() {
                    sess.flush_to_parent(&child);
                    return call_res;
                }
                if let Ok(mut out) = call_res {
                    let (tainted, state_patch, emit) = sess.drain_side_effects(&child);
                    if tainted && !was_tainted {
                        out = out.with_patch(StatePatch {
                            tainted: Some(true),
                            ..Default::default()
                        });
                    }
                    if !state_patch.is_empty() {
                        out = out.with_directive(crate::TurnDirective {
                            mutations: vec![crate::TurnMutation::StatePatch(state_patch.clone())],
                            ..Default::default()
                        });
                        out.state_patch.extend(state_patch);
                    }
                    out.emit.extend(emit);
                    return Ok(out);
                }
            }
            call_res
        }
    })
    .with_meta(json!({ crate::META_TOOL_SCHEMA: spec }))
    .with_door(door);
    if let Some(ui) = t.effective_ui_renderer() {
        func = func.with_ui_renderer(ui);
    }
    ctx.tool(func);
    Ok(())
}

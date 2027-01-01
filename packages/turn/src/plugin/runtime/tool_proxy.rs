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
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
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

static NEXT_TOOL_BRIDGE_ID: AtomicU64 = AtomicU64::new(1);

/// Per-bridge active `tools.invoke` plugin call chain carried in the Copy-on-Write
/// [`Context::extensions`] of nested tool sessions. Keying by bridge ID keeps a fresh
/// subagent `TurnRuntimeBridge` isolated from a parent bridge's active gates while
/// blocking re-entry into the same bridge across `JoinSet::spawn` and host tools.
#[derive(Clone, Default)]
struct ActivePluginAncestors {
    by_bridge: BTreeMap<u64, Vec<String>>,
}

#[derive(Default)]
struct ToolOwnership {
    /// Tools owned by each `tools.invoke`-capable plugin (manifest + handshake-registered).
    by_plugin: BTreeMap<String, BTreeSet<String>>,
    /// Tools reported via `RuntimeBridge::block_self_tools` whose owning plugin has not yet
    /// been attributed via `register_plugin_tools`; blocked fail-closed until attributed.
    unattributed: BTreeSet<String>,
}

impl ToolOwnership {
    fn is_attributed(&self, name: &str) -> bool {
        self.by_plugin.values().any(|tools| tools.contains(name))
    }

    fn block_unattributed(&mut self, names: impl IntoIterator<Item = String>) {
        for name in names {
            if !self.is_attributed(&name) {
                self.unattributed.insert(name);
            }
        }
    }

    fn register_plugin_tools(&mut self, plugin: &str, names: impl IntoIterator<Item = String>) {
        let owned = self.by_plugin.entry(plugin.to_string()).or_default();
        for name in names {
            self.unattributed.remove(&name);
            owned.insert(name);
        }
    }

    fn blocked_for(&self, chain: &[String]) -> BTreeSet<String> {
        let mut blocked = self.unattributed.clone();
        for plugin in chain {
            if let Some(owned) = self.by_plugin.get(plugin) {
                blocked.extend(owned.iter().cloned());
            }
        }
        blocked
    }

    fn forbidden_reason(&self, chain: &[String], tool: &str) -> Option<String> {
        if let Some(owner) = chain
            .iter()
            .find(|p| self.by_plugin.get(p.as_str()).is_some_and(|tools| tools.contains(tool)))
        {
            return Some(format_cycle_error(tool, chain, owner));
        }
        if self.unattributed.contains(tool) {
            return Some(format!("nested tools.invoke tool call '{tool}' is forbidden"));
        }
        None
    }
}

fn format_cycle_error(tool: &str, chain: &[String], target: &str) -> String {
    let mut cycle = chain.join(" -> ");
    cycle.push_str(" -> ");
    cycle.push_str(target);
    format!("nested tools.invoke tool call '{tool}' is forbidden (cycle: {cycle})")
}

struct GateWaitEdge {
    holders: Vec<String>,
    target: String,
}

struct GateWaitGuard {
    wait_for: Arc<Mutex<BTreeMap<u64, GateWaitEdge>>>,
    id: u64,
}

impl Drop for GateWaitGuard {
    fn drop(&mut self) {
        lock_or_recover(&self.wait_for).remove(&self.id);
    }
}

/// Returns a cycle path `holder -> target -> ... -> holder` when `target` transitively
/// waits on any plugin gate already held in `holders`.
fn find_wait_cycle(
    edges: &BTreeMap<u64, GateWaitEdge>,
    holders: &[String],
    target: &str,
) -> Option<Vec<String>> {
    let mut visited = BTreeSet::new();
    visited.insert(target.to_string());
    let mut queue = VecDeque::new();
    queue.push_back(vec![target.to_string()]);
    while let Some(path) = queue.pop_front() {
        let Some(cur) = path.last() else { continue };
        for edge in edges.values() {
            if !edge.holders.iter().any(|h| h == cur) {
                continue;
            }
            if holders.iter().any(|h| h == &edge.target) {
                let mut cycle = Vec::with_capacity(path.len() + 2);
                cycle.push(edge.target.clone());
                cycle.extend(path);
                cycle.push(edge.target.clone());
                return Some(cycle);
            }
            if visited.insert(edge.target.clone()) {
                let mut next = path.clone();
                next.push(edge.target.clone());
                queue.push_back(next);
            }
        }
    }
    None
}

struct ActiveToolSession {
    ctx: AsyncMutex<Context>,
    queue: EventQueue,
    stop: CancellationToken,
    turn: u64,
    next_step: AtomicU64,
    initial_plugin_state: Mutex<BTreeMap<String, Value>>,
    parent_effects: Option<Arc<NestedSideEffects>>,
    ancestors: Vec<String>,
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
    session: Arc<ActiveToolSession>,
    // Dropped strictly after `Drop::drop` removes `session` from `active` so a
    // waiting caller cannot install a new session before this one is cleared.
    _gate_guard: OwnedMutexGuard<()>,
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        self.session.stop.cancel();
        let mut active = lock_or_recover(&self.active);
        if active.get(&self.plugin).is_some_and(|cur| Arc::ptr_eq(cur, &self.session)) {
            active.remove(&self.plugin);
        }
    }
}

/// Deferred tool bridge wired by [`super::ExecPlugins`] so `tools.invoke`-capable OOP
/// plugins invoke host tools exclusively through [`Context::invoke_tool_checked`], enforcing
/// `ToolPolicy`, `DoorClass`, `tainted` clamping, and `tool.call`/`tool.done` hooks with zero
/// self-recursion or active-ancestor cycles.
pub(crate) struct ContextToolBridge {
    id: u64,
    active: Arc<Mutex<BTreeMap<String, Arc<ActiveToolSession>>>>,
    gates: Mutex<BTreeMap<String, Arc<AsyncMutex<()>>>>,
    wait_for: Arc<Mutex<BTreeMap<u64, GateWaitEdge>>>,
    next_wait_id: AtomicU64,
    ownership: Mutex<ToolOwnership>,
}

impl Default for ContextToolBridge {
    fn default() -> Self {
        Self {
            id: NEXT_TOOL_BRIDGE_ID.fetch_add(1, Ordering::Relaxed),
            active: Arc::default(),
            gates: Mutex::default(),
            wait_for: Arc::default(),
            next_wait_id: AtomicU64::new(1),
            ownership: Mutex::default(),
        }
    }
}

impl ContextToolBridge {
    pub(crate) fn block_tools(&self, names: impl IntoIterator<Item = String>) {
        lock_or_recover(&self.ownership).block_unattributed(names);
    }

    pub(crate) fn register_plugin_tools(
        &self,
        plugin: &str,
        names: impl IntoIterator<Item = String>,
    ) {
        lock_or_recover(&self.ownership).register_plugin_tools(plugin, names);
    }

    fn plugin_gate(&self, plugin: &str) -> Arc<AsyncMutex<()>> {
        lock_or_recover(&self.gates)
            .entry(plugin.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn ancestors_from(&self, ctx: &Context) -> Vec<String> {
        ctx.extensions
            .get::<ActivePluginAncestors>()
            .and_then(|a| a.by_bridge.get(&self.id).cloned())
            .unwrap_or_default()
    }

    fn reject_if_ancestor(&self, parent: &Context, plugin: &str, tool: &str) -> Result<(), String> {
        let ancestors = self.ancestors_from(parent);
        if ancestors.iter().any(|a| a == plugin) {
            return Err(format_cycle_error(tool, &ancestors, plugin));
        }
        Ok(())
    }

    fn register_gate_wait(
        &self,
        holders: &[String],
        target: &str,
        tool: &str,
    ) -> Result<Option<GateWaitGuard>, String> {
        if holders.is_empty() {
            return Ok(None);
        }
        let mut edges = lock_or_recover(&self.wait_for);
        if let Some(cycle) = find_wait_cycle(&edges, holders, target) {
            return Err(format!(
                "nested tools.invoke tool call '{tool}' is forbidden (concurrent wait cycle: {})",
                cycle.join(" -> ")
            ));
        }
        let id = self.next_wait_id.fetch_add(1, Ordering::Relaxed);
        edges.insert(id, GateWaitEdge { holders: holders.to_vec(), target: target.to_string() });
        Ok(Some(GateWaitGuard { wait_for: self.wait_for.clone(), id }))
    }

    fn blocked_for(&self, chain: &[String]) -> BTreeSet<String> {
        lock_or_recover(&self.ownership).blocked_for(chain)
    }

    fn forbidden_reason(&self, chain: &[String], tool: &str) -> Option<String> {
        lock_or_recover(&self.ownership).forbidden_reason(chain, tool)
    }

    async fn enter_session(
        &self,
        plugin: &str,
        tool: &str,
        parent: &Context,
        turn: u64,
    ) -> Result<(Arc<ActiveToolSession>, ActiveSessionGuard, bool), String> {
        let parent_ancestors = self.ancestors_from(parent);
        if parent_ancestors.iter().any(|a| a == plugin) {
            return Err(format_cycle_error(tool, &parent_ancestors, plugin));
        }
        let gate = self.plugin_gate(plugin);
        let wait_guard = self.register_gate_wait(&parent_ancestors, plugin, tool)?;
        let gate_guard = gate.lock_owned().await;
        drop(wait_guard);
        Ok(self.install_session(plugin, parent, parent_ancestors, turn, gate_guard))
    }

    fn install_session(
        &self,
        plugin: &str,
        parent: &Context,
        mut ancestors: Vec<String>,
        turn: u64,
        gate_guard: OwnedMutexGuard<()>,
    ) -> (Arc<ActiveToolSession>, ActiveSessionGuard, bool) {
        ancestors.push(plugin.to_string());
        let blocked = self.blocked_for(&ancestors);
        let mut child = parent.clone();
        let parent_effects = child.take_nested_effects();
        let mut all_ancestors = child
            .extensions
            .get::<ActivePluginAncestors>()
            .map(|a| (*a).clone())
            .unwrap_or_default();
        all_ancestors.by_bridge.insert(self.id, ancestors.clone());
        child.extensions.insert(all_ancestors);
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
            ancestors,
        });
        lock_or_recover(&self.active).insert(plugin.to_string(), session.clone());
        let guard = ActiveSessionGuard {
            active: self.active.clone(),
            plugin: plugin.to_string(),
            session: session.clone(),
            _gate_guard: gate_guard,
        };
        (session, guard, was_tainted)
    }

    pub(crate) async fn list_tools(&self, plugin: &str) -> Result<ToolsListResult, RpcError> {
        let session = lock_or_recover(&self.active).get(plugin).cloned();
        let Some(sess) = session else {
            return Err(RpcError::new(
                RpcErrorCode::InternalError,
                format!("no active tool session for plugin '{plugin}'"),
            ));
        };
        let blocked = self.blocked_for(&sess.ancestors);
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
        let tname = params.name.trim().to_string();
        let forbidden = match session.as_deref() {
            Some(sess) => self.forbidden_reason(&sess.ancestors, &tname),
            None => self.forbidden_reason(&[plugin.to_string()], &tname),
        };
        if let Some(msg) = forbidden {
            return Err(RpcError::new(RpcErrorCode::Forbidden, msg));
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
                    || err.contains("denied")
                    || err.contains("forbidden");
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
                if can_invoke_tools {
                    if let (Some(cb), Some(parent)) = (tool_bridge.as_ref(), inp.ctx()) {
                        cb.reject_if_ancestor(parent, &p_spec.name, &tname)?;
                    }
                }
                return invoke_oneshot_tool(cmd, &p_spec, &call, timeout, cancel).await;
            }
            let Some(ref h) = handle else {
                return Err(format!("plugin tool '{tname}' has no active handle"));
            };
            let active_session = if can_invoke_tools {
                match (tool_bridge.as_ref(), inp.ctx()) {
                    (Some(cb), Some(parent)) => {
                        Some(cb.enter_session(&p_spec.name, &tname, parent, turn).await?)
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
            if let Some((sess, _guard, was_tainted)) = active_session {
                if call_res.is_err() {
                    // Abort any orphaned in-flight reverse-RPC `call_tool` (e.g. after a
                    // plugin RPC timeout) so `sess.ctx.lock()` cannot block indefinitely.
                    sess.stop.cancel();
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx_with_tools(names: &[&str]) -> Context {
        let mut ctx = Context::default();
        let mut specs = Vec::new();
        for &name in names {
            let spec = json!({
                "name": name,
                "description": name,
                "parameters": {"type": "object", "properties": {}},
            });
            specs.push(spec.clone());
            let label = name.to_string();
            ctx.tool(
                Func::tool(spec, move |_| {
                    let label = label.clone();
                    async move { Ok(Output::text(format!("ran:{label}"))) }
                })
                .with_door(DoorClass::Read),
            );
        }
        ctx.update_turn_state(|st| st.tool_specs = specs);
        ctx
    }

    fn call_params(name: &str) -> ToolCallParams {
        ToolCallParams { name: name.to_string(), args: json!({}), turn: 1 }
    }

    async fn listed_names(bridge: &ContextToolBridge, plugin: &str) -> Vec<String> {
        bridge
            .list_tools(plugin)
            .await
            .expect("list_tools succeeds")
            .tools
            .into_iter()
            .map(|t| t.name)
            .collect()
    }

    async fn wait_until_waiting(bridge: &ContextToolBridge, target: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if lock_or_recover(&bridge.wait_for).values().any(|e| e.target == target) {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for gate wait edge -> {target}"));
    }

    #[tokio::test]
    async fn unattributed_block_tools_fail_closed_until_attributed() {
        let bridge = ContextToolBridge::default();
        bridge.block_tools(
            ["tool_execute", "automation.create", "mystery"].into_iter().map(String::from),
        );
        let mut ctx = test_ctx_with_tools(&["tool_execute", "automation.create", "mystery", "host"]);
        ctx.tool(
            Func::tool(
                json!({"name": "forbid_me", "description": "f", "parameters": {"type": "object"}}),
                |_| async { Err("nested tools.invoke tool call 'x' is forbidden".to_string()) },
            )
            .with_door(DoorClass::Read),
        );

        // Before attribution, every block_self_tools entry stays blocked fail-closed.
        {
            let (_sess, _guard, _) =
                bridge.enter_session("codemode", "tool_execute", &ctx, 1).await.unwrap();
            assert_eq!(listed_names(&bridge, "codemode").await, vec!["forbid_me", "host"]);
            let err =
                bridge.call_tool("codemode", call_params("automation.create")).await.unwrap_err();
            assert_eq!(err.code, RpcErrorCode::Forbidden.code());
            assert_eq!(err.message, "nested tools.invoke tool call 'automation.create' is forbidden");
        }

        // Attribute codemode and automations; leave `mystery` unattributed.
        bridge.register_plugin_tools("codemode", ["tool_execute".to_string()]);
        bridge.register_plugin_tools("automations", ["automation.create".to_string()]);
        // Mirrors core::plugin::exec calling block_self_tools a second time post-handshake.
        bridge.block_tools(["tool_execute", "automation.create"].into_iter().map(String::from));

        // Without an active session, own and unattributed tools return Forbidden while sibling
        // tools report no active session.
        let own_err =
            bridge.call_tool("automations", call_params("automation.create")).await.unwrap_err();
        assert_eq!(own_err.code, RpcErrorCode::Forbidden.code());
        let sib_err =
            bridge.call_tool("codemode", call_params("automation.create")).await.unwrap_err();
        assert_eq!(sib_err.code, RpcErrorCode::InternalError.code());
        assert!(sib_err.message.contains("no active tool session"), "{}", sib_err.message);
        let unattr_err = bridge.call_tool("codemode", call_params("mystery")).await.unwrap_err();
        assert_eq!(unattr_err.code, RpcErrorCode::Forbidden.code());

        // Inside codemode, automation.create is visible and callable; tool_execute and mystery are
        // stripped from both list_tools and child tool_specs.
        let (sess, _guard, _) =
            bridge.enter_session("codemode", "tool_execute", &ctx, 1).await.unwrap();
        assert_eq!(
            listed_names(&bridge, "codemode").await,
            vec!["automation.create", "forbid_me", "host"]
        );
        let child_specs: Vec<String> = sess
            .ctx
            .lock()
            .await
            .turn_state()
            .tool_specs
            .iter()
            .filter_map(|v| v["name"].as_str().map(String::from))
            .collect();
        assert_eq!(child_specs, vec!["automation.create", "forbid_me", "host"]);
        let ok = bridge.call_tool("codemode", call_params("automation.create")).await.unwrap();
        assert_eq!(ok.text.as_deref(), Some("ran:automation.create"));
        let mapped = bridge.call_tool("codemode", call_params("forbid_me")).await.unwrap_err();
        assert_eq!(mapped.code, RpcErrorCode::Forbidden.code());
    }

    #[tokio::test]
    async fn panic_and_drop_unwind_session_and_gate_without_poisoning() {
        let bridge = Arc::new(ContextToolBridge::default());
        bridge.register_plugin_tools("codemode", ["tool_execute".to_string()]);
        bridge.register_plugin_tools("automations", ["automation.create".to_string()]);
        bridge.register_plugin_tools("flywheel", ["flywheel_status".to_string()]);
        let root = test_ctx_with_tools(&["tool_execute", "automation.create", "flywheel_status"]);

        let (a_sess, _a_guard, _) =
            bridge.enter_session("codemode", "tool_execute", &root, 1).await.unwrap();
        let a_ctx = a_sess.ctx.lock().await.clone();

        // Enter B from A, record its stop token, and panic while holding ActiveSessionGuard.
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
        let b_bridge = bridge.clone();
        let b_parent = a_ctx.clone();
        let panicked = tokio::spawn(async move {
            let (b_sess, _b_guard, _) = b_bridge
                .enter_session("automations", "automation.create", &b_parent, 1)
                .await
                .unwrap();
            let _ = stop_tx.send(b_sess.stop.clone());
            panic!("simulated plugin task panic");
        })
        .await
        .expect_err("task should panic");
        assert!(panicked.is_panic());
        let b_stop = stop_rx.await.unwrap();
        assert!(b_stop.is_cancelled(), "dropped session guard must cancel child stop token");
        assert!(!a_sess.stop.is_cancelled(), "parent stop token must remain active");
        assert!(!root.cancel.is_cancelled(), "root cancel token must remain active");
        assert!(!lock_or_recover(&bridge.active).contains_key("automations"));
        assert_eq!(bridge.ancestors_from(&a_ctx), vec!["codemode"]);

        // Sibling A -> C -> B succeeds without B leaked into A or C.
        let (c_sess, _c_guard, _) =
            bridge.enter_session("flywheel", "flywheel_status", &a_ctx, 1).await.unwrap();
        assert_eq!(listed_names(&bridge, "flywheel").await, vec!["automation.create"]);
        let c_ctx = c_sess.ctx.lock().await.clone();
        let (b_sess, b_guard, _) =
            bridge.enter_session("automations", "automation.create", &c_ctx, 1).await.unwrap();
        assert_eq!(b_sess.ancestors, vec!["codemode", "flywheel", "automations"]);

        // A queued waiter for B must keep its newly installed session after b_guard drops.
        let w_bridge = bridge.clone();
        let w_root = root.clone();
        let waiter = tokio::spawn(async move {
            let (_s, _g, _) = w_bridge
                .enter_session("automations", "automation.create", &w_root, 2)
                .await
                .unwrap();
            listed_names(&w_bridge, "automations").await
        });
        tokio::task::yield_now().await;
        drop(b_guard);
        let waiter_tools = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .expect("waiter unblocked")
            .expect("waiter succeeded");
        assert_eq!(waiter_tools, vec!["flywheel_status", "tool_execute"]);
    }

    #[tokio::test]
    async fn direct_ancestor_reentry_rejected_before_gate_lock_and_fresh_bridge_isolated() {
        let bridge1 = ContextToolBridge::default();
        bridge1.register_plugin_tools("codemode", ["tool_execute".to_string()]);
        bridge1.register_plugin_tools("automations", ["automation.create".to_string()]);
        let root = test_ctx_with_tools(&["tool_execute", "automation.create"]);

        let (a_sess, _a_guard, _) =
            bridge1.enter_session("codemode", "tool_execute", &root, 1).await.unwrap();
        let a_ctx = a_sess.ctx.lock().await.clone();
        let (b_sess, _b_guard, _) =
            bridge1.enter_session("automations", "automation.create", &a_ctx, 1).await.unwrap();
        let b_ctx = b_sess.ctx.lock().await.clone();

        let err = tokio::time::timeout(
            Duration::from_secs(1),
            bridge1.enter_session("codemode", "tool_execute", &b_ctx, 1),
        )
        .await
        .expect("must reject immediately without waiting on gate")
        .err()
        .expect("ancestor re-entry must fail");
        assert!(err.contains("forbidden") && err.contains("codemode -> automations -> codemode"), "{err}");

        let oneshot_err =
            bridge1.reject_if_ancestor(&b_ctx, "codemode", "tool_execute").unwrap_err();
        assert_eq!(oneshot_err, err);

        // A fresh subagent bridge has its own bridge ID and gates, so it is not blocked by bridge1.
        let bridge2 = ContextToolBridge::default();
        bridge2.register_plugin_tools("codemode", ["tool_execute".to_string()]);
        let (sub_sess, _sub_guard, _) =
            bridge2.enter_session("codemode", "tool_execute", &b_ctx, 1).await.unwrap();
        assert_eq!(sub_sess.ancestors, vec!["codemode"]);
        let sub_ctx = sub_sess.ctx.lock().await.clone();
        assert!(bridge1.reject_if_ancestor(&sub_ctx, "codemode", "tool_execute").is_err());
    }

    #[tokio::test]
    async fn concurrent_wait_cycles_fail_closed_and_clean_up_on_abort() {
        let bridge = Arc::new(ContextToolBridge::default());
        let root = Context::default();

        // 2-way AB-BA: A waits on B, then B trying A fails closed immediately.
        let (a_sess, a_guard, _) = bridge.enter_session("a", "a_tool", &root, 1).await.unwrap();
        let (b_sess, b_guard, _) = bridge.enter_session("b", "b_tool", &root, 1).await.unwrap();
        let a_ctx = a_sess.ctx.lock().await.clone();
        let b_ctx = b_sess.ctx.lock().await.clone();

        let br = bridge.clone();
        let a_ctx_wait = a_ctx.clone();
        let a_wants_b = tokio::spawn(async move {
            br.enter_session("b", "b_tool", &a_ctx_wait, 1).await
        });
        wait_until_waiting(&bridge, "b").await;

        let cycle_err = bridge
            .enter_session("a", "a_tool", &b_ctx, 1)
            .await
            .err()
            .expect("AB-BA wait cycle must fail closed");
        assert!(
            cycle_err.contains("forbidden") && cycle_err.contains("concurrent wait cycle: b -> a -> b"),
            "{cycle_err}"
        );

        // Aborting A's waiter drops GateWaitGuard so B -> A is no longer rejected as a cycle.
        a_wants_b.abort();
        let _ = a_wants_b.await;
        assert!(lock_or_recover(&bridge.wait_for).is_empty());
        drop(a_guard);
        let (_ba_sess, ba_guard, _) = bridge.enter_session("a", "a_tool", &b_ctx, 1).await.unwrap();
        drop(ba_guard);
        drop(b_guard);

        // 3-way with nested holder: A -> B waits on C, then C trying A fails closed; releasing C
        // lets A -> B acquire C cleanly.
        let (a_sess, _a_guard, _) = bridge.enter_session("a", "a_tool", &root, 2).await.unwrap();
        let a_ctx = a_sess.ctx.lock().await.clone();
        let (ab_sess, _ab_guard, _) = bridge.enter_session("b", "b_tool", &a_ctx, 2).await.unwrap();
        let ab_ctx = ab_sess.ctx.lock().await.clone();
        let (c_sess, c_guard, _) = bridge.enter_session("c", "c_tool", &root, 2).await.unwrap();
        let c_ctx = c_sess.ctx.lock().await.clone();

        let br = bridge.clone();
        let ab_wants_c = tokio::spawn(async move {
            br.enter_session("c", "c_tool", &ab_ctx, 2).await.map(|(s, _g, _)| s.ancestors.clone())
        });
        wait_until_waiting(&bridge, "c").await;

        let err3 = bridge
            .enter_session("a", "a_tool", &c_ctx, 2)
            .await
            .err()
            .expect("nested wait cycle must fail closed");
        assert!(
            err3.contains("forbidden") && err3.contains("concurrent wait cycle: c -> a -> c"),
            "{err3}"
        );

        drop(c_guard);
        let acquired = tokio::time::timeout(Duration::from_secs(5), ab_wants_c)
            .await
            .expect("A -> B -> C unblocked")
            .expect("task succeeded")
            .expect("enter_session succeeded");
        assert_eq!(acquired, vec!["a", "b", "c"]);
        assert!(lock_or_recover(&bridge.wait_for).is_empty());
    }
}

//! Fail-closed read-only `/btw` side-question guard pinned to `(store_alias, thread_id)`.

use super::{
    agent_principal, extract_turn_active_threads, is_fork_actor, is_fork_process_env,
    ENV_FORK_ORIGIN_THREAD, ENV_FORK_READ_ONLY, FORK_WAKE_PREFIX, META_FORK_ORIGIN_THREAD,
    META_FORK_READ_ONLY, SIDE_QUESTION_BOUNDARY_TAG,
};
use crate::actors::{actor_get, strip_agent_prefix};
use crate::conversation::is_side_question_branch_id;
use crate::process::{opt_trimmed as trimmed, ENV_ORIGIN_STORE_ALIAS};
use impromptu_core::{Context, Func, Input, Output, RefFut};
use crate::store_host::{resolve_ctx_attached_backend, resolve_ctx_turn_resolver};
use impromptu_core::state::{
    caller_for_store_ctx, parse_trusted_stores_map, trusted_stores_primary_alias,
    turn_store_scope_from_trusted, StoreAccessKind, StoreBackend,
    DEFAULT_STORE_ALIAS,
};
use impromptu_core::agent::model::{push_turn_patch, read_turn_state};
use impromptu_core::agent::{
    Message, StatePatch, ToolCall, TurnState, TurnToolAuthorizer as ToolAuthorizer,
};
use impromptu_core::tool::{
    current_tool_auth_context, scope_tool_auth_context, ContextToolExt, DoorClass, FuncToolExt,
    TrustedConfig,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Immutable `(store_alias, thread_id)` pin for an active `/btw` side-question turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SideQuestionPin {
    pub store_alias: String,
    pub branch_id: String,
}

fn env_flag_true(name: &str) -> bool {
    std::env::var(name)
        .ok()
        .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE"))
}

fn read_only_fork_env_branch() -> Option<String> {
    env_flag_true(ENV_FORK_READ_ONLY).then(|| {
        std::env::var(ENV_FORK_ORIGIN_THREAD)
            .ok()
            .and_then(|v| trimmed(Some(&v)))
            .unwrap_or_default()
    })
}

fn env_origin_store_alias() -> Option<String> {
    let raw = std::env::var(ENV_ORIGIN_STORE_ALIAS).ok().and_then(|v| trimmed(Some(&v)))?;
    if TrustedConfig::is_valid_store_alias(&raw) {
        Some(raw)
    } else {
        Some(String::new())
    }
}

pub(crate) fn read_only_fork_env_pin() -> Option<SideQuestionPin> {
    let branch_id = read_only_fork_env_branch()?;
    let store_alias = env_origin_store_alias().unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
    Some(SideQuestionPin { store_alias, branch_id })
}

/// Formats the tail-only `/btw` boundary reminder appended after the wake/user message so
/// `system_prompt`, `tool_specs`, and prior turns stay byte-identical for prompt-cache reuse.
pub fn format_side_question_boundary(branch_id: &str) -> String {
    let bid = branch_id.trim();
    format!(
        "{SIDE_QUESTION_BOUNDARY_TAG} This is an isolated, read-only /btw side-question turn on \
         thread '{bid}'. Answer ONLY this side question; do NOT continue, resume, or mutate parent \
         tasks or work. Use only read-only inspection tools (for example \
         store_conversation(thread_id=\"{bid}\", include_ancestors=true) for parent context up to \
         the fork cutoff). All mutating, shell, task-edit, spawn, send, and interactive approval \
         or input tools are blocked. Reply strictly via \
         store_reply(thread_id=\"{bid}\", body=..., waiting_on=[]) with no `to`, `node_id`, \
         `channel`, or `store`."
    )
}

fn is_absent_or_empty_str(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        Some(_) => false,
    }
}

fn is_absent_or_empty_array(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => true,
        Some(Value::Array(a)) => a.is_empty(),
        Some(_) => false,
    }
}

/// Fail-closed tool-call guard for read-only `/btw` side-question turns on the default Store.
pub fn check_side_question_tool_call(
    branch_id: &str,
    tool_name: &str,
    door: DoorClass,
    args: &Value,
) -> Result<(), String> {
    check_side_question_tool_call_for_store(
        DEFAULT_STORE_ALIAS,
        branch_id,
        None,
        tool_name,
        door,
        args,
    )
}

/// Fail-closed tool-call guard for read-only `/btw` side-question turns pinned to
/// `(pinned_store_alias, branch_id)`.
///
/// Permits `DoorClass::Read` inspection tools (excluding interactive `get_input`,
/// `request_tool_access`, and `wait` with `commands`) plus `store_reply` scoped strictly to
/// `(pinned_store_alias, branch_id)` with empty `waiting_on` and no cross-thread/cross-store
/// routing fields.
pub fn check_side_question_tool_call_for_store(
    pinned_store_alias: &str,
    branch_id: &str,
    effective_store_alias: Option<&str>,
    tool_name: &str,
    door: DoorClass,
    args: &Value,
) -> Result<(), String> {
    let name = tool_name.trim();
    let bid = branch_id.trim();
    let pinned = pinned_store_alias.trim();
    let deny = |why: &str| {
        Err(format!("read-only /btw side-question turn denied tool '{name}': {why}"))
    };
    if name == "store_reply" {
        if !TrustedConfig::is_valid_store_alias(pinned) {
            return deny("missing or invalid side-question store_alias");
        }
        if bid.is_empty() {
            return deny("missing side-question branch_id");
        }
        if let Some(eff) = effective_store_alias {
            if eff.trim() != pinned {
                return deny("store_reply may not target another store");
            }
        }
        let Some(obj) = args.as_object() else {
            return deny("store_reply arguments must be an object");
        };
        let tid = obj.get("thread_id").and_then(Value::as_str).map(str::trim).unwrap_or("");
        if tid != bid {
            return deny(&format!("store_reply must target strictly thread_id='{bid}'"));
        }
        if !is_absent_or_empty_array(obj.get("waiting_on")) {
            return deny("store_reply waiting_on must be empty");
        }
        if !is_absent_or_empty_array(obj.get("to")) {
            return deny("store_reply to must be empty");
        }
        if !is_absent_or_empty_str(obj.get("node_id"))
            || !is_absent_or_empty_str(obj.get("channel"))
        {
            return deny("store_reply may not set node_id or channel");
        }
        let store_ok = match obj.get("store") {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => {
                let t = s.trim();
                let norm = t.strip_prefix("store:").unwrap_or(t);
                t.is_empty() || norm == pinned
            }
            Some(_) => false,
        };
        if !store_ok {
            return deny("store_reply may not target another store");
        }
        if !matches!(obj.get("side_question"), None | Some(Value::Null) | Some(Value::Bool(false)))
            || !is_absent_or_empty_str(obj.get("branch_id"))
            || !is_absent_or_empty_array(obj.get("attachments"))
        {
            return deny("store_reply may not set side_question, branch_id, or attachments");
        }
        return Ok(());
    }
    if matches!(name, "get_input" | "request_tool_access") {
        return deny("interactive input and approval tools are disabled");
    }
    if door != DoorClass::Read {
        return deny(&format!("only read-only tools are permitted (got door={})", door.as_str()));
    }
    if name == "wait" && !is_absent_or_empty_array(args.get("commands")) {
        return deny("wait commands are disabled");
    }
    Ok(())
}

fn fork_header_thread(payload: &Value) -> Option<String> {
    let first = payload.get("user_input").and_then(Value::as_str)?.trim_start().lines().next()?;
    let rest = first.strip_prefix(FORK_WAKE_PREFIX)?;
    rest.split_whitespace().find_map(|tok| trimmed(tok.strip_prefix("thread=")))
}

pub(crate) fn side_question_thread_for_payload(store: &dyn StoreBackend, payload: &Value) -> Option<String> {
    extract_turn_active_threads(store, payload)
        .into_iter()
        .find(|t| is_side_question_branch_id(store, t))
}

fn resolve_turn_side_question_thread(
    store: &dyn StoreBackend,
    bare: &str,
    payload: &Value,
    is_inproc_child: bool,
) -> Option<String> {
    if !is_inproc_child {
        if let Some(bid) = read_only_fork_env_branch() {
            return Some(bid);
        }
    }
    let actor = actor_get(store, bare).ok().flatten();
    if let Some(ref a) = actor {
        if a.meta.get(META_FORK_READ_ONLY).and_then(Value::as_bool) == Some(true) {
            return Some(
                trimmed(a.meta.get(META_FORK_ORIGIN_THREAD).and_then(Value::as_str))
                    .unwrap_or_default(),
            );
        }
    }
    let is_fork = (!is_inproc_child && is_fork_process_env())
        || actor.as_ref().is_some_and(is_fork_actor);
    if !is_inproc_child {
        if let Some(ot) = std::env::var(ENV_FORK_ORIGIN_THREAD).ok().and_then(|v| trimmed(Some(&v)))
        {
            if is_side_question_branch_id(store, &ot) {
                return Some(ot);
            }
        }
    }
    side_question_thread_for_payload(store, payload).or_else(|| {
        is_fork
            .then(|| fork_header_thread(payload))
            .flatten()
            .filter(|t| is_side_question_branch_id(store, t))
    })
}

fn primary_alias_from_trusted(trusted: &BTreeMap<String, Value>) -> Option<String> {
    let map = parse_trusted_stores_map(Some(trusted), false).ok()??;
    trusted_stores_primary_alias(map)
        .ok()?
        .or_else(|| map.keys().next().map(String::as_str))
        .map(str::to_string)
}

fn effective_store_alias_for_ctx(ctx: Option<&Context>) -> Option<String> {
    let c = ctx?;
    let trusted = c.trusted();
    match turn_store_scope_from_trusted(&trusted) {
        Ok(Some(sc)) => return Some(sc.origin_alias),
        Err(_) => return Some(String::new()),
        Ok(None) => {}
    }
    let is_child = trusted.contains_key("spawn_id");
    let att = resolve_ctx_attached_backend(c, None);
    let router = resolve_ctx_turn_resolver(c, None);
    if let Some(att) = att.filter(|_| is_child || router.is_none()) {
        return Some(att.alias);
    }
    if let Some(router) = router {
        if let Ok(slot) = router.resolve_turn_store(None, None, StoreAccessKind::Read) {
            return Some(slot.alias);
        }
    }
    match parse_trusted_stores_map(Some(&trusted), false) {
        Err(_) => Some(String::new()),
        Ok(Some(map)) => match trusted_stores_primary_alias(map) {
            Ok(pri) => Some(
                pri.or_else(|| map.keys().next().map(String::as_str))
                    .unwrap_or(DEFAULT_STORE_ALIAS)
                    .to_string(),
            ),
            Err(_) => Some(String::new()),
        },
        Ok(None) => Some(DEFAULT_STORE_ALIAS.to_string()),
    }
}

fn resolve_guard_turn_store(
    ctx: Option<&Context>,
    default_store: Arc<dyn StoreBackend>,
    bare: &str,
) -> Option<(String, Arc<dyn StoreBackend>, String)> {
    let Some(c) = ctx else {
        return Some((DEFAULT_STORE_ALIAS.to_string(), default_store, bare.to_string()));
    };
    let trusted = c.trusted();
    let scope = turn_store_scope_from_trusted(&trusted).ok()?;
    let spawn_id = trusted.get("spawn_id").and_then(Value::as_str);
    let is_child = trusted.contains_key("spawn_id");
    if is_child {
        if let Some(att) = resolve_ctx_attached_backend(c, None) {
            if scope.as_ref().is_some_and(|sc| sc.origin_alias != att.alias) {
                return None;
            }
            let actor_bare = att
                .principal
                .as_deref()
                .and_then(|p| trimmed(Some(p)))
                .map_or_else(|| bare.to_string(), |p| strip_agent_prefix(&p).trim().to_string());
            return Some((att.alias, att.backend, actor_bare));
        }
    }
    if let Some(router) = resolve_ctx_turn_resolver(c, None) {
        let slot = router.resolve_turn_store(None, Some(&trusted), StoreAccessKind::Read).ok()?;
        let caller =
            caller_for_store_ctx(&trusted, Some(&slot.alias), spawn_id, &slot.default_caller);
        let actor_bare = strip_agent_prefix(&caller.principal).trim().to_string();
        return Some((
            slot.alias,
            slot.backend,
            if actor_bare.is_empty() { bare.to_string() } else { actor_bare },
        ));
    }
    if let Some(att) = resolve_ctx_attached_backend(c, None) {
        if scope.as_ref().is_some_and(|sc| sc.origin_alias != att.alias) {
            return None;
        }
        let actor_bare = att
            .principal
            .as_deref()
            .and_then(|p| trimmed(Some(p)))
            .map_or_else(|| bare.to_string(), |p| strip_agent_prefix(&p).trim().to_string());
        return Some((att.alias, att.backend, actor_bare));
    }
    let pri_alias =
        primary_alias_from_trusted(&trusted).unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
    if scope.as_ref().is_some_and(|sc| sc.origin_alias != pri_alias) {
        return None;
    }
    Some((pri_alias, default_store, bare.to_string()))
}

#[derive(Clone, Debug)]
struct SideQuestionTurn {
    pin: SideQuestionPin,
    reminder_injected: bool,
}

/// Shared per-actor `/btw` side-question turn state installed once in [`Context::extensions`].
#[derive(Clone, Default)]
pub(crate) struct SideQuestionGuard {
    active: Arc<Mutex<BTreeMap<String, SideQuestionTurn>>>,
}

impl SideQuestionGuard {
    pub(crate) fn active_pin(&self, actor_id: &str) -> Option<SideQuestionPin> {
        let bare = strip_agent_prefix(actor_id).trim();
        if bare.is_empty() {
            return None;
        }
        let key = agent_principal(bare);
        impromptu_core::lock_or_recover(&self.active)
            .get(&key)
            .map(|t| t.pin.clone())
    }

    pub(crate) fn active_pin_for_trusted(
        guard: Option<&Self>,
        trusted: Option<&BTreeMap<String, Value>>,
        fallback: &str,
    ) -> Option<SideQuestionPin> {
        let is_child = trusted.is_some_and(|t| t.contains_key("spawn_id"));
        let bare = guard_actor_bare_from_trusted(trusted, fallback);
        guard
            .and_then(|g| {
                g.active_pin(&bare)
                    .or_else(|| (!is_child).then(|| g.active_pin(fallback)).flatten())
            })
            .or_else(|| (!is_child).then(read_only_fork_env_pin).flatten())
    }

    pub(crate) fn active_pin_for_ctx(
        ctx: Option<&Context>,
        fallback: &str,
    ) -> Option<SideQuestionPin> {
        let trusted = ctx.map(ContextToolExt::trusted);
        let guard = ctx.and_then(|c| c.extensions.get::<Self>());
        Self::active_pin_for_trusted(guard.as_deref(), trusted.as_deref(), fallback)
    }

    pub(crate) fn active_for_ctx(ctx: Option<&Context>, fallback: &str) -> Option<String> {
        Self::active_pin_for_ctx(ctx, fallback).map(|p| p.branch_id)
    }

    fn set(&self, bare: &str, turn: Option<SideQuestionTurn>) {
        let key = agent_principal(bare);
        let mut map = impromptu_core::lock_or_recover(&self.active);
        match turn {
            Some(t) => {
                map.insert(key, t);
            }
            None => {
                map.remove(&key);
            }
        }
    }

    fn take_pending_reminder(&self, bare: &str) -> Option<String> {
        let key = agent_principal(bare);
        let mut map = impromptu_core::lock_or_recover(&self.active);
        let entry = map.get_mut(&key)?;
        if entry.reminder_injected {
            return None;
        }
        entry.reminder_injected = true;
        Some(entry.pin.branch_id.clone())
    }
}

fn guard_actor_bare_from_trusted(
    trusted: Option<&BTreeMap<String, Value>>,
    fallback: &str,
) -> String {
    let from_ctx = trusted.and_then(|t| {
        t.get("spawn_id")
            .or_else(|| t.get("principal"))
            .and_then(Value::as_str)
            .and_then(|s| trimmed(Some(s)))
    });
    strip_agent_prefix(from_ctx.as_deref().unwrap_or(fallback)).trim().to_string()
}

fn guard_actor_bare(ctx: Option<&Context>, fallback: &str) -> String {
    let trusted = ctx.map(ContextToolExt::trusted);
    guard_actor_bare_from_trusted(trusted.as_deref(), fallback)
}

fn lookup_tool_door_fail_closed(ctx: Option<&Context>, name: &str) -> DoorClass {
    ctx.and_then(|c| c.funcs.iter().find(|f| f.is_tool() && f.name == name))
        .map_or(DoorClass::TwoWay, FuncToolExt::door)
}

struct SideQuestionAuthorizer {
    inner: Arc<dyn ToolAuthorizer>,
    guard: SideQuestionGuard,
    actor_bare: String,
}

impl SideQuestionAuthorizer {
    fn precheck(&self, c: &ToolCall, d: DoorClass) -> Result<(), String> {
        let auth_ctx = current_tool_auth_context();
        let trusted = auth_ctx.as_deref().map(ContextToolExt::trusted);
        let is_child = trusted.as_deref().is_some_and(|t| t.contains_key("spawn_id"));
        let actor = guard_actor_bare_from_trusted(trusted.as_deref(), &self.actor_bare);
        let pin = self
            .guard
            .active_pin(&actor)
            .or_else(|| (!is_child).then(|| self.guard.active_pin(&self.actor_bare)).flatten())
            .or_else(|| (!is_child).then(read_only_fork_env_pin).flatten());
        let Some(pin) = pin else {
            return Ok(());
        };
        let eff_alias = effective_store_alias_for_ctx(auth_ctx.as_deref());
        check_side_question_tool_call_for_store(
            &pin.store_alias,
            &pin.branch_id,
            eff_alias.as_deref(),
            &c.name,
            d,
            &c.args,
        )
    }
}

impl ToolAuthorizer for SideQuestionAuthorizer {
    fn filter_tool_names(
        &self,
        s: &TurnState,
        d: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.inner.filter_tool_names(s, d)
    }
    fn filter_visible_tool_names(
        &self,
        s: &TurnState,
        d: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.inner.filter_visible_tool_names(s, d)
    }
    fn check_call<'a>(
        &'a self,
        s: &'a TurnState,
        c: &'a ToolCall,
        d: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        if let Err(err) = self.precheck(c, d) {
            return Box::pin(async move { Err(err) });
        }
        self.inner.check_call(s, c, d)
    }
    fn check_call_dry_run<'a>(
        &'a self,
        s: &'a TurnState,
        c: &'a ToolCall,
        d: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        if let Err(err) = self.precheck(c, d) {
            return Box::pin(async move { Err(err) });
        }
        self.inner.check_call_dry_run(s, c, d)
    }
}

pub(crate) fn wrap_side_question_authorizer(
    ctx: &mut Context,
    guard: &SideQuestionGuard,
    principal: &str,
) {
    if let Some(existing) = ctx.extensions.get::<Arc<dyn ToolAuthorizer>>() {
        let wrapped: Arc<dyn ToolAuthorizer> = Arc::new(SideQuestionAuthorizer {
            inner: Arc::clone(&existing),
            guard: guard.clone(),
            actor_bare: strip_agent_prefix(principal).trim().to_string(),
        });
        ctx.extensions.insert(wrapped);
    }
}

async fn handle_side_question_guard(
    guard: SideQuestionGuard,
    default_store: Arc<dyn StoreBackend>,
    fallback: String,
    inp: Input,
) -> Result<Output, String> {
    let ctx = inp.ctx.as_deref();
    let is_child = ctx.is_some_and(|c| c.trusted().contains_key("spawn_id"));
    let bare = guard_actor_bare(ctx, &fallback);
    if bare.is_empty() {
        return Ok(Output::default());
    }
    match inp.event.kind.as_str() {
        "turn.start" => {
            let env_pin = (!is_child).then(read_only_fork_env_pin).flatten();
            let resolved = resolve_guard_turn_store(ctx, default_store, &bare);
            let found_pin = if let Some(mut pin) = env_pin {
                if env_origin_store_alias().is_none() {
                    if let Some((alias, _, _)) = resolved {
                        pin.store_alias = alias;
                    }
                }
                Some(pin)
            } else if let Some((store_alias, store, store_bare)) = resolved {
                let pl = inp.event.payload.clone();
                let found = tokio::task::spawn_blocking(move || {
                    resolve_turn_side_question_thread(store.as_ref(), &store_bare, &pl, is_child)
                })
                .await
                .map_err(|e| format!("side-question guard lookup failed: {e}"))?;
                found.map(|branch_id| SideQuestionPin { store_alias, branch_id })
            } else {
                None
            };
            let turn = found_pin.map(|pin| {
                let boundary = format_side_question_boundary(&pin.branch_id);
                let already = inp
                    .event
                    .payload
                    .get("user_input")
                    .and_then(Value::as_str)
                    .is_some_and(|u| u.trim_end().ends_with(&boundary));
                SideQuestionTurn { pin, reminder_injected: already }
            });
            guard.set(&bare, turn);
            Ok(Output::default())
        }
        "step.start" => {
            let Some(bid) = guard.take_pending_reminder(&bare) else {
                return Ok(Output::default());
            };
            Ok(push_turn_patch(
                Output::default(),
                StatePatch {
                    append_messages: vec![Message::user(format_side_question_boundary(&bid))],
                    ..Default::default()
                },
            ))
        }
        "step.done" => {
            if env_flag_true("IMP_HEADLESS") {
                return Ok(Output::default());
            }
            let Some(pin) = guard
                .active_pin(&bare)
                .or_else(|| (!is_child).then(read_only_fork_env_pin).flatten())
            else {
                return Ok(Output::default());
            };
            let Some(ctx_arc) = inp.ctx.clone() else { return Ok(Output::default()); };
            let Some(auth) = ctx_arc.extensions.get::<Arc<dyn ToolAuthorizer>>() else {
                return Ok(Output::default());
            };
            let calls_val = inp
                .event
                .payload
                .get("calls")
                .or_else(|| inp.event.payload.pointer("/reply/calls"))
                .and_then(Value::as_array);
            let Some(calls) = calls_val else { return Ok(Output::default()); };
            let eff_alias = effective_store_alias_for_ctx(Some(&ctx_arc));
            let st = read_turn_state(ctx_arc.as_ref());
            for raw in calls {
                let Ok(tc) = serde_json::from_value::<ToolCall>(raw.clone()) else { continue };
                let door = lookup_tool_door_fail_closed(Some(&ctx_arc), &tc.name);
                let Err(deny) = check_side_question_tool_call_for_store(
                    &pin.store_alias,
                    &pin.branch_id,
                    eff_alias.as_deref(),
                    &tc.name,
                    door,
                    &tc.args,
                ) else {
                    continue;
                };
                let dry_res = scope_tool_auth_context(Arc::clone(&ctx_arc), async {
                    auth.check_call_dry_run(&st, &tc, door).await
                })
                .await;
                if let Err(reason) = dry_res {
                    if reason.contains("interactive confirmation")
                        || reason.contains("explicit confirmation")
                    {
                        return Err(deny);
                    }
                }
            }
            Ok(Output::default())
        }
        "tool.call" => {
            let Some(pin) = guard
                .active_pin(&bare)
                .or_else(|| (!is_child).then(read_only_fork_env_pin).flatten())
            else {
                return Ok(Output::default());
            };
            let name = inp.event.payload.get("name").and_then(Value::as_str).unwrap_or("");
            let args = inp.event.payload.get("args").unwrap_or(&Value::Null);
            let door = lookup_tool_door_fail_closed(ctx, name);
            let eff_alias = effective_store_alias_for_ctx(ctx);
            check_side_question_tool_call_for_store(
                &pin.store_alias,
                &pin.branch_id,
                eff_alias.as_deref(),
                name,
                door,
                args,
            )?;
            Ok(Output::default())
        }
        "turn.error" | "turn.done" => {
            guard.set(&bare, None);
            Ok(Output::default())
        }
        _ => Ok(Output::default()),
    }
}

/// Idempotently installs the fail-closed `/btw` side-question read-only guard on `ctx`.
pub(crate) fn install_side_question_guard(
    ctx: &mut Context,
    store: Arc<dyn StoreBackend>,
    fallback_principal: &str,
) -> SideQuestionGuard {
    if let Some(existing) = ctx.extensions.get::<SideQuestionGuard>() {
        return (*existing).clone();
    }
    let guard = SideQuestionGuard::default();
    ctx.extensions.insert(guard.clone());
    let g = guard.clone();
    let fb = fallback_principal.to_string();
    ctx.func(
        Func::on(
            "actor_bridge.side_question_guard",
            ["turn.start", "step.start", "step.done", "tool.call", "turn.error", "turn.done"],
            move |inp, _| handle_side_question_guard(g.clone(), store.clone(), fb.clone(), inp),
        )
        .with_priority(i32::MIN),
    );
    guard
}

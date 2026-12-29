//! Store error escalation (`turn.error` / `turn.done`) and fatal worker exit relay.

use crate::activity::{extract_explicit_trigger_refs, normalize_node_ref};
use crate::actors::{
    actor_get, actor_patch_meta, agent_list, canonical_actor_id, set_working_on,
    strip_agent_prefix, ActorBody, TAG_ACTOR, TAG_OFFLINE,
};
use crate::conversation::{
    is_isolated_branch_node, is_side_question_branch, is_valid_thread_parent, reply_in_store,
    walk_to_thread_root, ReplyReq,
};
use crate::edges::{
    list_registered_plugin_channels, list_registered_user_channels,
    resolve_about_tag_plugin_channel, resolve_node_channel, EDGE_KIND_WORKING_ON,
};
use crate::process::opt_trimmed;
use crate::store_util::has_tag;
use crate::task_dispatch::TAG_TASK;
use crate::waiting::{is_multi_user_config_path, is_multi_user_store, WaitTarget, WaitTargetKind};
use impromptu_core::{lock_or_recover, Context, Output};
use impromptu_core::agent::model::read_turn_state;
use impromptu_core::tool::ContextToolExt;
use impromptu_core::state::{
    is_human_principal, Caller, CommitError, CommitOp, Handle, Node, Precondition,
    DEFAULT_HUMAN_PRINCIPAL,
};
use crate::store_host::resolve_ctx_turn_resolver;
use impromptu_core::state::{
    caller_for_store_ctx, trusted_store_is_read_only, turn_store_scope_from_trusted,
    StoreAccessKind, StoreBackend, StoreBackendExt, DEFAULT_STORE_ALIAS,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type ActiveTriggerSlot = Arc<Mutex<Option<(u64, Option<String>, Vec<String>)>>>;
type FatalRoutingSlot = Arc<Mutex<FatalExitRouting>>;

#[derive(Clone, Default)]
struct FatalExitRouting {
    active_non_primary: Option<Option<EscalationDest>>,
    last_non_primary_error: Option<(Option<EscalationDest>, String)>,
}

impl FatalExitRouting {
    fn record_turn_event(
        &mut self,
        is_turn_done: bool,
        status: &str,
        is_err: bool,
        payload_error: Option<&str>,
        fallback_text: &str,
        route_non_primary: Option<Option<EscalationDest>>,
    ) {
        if !is_turn_done {
            if is_err {
                self.active_non_primary = route_non_primary;
            }
            return;
        }
        self.active_non_primary = None;
        let is_prestart_denial = status == "denied" && payload_error.is_none();
        if status == "completed" {
            self.last_non_primary_error = None;
        } else if is_err && !is_prestart_denial {
            let err_text = payload_error.unwrap_or(fallback_text).to_string();
            self.last_non_primary_error = route_non_primary.map(|dest| (dest, err_text));
        }
    }
}

#[derive(Clone)]
struct EscalationDest {
    alias: Option<String>,
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    role: Option<String>,
    is_primary: bool,
}

enum EscalationRoute {
    Writable(Box<EscalationDest>),
    Skip { non_primary: bool },
}

fn resolve_escalation_route(
    ctx: Option<&Context>,
    primary_store: &Arc<dyn StoreBackend>,
    primary_caller: &Caller,
    fallback_role: Option<&str>,
) -> EscalationRoute {
    let Some(c) = ctx else {
        return EscalationRoute::Writable(Box::new(EscalationDest {
            alias: None,
            store: primary_store.clone(),
            caller: primary_caller.clone(),
            role: fallback_role.map(str::to_string),
            is_primary: true,
        }));
    };
    let trusted = c.trusted();
    let Ok(scope) = turn_store_scope_from_trusted(&trusted) else {
        return EscalationRoute::Skip { non_primary: true };
    };
    let Ok(pri) = super::trusted_primary_store(&trusted) else {
        return EscalationRoute::Skip { non_primary: true };
    };
    let pri_alias = pri.as_ref().map_or(DEFAULT_STORE_ALIAS, |p| p.alias.as_str());
    let scope_non_primary = scope.as_ref().is_some_and(|sc| sc.origin_alias != pri_alias);
    if let Some(router) = resolve_ctx_turn_resolver(c, None) {
        let Ok(slot) = router.resolve_turn_store(None, Some(&trusted), StoreAccessKind::Write) else {
            return EscalationRoute::Skip { non_primary: scope_non_primary };
        };
        let (store, caller, role) = if slot.primary {
            (primary_store.clone(), primary_caller.clone(), fallback_role.map(str::to_string))
        } else {
            let caller = caller_for_store_ctx(&trusted, Some(&slot.alias), None, &slot.default_caller);
            let role = trusted
                .get(super::TRUSTED_STORES_KEY)
                .and_then(|v| v.get(&slot.alias))
                .and_then(|e| opt_trimmed(e.get("role").and_then(Value::as_str)))
                .or_else(|| fallback_role.map(str::to_string));
            (Arc::clone(&slot.backend), caller, role)
        };
        return EscalationRoute::Writable(Box::new(EscalationDest {
            alias: Some(slot.alias.clone()),
            store,
            caller,
            role,
            is_primary: slot.primary,
        }));
    }
    if let Some(ref sc) = scope {
        if sc.origin_alias != pri_alias {
            return EscalationRoute::Skip { non_primary: true };
        }
        if trusted_store_is_read_only(&trusted, &sc.origin_alias).unwrap_or(true)
            || !sc.allowed_write.iter().any(|a| a == &sc.origin_alias)
        {
            return EscalationRoute::Skip { non_primary: false };
        }
        return EscalationRoute::Writable(Box::new(EscalationDest {
            alias: Some(sc.origin_alias.clone()),
            store: primary_store.clone(),
            caller: primary_caller.clone(),
            role: fallback_role.map(str::to_string),
            is_primary: true,
        }));
    }
    if pri.as_ref().is_some_and(|p| p.read_only) {
        return EscalationRoute::Skip { non_primary: false };
    }
    EscalationRoute::Writable(Box::new(EscalationDest {
        alias: pri.map(|p| p.alias),
        store: primary_store.clone(),
        caller: primary_caller.clone(),
        role: fallback_role.map(str::to_string),
        is_primary: true,
    }))
}

/// Returns `true` when `meta["pid"]` parses as a non-zero `u64` different from `self_pid`.
/// Absent, `null`, `0`, and non-integer values are treated as NOT superseded.
pub(crate) fn meta_pid_is_superseded(meta: &Value, self_pid: u64) -> bool {
    meta.get("pid").and_then(Value::as_u64).is_some_and(|pid| pid != 0 && pid != self_pid)
}

/// Returns `true` when `principal`'s persisted actor node on `store` is owned by a different
/// non-zero `meta.pid` than the current process. Missing actor nodes, absent/`null`/`0`/
/// non-integer `meta.pid`, and `actor_get` errors are treated as NOT superseded.
pub(crate) fn is_actor_superseded_by_pid(store: &Arc<dyn StoreBackend>, principal: &str) -> bool {
    let self_pid = u64::from(std::process::id());
    actor_get(store.as_ref(), principal)
        .ok()
        .flatten()
        .is_some_and(|actor| meta_pid_is_superseded(&actor.meta, self_pid))
}

/// CAS-guarded (`Precondition::NodeVersion`) equivalent of [`crate::actors::mark_actor_offline`]
/// that skips the offline transition whenever the actor node's persisted `meta.pid` has been
/// superseded by a different non-zero PID (including concurrently between read and commit).
pub(crate) fn mark_actor_offline_if_owned(store: &Arc<dyn StoreBackend>, id: &str) {
    let Ok(aid) = canonical_actor_id(id) else { return };
    let self_pid = u64::from(std::process::id());
    for _ in 0..4 {
        let Some(cur) =
            store.node_get(&aid).ok().flatten().filter(|n| !n.deleted && n.has_tag(TAG_ACTOR))
        else {
            return;
        };
        let was_offline = cur.has_tag(TAG_OFFLINE);
        let mut body: ActorBody = serde_json::from_value(cur.body).unwrap_or_default();
        if meta_pid_is_superseded(&body.meta, self_pid) {
            return;
        }
        let mut meta_changed = false;
        if let Some(obj) = body.meta.as_object_mut() {
            meta_changed = crate::activity::clear_active_turn_meta(obj);
        }
        let mut ops = Vec::new();
        if let Ok(edges) = store.edge_list_by_kind(Some(&aid), None, Some(EDGE_KIND_WORKING_ON)) {
            for e in edges {
                if let Ok(dst) = Handle::parse(&e.dst) {
                    ops.push(CommitOp::DeleteEdge {
                        actor: aid.clone(),
                        src: aid.clone(),
                        dst,
                        kind: Some(EDGE_KIND_WORKING_ON.into()),
                    });
                }
            }
        }
        if meta_changed {
            if let Ok(val) = serde_json::to_value(&body) {
                ops.push(CommitOp::PutNode {
                    id: Some(aid.clone()),
                    tags: Vec::new(),
                    owner: cur.owner.clone(),
                    body: val,
                });
            }
        }
        if !was_offline {
            ops.push(CommitOp::AddTags {
                id: aid.clone(),
                tags: vec![TAG_OFFLINE.into()],
                actor: aid.clone(),
            });
        }
        if ops.is_empty() {
            return;
        }
        match store.commit_as(
            &Caller::raw(aid.clone()),
            &[Precondition::NodeVersion { id: aid.clone(), expected: cur.version }],
            &ops,
        ) {
            Err(CommitError::PreconditionFailed(_)) => continue,
            _ => return,
        }
    }
}

/// Relay handle reporting fatal worker exits to its supervisor / lead target in `Store`.
#[derive(Clone)]
pub struct ErrorRelay {
    store: Arc<dyn StoreBackend>,
    caller: Caller,
    role: Option<String>,
    target: String,
    pause: Option<crate::checkpoint::PauseCheckpointHandle>,
    fatal_routing: FatalRoutingSlot,
}

impl ErrorRelay {
    pub fn notify_fatal_exit(&self, err: &str) {
        if self.pause.as_ref().is_some_and(|h| h.is_clean_pause_exit()) {
            return;
        }
        let routing = lock_or_recover(&self.fatal_routing).clone();
        let non_primary = routing.active_non_primary.or_else(|| {
            routing
                .last_non_primary_error
                .and_then(|(dest, last_err)| (!last_err.is_empty() && last_err == err).then_some(dest))
        });
        let (store, caller, role) = match non_primary {
            Some(Some(dest)) => (dest.store, dest.caller, dest.role),
            Some(None) => return,
            None => (self.store.clone(), self.caller.clone(), self.role.clone()),
        };
        let actor = actor_get(store.as_ref(), &caller.principal).ok().flatten();
        if actor
            .as_ref()
            .is_some_and(|a| meta_pid_is_superseded(&a.meta, u64::from(std::process::id())))
        {
            return;
        }
        let prev_working_on = actor.and_then(|a| a.working_on);
        let _ = set_working_on(store.as_ref(), &caller, None);
        let _ = crate::activity::record_turn_end(store.as_ref(), &caller.principal, None);
        emit_worker_err(
            &store,
            &caller,
            WorkerErr {
                role: role.as_deref(),
                target: &self.target,
                status: "fatal_exit",
                detail: err,
                turn: None,
                hint_node_id: prev_working_on.as_deref(),
            },
        );
    }
}

/// Attaches `turn.start` / `turn.error` / `turn.done` Store error escalation and returns an
/// optional [`ErrorRelay`] for fatal exit reporting.
pub fn attach_error_escalation(
    ctx: &mut Context,
    store: Option<&Arc<dyn StoreBackend>>,
    principal: Option<&str>,
    role: Option<&str>,
    error_target: Option<&str>,
) -> Option<ErrorRelay> {
    let (Some(st), Some(p)) = (store, principal) else {
        return None;
    };
    if super::ctx_primary_is_read_only(ctx) {
        return None;
    }
    let target = opt_trimmed(error_target).filter(|t| t != p);
    let caller = Caller::new(p);
    let role_owned = role.map(str::to_string);
    let active_trigger: ActiveTriggerSlot = Arc::new(Mutex::new(None));
    let escalated_turn: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
    let fatal_routing: FatalRoutingSlot = Arc::new(Mutex::new(FatalExitRouting::default()));

    let (trig_s, esc_s, np_s, st_s, caller_s, role_s) = (
        Arc::clone(&active_trigger),
        Arc::clone(&escalated_turn),
        Arc::clone(&fatal_routing),
        st.clone(),
        caller.clone(),
        role_owned.clone(),
    );
    ctx.on("store:error_escalation_turn_start", ["turn.start"], move |inp, _| {
        let (trig_slot, esc_slot, np_slot, st_c, caller_c, role_c) = (
            Arc::clone(&trig_s),
            Arc::clone(&esc_s),
            Arc::clone(&np_s),
            st_s.clone(),
            caller_s.clone(),
            role_s.clone(),
        );
        async move {
            if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                return Ok(Output::default());
            }
            let turn = inp.event.payload["turn"].as_u64().unwrap_or(0);
            let ids = resolve_turn_trigger_node_ids(&inp.event.payload);
            *lock_or_recover(&esc_slot) = None;
            let dest = match resolve_escalation_route(
                inp.ctx.as_deref(),
                &st_c,
                &caller_c,
                role_c.as_deref(),
            ) {
                EscalationRoute::Writable(d) => {
                    let d = *d;
                    lock_or_recover(&np_slot).active_non_primary =
                        (!d.is_primary).then(|| Some(d.clone()));
                    d
                }
                EscalationRoute::Skip { non_primary } => {
                    *lock_or_recover(&trig_slot) = None;
                    lock_or_recover(&np_slot).active_non_primary = non_primary.then_some(None);
                    return Ok(Output::default());
                }
            };
            *lock_or_recover(&trig_slot) = (!ids.is_empty()).then_some((turn, dest.alias, ids));
            let (dst_st, dst_p) = (dest.store, dest.caller.principal);
            let _ = tokio::task::spawn_blocking(move || set_last_turn_error(&dst_st, &dst_p, None))
                .await;
            Ok(Output::default())
        }
    });

    let cfg_path = impromptu_core::pkg::runtime::config_path(&ctx.trusted());
    let (st_d, caller_d, role_d, target_d, cfg_d, trig_d, esc_d, np_d) = (
        st.clone(),
        caller.clone(),
        role_owned.clone(),
        target.clone(),
        cfg_path,
        Arc::clone(&active_trigger),
        Arc::clone(&escalated_turn),
        Arc::clone(&fatal_routing),
    );
    ctx.on("store:error_escalation", ["turn.error", "turn.done"], move |inp, _| {
        let (st_c, caller_c, role_c, target_c, cfg_c, trig_slot, esc_slot, np_slot) = (
            st_d.clone(),
            caller_d.clone(),
            role_d.clone(),
            target_d.clone(),
            cfg_d.clone(),
            Arc::clone(&trig_d),
            Arc::clone(&esc_d),
            Arc::clone(&np_d),
        );
        async move {
            if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                return Ok(Output::default());
            }
            let is_err_ev = inp.event.kind == "turn.error";
            let st_s = inp.event.payload["status"]
                .as_str()
                .unwrap_or(if is_err_ev { "error" } else { "" });
            let payload_err = inp.event.payload["error"].as_str();
            let ft = payload_err
                .filter(|s| !s.trim().is_empty())
                .or_else(|| inp.event.payload["final_text"].as_str())
                .unwrap_or("");
            let turn = inp.event.payload["turn"].as_u64().unwrap_or(0);
            let steps = inp.event.payload["steps"].as_u64().unwrap_or(0) as u32;
            let is_err =
                is_err_ev || matches!(st_s, "model_error" | "aborted" | "error" | "denied");
            let is_turn_done = inp.event.kind == "turn.done";
            let dest = match resolve_escalation_route(
                inp.ctx.as_deref(),
                &st_c,
                &caller_c,
                role_c.as_deref(),
            ) {
                EscalationRoute::Writable(d) => {
                    let d = *d;
                    let route_np = (!d.is_primary).then(|| Some(d.clone()));
                    lock_or_recover(&np_slot).record_turn_event(
                        is_turn_done,
                        st_s,
                        is_err,
                        payload_err,
                        ft,
                        route_np,
                    );
                    d
                }
                EscalationRoute::Skip { non_primary } => {
                    lock_or_recover(&np_slot).record_turn_event(
                        is_turn_done,
                        st_s,
                        is_err,
                        payload_err,
                        ft,
                        non_primary.then_some(None),
                    );
                    let mut g = lock_or_recover(&trig_slot);
                    if g.as_ref().is_some_and(|(t, _, _)| *t == turn) {
                        g.take();
                    }
                    return Ok(Output::default());
                }
            };
            let EscalationDest {
                alias: dest_alias,
                store: st_c,
                caller: caller_c,
                role: role_c,
                is_primary: _,
            } = dest;
            let is_pausing = inp
                .ctx()
                .and_then(|c| c.extensions.get::<crate::checkpoint::PauseCheckpointHandle>())
                .is_some_and(|h| h.is_pausing());
            let parked_no_wake = is_err_ev
                && ft.trim_start().starts_with("[turn parked with no active wake source:");
            let is_shutdown_interrupt = !parked_no_wake
                && (is_pausing
                    || inp.ctx().is_some_and(|c| {
                        c.cancel.is_cancelled() || c.shutting_down || read_turn_state(c).shutting_down
                    }));

            if is_err && is_shutdown_interrupt {
                {
                    let mut g = lock_or_recover(&trig_slot);
                    if g.as_ref().is_some_and(|(t, _, _)| *t == turn) {
                        g.take();
                    }
                }
                let p_c = caller_c.principal.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if !is_actor_superseded_by_pid(&st_c, &p_c) {
                        let _ = crate::activity::clear_interrupted_turn(st_c.as_ref(), &p_c);
                    }
                })
                .await;
                return Ok(Output::default());
            }

            if is_err {
                {
                    let mut g = lock_or_recover(&esc_slot);
                    if *g == Some(turn) {
                        return Ok(Output::default());
                    }
                    *g = Some(turn);
                }
                let trig_nids = match lock_or_recover(&trig_slot).take() {
                    Some((t, alias, ids)) if t == turn && alias == dest_alias => ids,
                    _ => Vec::new(),
                };
                let trig_nid = trig_nids.first().cloned();
                let (st_o, ft_o) = (st_s.to_string(), ft.to_string());
                let summary = summarize_turn_error(st_s, ft);
                let escalate = is_err_ev
                    || matches!(st_s, "model_error" | "aborted")
                    || (st_s == "error" && !ft.trim_start().starts_with("[turn denied:"));
                let _ = tokio::task::spawn_blocking(move || {
                    if escalate {
                        if let Some(ref tgt) = target_c {
                            emit_worker_err(
                                &st_c,
                                &caller_c,
                                WorkerErr {
                                    role: role_c.as_deref(),
                                    target: tgt,
                                    status: &st_o,
                                    detail: &ft_o,
                                    turn: Some((turn, steps)),
                                    hint_node_id: trig_nid.as_deref(),
                                },
                            );
                        }
                    }
                    let _ = crate::activity::record_turn_end(st_c.as_ref(), &caller_c.principal, None);
                    set_last_turn_error(
                        &st_c,
                        &caller_c.principal,
                        Some(json!({
                            "turn": turn,
                            "status": st_o,
                            "error": summary,
                            "node_id": trig_nid,
                            "at": st_c.now_ms(),
                        })),
                    );
                    if !trig_nids.is_empty() {
                        surface_conversational_turn_error(
                            &st_c,
                            &caller_c,
                            role_c.as_deref(),
                            cfg_c.as_deref(),
                            &trig_nids,
                            &summary,
                        );
                    }
                })
                .await;
            } else if inp.event.kind == "turn.done" {
                {
                    let mut g = lock_or_recover(&trig_slot);
                    if g.as_ref().is_some_and(|(t, _, _)| *t == turn) {
                        g.take();
                    }
                }
                let is_force_preempt = st_s == "preempted"
                    && inp.event.payload["force_stop"].as_bool() == Some(true);
                if !is_force_preempt && *lock_or_recover(&esc_slot) != Some(turn) {
                    let p_c = caller_c.principal.clone();
                    let _ = tokio::task::spawn_blocking(move || set_last_turn_error(&st_c, &p_c, None)).await;
                }
            }
            Ok(Output::default())
        }
    });

    let pause = ctx
        .extensions
        .get::<crate::checkpoint::PauseCheckpointHandle>()
        .map(|h| (*h).clone());
    target.map(|t| ErrorRelay {
        store: Arc::clone(st),
        caller,
        role: role_owned,
        target: t,
        pause,
        fatal_routing,
    })
}

struct WorkerErr<'a> {
    role: Option<&'a str>,
    target: &'a str,
    status: &'a str,
    detail: &'a str,
    turn: Option<(u64, u32)>,
    hint_node_id: Option<&'a str>,
}

fn emit_worker_err(st: &Arc<dyn StoreBackend>, caller: &Caller, err: WorkerErr<'_>) {
    let WorkerErr { role, target: sp, status, detail, turn, hint_node_id } = err;
    let me = caller.principal.as_str();
    let short_me = strip_agent_prefix(me);
    let me_actor = actor_get(st.as_ref(), me).ok().flatten();
    let routed_pm = if crate::task_shepherd::is_lead_target_sync(st.as_ref(), sp) {
        crate::task_shepherd::resolve_active_pm_for_actor_sync(st.as_ref(), me, me_actor.as_ref(), hint_node_id)
    } else {
        None
    };
    let r = if sp.contains(':') { sp.to_string() } else { format!("role:{sp}") };
    let targets: Vec<String> = if let Some((ref shepherd, _)) = routed_pm {
        vec![shepherd.pm_id.clone()]
    } else if actor_get(st.as_ref(), sp)
        .ok()
        .flatten()
        .is_some_and(|a| a.short_id() != short_me)
    {
        vec![sp.to_string()]
    } else {
        let act: Vec<String> = agent_list(st.as_ref(), Some(&r), None)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|a| (a.short_id() != short_me).then(|| a.short_id().to_string()))
            .collect();
        if !act.is_empty() {
            act
        } else if sp != me && sp != short_me {
            vec![sp.to_string()]
        } else {
            Vec::new()
        }
    };
    let mut p = json!({ "principal": short_me, "role": role, "status": status, "error": detail });
    if let Some((ref shepherd, ref nid)) = routed_pm {
        p["node_id"] = json!(nid);
        p["goal_id"] = json!(shepherd.goal_id);
    }
    if let Some((t, s)) = turn {
        p["turn"] = json!(t);
        p["steps"] = json!(s);
    }
    for t in targets {
        let _ = st.emit_event(caller, "worker.error", &t, Some(p.clone()));
    }
}

pub(crate) fn extract_store_trigger_node_id(payload: &Value) -> Option<String> {
    let strip_node = |raw: &str| -> Option<String> {
        let s = raw.trim();
        let id = s.strip_prefix("node:").unwrap_or(s);
        if id.is_empty()
            || id == "human"
            || id.starts_with("human:")
            || id.starts_with("agent:")
            || id.starts_with("role:")
            || id.starts_with("supervisor:")
        {
            None
        } else {
            Some(id.to_string())
        }
    };
    if let Some(ui) = payload.get("user_input").and_then(Value::as_str) {
        if ui.starts_with("[store") {
            if let Some((_, raw_json)) = ui.split_once("] ") {
                if let Ok(v) = serde_json::from_str::<Value>(raw_json.trim()) {
                    for key in ["src", "node_id", "id"] {
                        if let Some(c) = v.get(key).and_then(Value::as_str).and_then(strip_node) {
                            return Some(c);
                        }
                    }
                }
            }
        }
    }
    payload
        .get("source")
        .and_then(Value::as_str)
        .and_then(|s| s.strip_prefix("store:"))
        .and_then(|rest| {
            let tail = rest.rsplit(':').next().unwrap_or(rest);
            if rest.contains(':') && !rest.starts_with("node:") {
                (!rest.starts_with("role:") && !rest.starts_with("agent:"))
                    .then(|| strip_node(tail))
                    .flatten()
            } else {
                strip_node(rest)
            }
        })
}

fn summarize_turn_error(status: &str, final_text: &str) -> String {
    let collapsed = final_text.split_whitespace().collect::<Vec<_>>().join(" ");
    let raw = if collapsed.is_empty() { status } else { collapsed.as_str() };
    let mut out = String::new();
    for (i, ch) in raw.chars().enumerate() {
        if i >= 220 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn set_last_turn_error(store: &Arc<dyn StoreBackend>, principal: &str, err: Option<Value>) {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return;
    }
    if err.is_none()
        && actor_get(store.as_ref(), clean)
            .ok()
            .flatten()
            .is_none_or(|a| a.meta.get("last_turn_error").is_none())
    {
        return;
    }
    let _ = actor_patch_meta(
        store.as_ref(),
        &Caller::new(clean),
        clean,
        [("last_turn_error".into(), err)],
        None,
    );
}

fn resolve_turn_trigger_node_ids(payload: &Value) -> Vec<String> {
    let (mut nodes, _thread_hint) = extract_explicit_trigger_refs(payload);
    if let Some(fallback) = extract_store_trigger_node_id(payload)
        .and_then(|s| normalize_node_ref(&s))
        .filter(|f| !nodes.iter().any(|n| n == f))
    {
        nodes.push(fallback);
    }
    nodes
}

fn resolve_error_reply_root(store: &Arc<dyn StoreBackend>, trigger_node: &Node) -> Option<Node> {
    if is_valid_thread_parent(trigger_node) {
        return walk_to_thread_root(store.as_ref(), trigger_node.clone());
    }
    if !has_tag(&trigger_node.tags, TAG_TASK) {
        return None;
    }

    // Internal/task-scoped wakes fail closed on channel-list errors, prefer any detached
    // `<plugin>_thread_id` anchored in that plugin's registered channel, and fall back to
    // `thread_id` only if it stays within the task's plugin channel.
    let registered = list_registered_plugin_channels(store.as_ref()).ok()?;
    let user_channels = list_registered_user_channels(store.as_ref()).ok()?;
    let task_plugin_ch = resolve_node_channel(trigger_node, &registered, &user_channels)
        .filter(|ch| registered.iter().any(|rc| rc.id == *ch))
        .or_else(|| resolve_about_tag_plugin_channel(trigger_node, &registered, true));

    for rc in &registered {
        let snake_key = format!("{}_thread_id", rc.plugin);
        let camel_key = format!("{}ThreadId", rc.plugin);
        for key in [&snake_key, &camel_key] {
            let Some(tid) = trigger_node
                .body
                .get(key.as_str())
                .and_then(Value::as_str)
                .and_then(normalize_node_ref)
                .filter(|id| id != &trigger_node.id)
            else {
                continue;
            };
            let Some(thread_node) = store.node_get(&tid).ok().flatten().filter(|n| !n.deleted)
            else {
                continue;
            };
            let Some(root) = walk_to_thread_root(store.as_ref(), thread_node) else {
                continue;
            };
            let root_ch = resolve_node_channel(&root, &registered, &user_channels);
            if root_ch.as_deref() == Some(rc.id.as_str()) {
                return Some(root);
            }
        }
    }

    for key in ["thread_id", "threadId"] {
        let Some(tid) = trigger_node
            .body
            .get(key)
            .and_then(Value::as_str)
            .and_then(normalize_node_ref)
            .filter(|id| id != &trigger_node.id)
        else {
            continue;
        };
        let Some(thread_node) = store.node_get(&tid).ok().flatten().filter(|n| !n.deleted) else {
            continue;
        };
        let Some(root) = walk_to_thread_root(store.as_ref(), thread_node) else {
            continue;
        };
        if let Some(ref expected_ch) = task_plugin_ch {
            let root_ch = resolve_node_channel(&root, &registered, &user_channels);
            if root_ch.as_deref() != Some(expected_ch.as_str()) {
                continue;
            }
        }
        return Some(root);
    }
    None
}

fn parse_escalation_human(raw: &str, multi_user: bool) -> Option<String> {
    let low = raw.trim().to_ascii_lowercase();
    is_human_principal(&low)
        .then(|| WaitTarget::parse(&low).ok())
        .flatten()
        .filter(|t| t.kind() == WaitTargetKind::Human)
        .map(|t| t.as_target_string())
        .filter(|s| !multi_user || s != DEFAULT_HUMAN_PRINCIPAL)
}

fn node_human_principal(node: &Node, multi_user: bool) -> Option<String> {
    if let Some(h) = parse_escalation_human(&node.owner, multi_user) {
        return Some(h);
    }
    for key in ["initiating_principal", "initiator", "author", "assigned_to", "to"] {
        if let Some(raw) = node.body.get(key).and_then(Value::as_str) {
            if let Some(h) = parse_escalation_human(raw, multi_user) {
                return Some(h);
            }
        }
        if let Some(arr) = node.body.get(key).and_then(Value::as_array) {
            for raw in arr.iter().filter_map(Value::as_str) {
                if let Some(h) = parse_escalation_human(raw, multi_user) {
                    return Some(h);
                }
            }
        }
    }
    None
}

fn resolve_escalation_human_target(
    store: &Arc<dyn StoreBackend>,
    trigger_node: &Node,
    root_node: &Node,
    cfg_path: Option<&std::path::Path>,
) -> String {
    let multi_user = is_multi_user_config_path(cfg_path) || is_multi_user_store(store.as_ref());
    if let Some(h) = node_human_principal(trigger_node, multi_user)
        .or_else(|| node_human_principal(root_node, multi_user))
    {
        return h;
    }
    for n in [trigger_node, root_node] {
        for e in store
            .edge_list_kind(Some(&n.id), None, Some(crate::edges::EDGE_KIND_ASSIGNED_TO))
            .unwrap_or_default()
        {
            if let Some(h) = parse_escalation_human(&e.dst, multi_user) {
                return h;
            }
        }
        for key in ["origin_message_id", "origin_thread_id"] {
            if let Some(id) = n.body.get(key).and_then(Value::as_str).and_then(normalize_node_ref) {
                if let Some(orig) = store.node_get(&id).ok().flatten().filter(|x| !x.deleted) {
                    if let Some(h) = node_human_principal(&orig, multi_user) {
                        return h;
                    }
                }
            }
        }
        for e in store
            .edge_list_kind(Some(&n.id), None, Some(crate::edges::EDGE_KIND_DERIVED_FROM))
            .unwrap_or_default()
        {
            if let Some(id) = normalize_node_ref(&e.dst) {
                if let Some(orig) = store.node_get(&id).ok().flatten().filter(|x| !x.deleted) {
                    if let Some(h) = node_human_principal(&orig, multi_user) {
                        return h;
                    }
                }
            }
        }
    }
    if multi_user {
        crate::waiting::MULTI_USER_FALLBACK_WAIT_TARGET.to_string()
    } else {
        DEFAULT_HUMAN_PRINCIPAL.to_string()
    }
}

fn surface_conversational_turn_error(
    store: &Arc<dyn StoreBackend>,
    caller: &Caller,
    role: Option<&str>,
    cfg_path: Option<&std::path::Path>,
    trigger_ids: &[String],
    summary: &str,
) {
    let Some((trigger_node, root_node)) = trigger_ids.iter().find_map(|tid| {
        let tn = store.node_get(tid).ok().flatten().filter(|n| !n.deleted)?;
        let root = resolve_error_reply_root(store, &tn)?;
        Some((tn, root))
    }) else {
        return;
    };
    let trigger_id = trigger_node.id.as_str();
    let trigger_ts = trigger_node.updated_at;
    let root_id = root_node.id.clone();
    let isolated_branch = is_isolated_branch_node(&root_node);
    let side_question = is_side_question_branch(&root_node);
    let me = caller.principal.as_str();
    let mut reply_targets = vec![Handle::Node(root_id.clone()).as_str()];
    if trigger_id != root_id {
        reply_targets.push(Handle::Node(trigger_id.to_string()).as_str());
    }
    let already_replied = reply_targets.iter().any(|dst| {
        store
            .edge_list(None, Some(dst))
            .unwrap_or_default()
            .into_iter()
            .any(|e| {
                store.node_get(&e.src).ok().flatten().is_some_and(|n| {
                    !n.deleted
                        && n.id != trigger_id
                        && n.owner == me
                        && (n.updated_at >= trigger_ts
                            || ((n.body["error"].as_bool() == Some(true)
                                || n.body["body"].as_str().is_some_and(|b| b.starts_with("⚠️ **@")))
                                && store.now_ms().saturating_sub(n.updated_at) < 30_000))
                })
            })
    });
    if already_replied {
        return;
    }
    let bare_me = strip_agent_prefix(me);
    let body = format!("⚠️ **@{bare_me}** could not respond ({summary})");
    let (to, waiting_on) = if isolated_branch {
        (Vec::new(), Vec::new())
    } else {
        let target = resolve_escalation_human_target(store, &trigger_node, &root_node, cfg_path);
        let waits = if side_question { Vec::new() } else { vec![target.clone()] };
        (vec![target], waits)
    };
    if reply_in_store(
        store.as_ref(),
        caller,
        ReplyReq {
            body,
            thread_id: Some(root_id.clone()),
            node_id: Some(root_id),
            to,
            waiting_on,
            ..Default::default()
        },
    )
    .is_ok()
    {
        let _ =
            store.edge_delete_kind(caller, trigger_id, &Handle::Agent(bare_me.into()), "mentions");
        let _ = store.edge_delete_kind(caller, trigger_id, &Handle::Agent(bare_me.into()), "to");
        if let Some(r) = opt_trimmed(role) {
            let _ = store.edge_delete_kind(caller, trigger_id, &Handle::Role(r), "to");
        }
    }
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use crate::actors::{actor_upsert, ActorUpsertReq};
    use impromptu_core::state::{
        CommitResult, NodePutReq, StoreBackend, StoreRead, StoreReadResult, StoreSubscription,
        TableSchema,
    };
    use impromptu_store::MemoryBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn meta_pid_is_superseded_and_actor_get_failure_semantics() {
        let self_pid = 42_000u64;
        assert!(meta_pid_is_superseded(&json!({ "pid": 99_999 }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": self_pid }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({}), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": null }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": 0 }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": -5 }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": 12.5 }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": "99999" }), self_pid));
        assert!(!meta_pid_is_superseded(&json!({ "pid": true }), self_pid));

        struct FailingReadBackend;
        impl StoreBackend for FailingReadBackend {
            fn read(&self, _: StoreRead) -> Result<StoreReadResult, String> {
                Err("injected store read error".into())
            }
            fn commit(
                &self,
                _: &[Precondition],
                _: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                Err(CommitError::Backend("injected".into()))
            }
            fn subscribe(&self, _: &[Handle]) -> StoreSubscription {
                MemoryBackend::new().subscribe(&[])
            }
            fn subscribe_all(&self) -> StoreSubscription {
                MemoryBackend::new().subscribe_all()
            }
            fn ensure_table(&self, _: &TableSchema) -> Result<(), String> {
                Ok(())
            }
        }
        let broken = Store::from_backend(Arc::new(FailingReadBackend));
        assert!(
            !is_actor_superseded_by_pid(&crate::test_store_host::wrap_test_store(broken.clone()), "pm-err"),
            "actor_get failure must be treated as NOT superseded"
        );
    }

    #[test]
    fn mark_actor_offline_if_owned_aborts_when_successor_replaces_pid_mid_cas() {
        let self_pid = u64::from(std::process::id());
        let successor_pid = self_pid.saturating_add(77_777);

        struct RaceOnceBackend {
            inner: Arc<dyn StoreBackend>,
            injected: AtomicBool,
            successor_pid: u64,
        }
        impl StoreBackend for RaceOnceBackend {
            fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
                self.inner.read(q)
            }
            fn commit(
                &self,
                pre: &[Precondition],
                ops: &[CommitOp],
            ) -> Result<CommitResult, CommitError> {
                if !self.injected.swap(true, Ordering::AcqRel) {
                    // Simulate a concurrent successor process stamping its PID before our CAS lands.
                    let inner_store = Store::from_backend(Arc::clone(&self.inner));
                    actor_patch_meta(
                        &inner_store,
                        &Caller::new("pm-race"),
                        "pm-race",
                        [
                            ("pid".into(), Some(json!(self.successor_pid))),
                            ("active_turn".into(), Some(json!(true))),
                        ],
                        None,
                    )
                    .expect("successor pid update");
                }
                self.inner.commit(pre, ops)
            }
            fn subscribe(&self, h: &[Handle]) -> StoreSubscription {
                self.inner.subscribe(h)
            }
            fn subscribe_all(&self) -> StoreSubscription {
                self.inner.subscribe_all()
            }
            fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
                self.inner.ensure_table(spec)
            }
        }

        let inner: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let setup_store = Store::from_backend(Arc::clone(&inner));
        crate::edges::configure_swarm_store(&setup_store);
        actor_upsert(
            &setup_store,
            &Caller::new("pm-race"),
            ActorUpsertReq {
                id: Some("pm-race".into()),
                meta: Some(json!({ "pid": self_pid, "active_turn": true })),
                ..Default::default()
            },
        )
        .unwrap();
        let task_id = setup_store
            .node_put(
                &Caller::new("pm-race"),
                NodePutReq {
                    id: Some("task:t-race".into()),
                    tags: vec!["status:in_progress".into()],
                    body: json!({ "title": "race task" }),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
        set_working_on(&setup_store, &Caller::new("pm-race"), Some(&task_id)).unwrap();

        let racing_store = Store::from_backend(Arc::new(RaceOnceBackend {
            inner,
            injected: AtomicBool::new(false),
            successor_pid,
        }));
        mark_actor_offline_if_owned(&crate::test_store_host::wrap_test_store(racing_store.clone()), "pm-race");

        let after = actor_get(&setup_store, "pm-race").unwrap().unwrap();
        assert!(!after.offline, "CAS retry must abort offline write after concurrent PID takeover");
        assert_eq!(after.meta["pid"], json!(successor_pid));
        assert_eq!(after.meta["active_turn"], json!(true));
        assert_eq!(after.working_on.as_deref(), Some("task:t-race"));
    }
}

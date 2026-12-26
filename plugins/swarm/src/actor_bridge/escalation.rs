//! Store error escalation (`turn.error` / `turn.done`) and fatal worker exit relay.

use crate::activity::{extract_explicit_trigger_refs, normalize_node_ref};
use crate::actors::{actor_get, actor_patch_meta, agent_list, set_working_on, strip_agent_prefix};
use crate::conversation::{
    is_isolated_branch_node, is_side_question_branch, is_valid_thread_parent, reply_in_store,
    walk_to_thread_root, ReplyReq,
};
use crate::edges::{
    list_registered_plugin_channels, list_registered_user_channels,
    resolve_about_tag_plugin_channel, resolve_node_channel,
};
use crate::process::opt_trimmed;
use crate::store_util::has_tag;
use crate::task_dispatch::TAG_TASK;
use crate::waiting::{is_multi_user_config_path, is_multi_user_store, WaitTarget, WaitTargetKind};
use impromptu_core::{lock_or_recover, Context, Output};
use impromptu_turn::ContextTurnExt;
use impromptu_store::{is_human_principal, Caller, Handle, Node, Store, DEFAULT_HUMAN_PRINCIPAL};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

type ActiveTriggerSlot = Arc<Mutex<Option<(u64, Vec<String>)>>>;

/// Relay handle reporting fatal worker exits to its supervisor / lead target in `Store`.
#[derive(Clone)]
pub struct ErrorRelay {
    store: Store,
    caller: Caller,
    role: Option<String>,
    target: String,
    pause: Option<crate::checkpoint::PauseCheckpointHandle>,
}

impl ErrorRelay {
    pub fn notify_fatal_exit(&self, err: &str) {
        if self.pause.as_ref().is_some_and(|h| h.is_clean_pause_exit()) {
            return;
        }
        let prev_working_on = actor_get(&self.store, &self.caller.principal)
            .ok()
            .flatten()
            .and_then(|a| a.working_on);
        let _ = set_working_on(&self.store, &self.caller, None);
        let _ = crate::activity::record_turn_end(&self.store, &self.caller.principal, None);
        emit_worker_err(
            &self.store,
            &self.caller,
            WorkerErr {
                role: self.role.as_deref(),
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
    store: Option<&Store>,
    principal: Option<&str>,
    role: Option<&str>,
    error_target: Option<&str>,
) -> Option<ErrorRelay> {
    let (Some(st), Some(p)) = (store, principal) else {
        return None;
    };
    let target = opt_trimmed(error_target).filter(|t| t != p);
    let caller = Caller::new(p);
    let role_owned = role.map(str::to_string);
    let active_trigger: ActiveTriggerSlot = Arc::new(Mutex::new(None));
    let escalated_turn: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));

    let (trig_s, esc_s, st_s, p_s) = (
        Arc::clone(&active_trigger),
        Arc::clone(&escalated_turn),
        st.clone(),
        p.to_string(),
    );
    ctx.on("store:error_escalation_turn_start", ["turn.start"], move |inp, _| {
        let (trig_slot, esc_slot, st_c, p_c) =
            (Arc::clone(&trig_s), Arc::clone(&esc_s), st_s.clone(), p_s.clone());
        async move {
            let turn = inp.event.payload["turn"].as_u64().unwrap_or(0);
            let ids = resolve_turn_trigger_node_ids(&inp.event.payload);
            *lock_or_recover(&trig_slot) = (!ids.is_empty()).then_some((turn, ids));
            *lock_or_recover(&esc_slot) = None;
            let _ = tokio::task::spawn_blocking(move || set_last_turn_error(&st_c, &p_c, None)).await;
            Ok(Output::default())
        }
    });

    let cfg_path = impromptu_core::config::config_path(&ctx.trusted());
    let (st_d, caller_d, role_d, target_d, cfg_d, trig_d, esc_d) = (
        st.clone(),
        caller.clone(),
        role_owned.clone(),
        target.clone(),
        cfg_path,
        Arc::clone(&active_trigger),
        Arc::clone(&escalated_turn),
    );
    ctx.on("store:error_escalation", ["turn.error", "turn.done"], move |inp, _| {
        let (st_c, caller_c, role_c, target_c, cfg_c, trig_slot, esc_slot) = (
            st_d.clone(),
            caller_d.clone(),
            role_d.clone(),
            target_d.clone(),
            cfg_d.clone(),
            Arc::clone(&trig_d),
            Arc::clone(&esc_d),
        );
        async move {
            if inp.ctx.as_ref().is_some_and(|c| c.trusted().contains_key("spawn_id")) {
                return Ok(Output::default());
            }
            let is_err_ev = inp.event.kind == "turn.error";
            let st_s = inp.event.payload["status"]
                .as_str()
                .unwrap_or(if is_err_ev { "error" } else { "" });
            let ft = inp.event.payload["error"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| inp.event.payload["final_text"].as_str())
                .unwrap_or("");
            let turn = inp.event.payload["turn"].as_u64().unwrap_or(0);
            let steps = inp.event.payload["steps"].as_u64().unwrap_or(0) as u32;
            let is_err =
                is_err_ev || matches!(st_s, "model_error" | "aborted" | "error" | "denied");
            let is_pausing = inp
                .ctx()
                .and_then(|c| c.extensions.get::<crate::checkpoint::PauseCheckpointHandle>())
                .is_some_and(|h| h.is_pausing());
            let parked_no_wake = is_err_ev
                && ft.trim_start().starts_with("[turn parked with no active wake source:");
            let is_shutdown_interrupt = !parked_no_wake
                && (is_pausing
                    || inp.ctx().is_some_and(|c| {
                        c.cancel.is_cancelled() || c.shutting_down || c.turn_state().shutting_down
                    }));

            if is_err && is_shutdown_interrupt {
                {
                    let mut g = lock_or_recover(&trig_slot);
                    if g.as_ref().is_some_and(|(t, _)| *t == turn) {
                        g.take();
                    }
                }
                let p_c = caller_c.principal.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _ = crate::activity::clear_interrupted_turn(&st_c, &p_c);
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
                    Some((t, ids)) if t == turn => ids,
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
                    let _ = crate::activity::record_turn_end(&st_c, &caller_c.principal, None);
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
                    if g.as_ref().is_some_and(|(t, _)| *t == turn) {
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
    target.map(|t| ErrorRelay { store: st.clone(), caller, role: role_owned, target: t, pause })
}

struct WorkerErr<'a> {
    role: Option<&'a str>,
    target: &'a str,
    status: &'a str,
    detail: &'a str,
    turn: Option<(u64, u32)>,
    hint_node_id: Option<&'a str>,
}

fn emit_worker_err(st: &Store, caller: &Caller, err: WorkerErr<'_>) {
    let WorkerErr { role, target: sp, status, detail, turn, hint_node_id } = err;
    let me = caller.principal.as_str();
    let short_me = strip_agent_prefix(me);
    let me_actor = actor_get(st, me).ok().flatten();
    let routed_pm = if crate::task_shepherd::is_lead_target_sync(st, sp) {
        crate::task_shepherd::resolve_active_pm_for_actor_sync(st, me, me_actor.as_ref(), hint_node_id)
    } else {
        None
    };
    let r = if sp.contains(':') { sp.to_string() } else { format!("role:{sp}") };
    let targets: Vec<String> = if let Some((ref shepherd, _)) = routed_pm {
        vec![shepherd.pm_id.clone()]
    } else if actor_get(st, sp)
        .ok()
        .flatten()
        .is_some_and(|a| a.short_id() != short_me)
    {
        vec![sp.to_string()]
    } else {
        let act: Vec<String> = agent_list(st, Some(&r), None)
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

fn set_last_turn_error(store: &Store, principal: &str, err: Option<Value>) {
    let clean = strip_agent_prefix(principal);
    if clean.is_empty() {
        return;
    }
    if err.is_none()
        && actor_get(store, clean)
            .ok()
            .flatten()
            .is_none_or(|a| a.meta.get("last_turn_error").is_none())
    {
        return;
    }
    let _ = actor_patch_meta(
        store,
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

fn resolve_error_reply_root(store: &Store, trigger_node: &Node) -> Option<Node> {
    if is_valid_thread_parent(trigger_node) {
        return walk_to_thread_root(store, trigger_node.clone());
    }
    if !has_tag(&trigger_node.tags, TAG_TASK) {
        return None;
    }

    // Internal/task-scoped wakes fail closed on channel-list errors, prefer any detached
    // `<plugin>_thread_id` anchored in that plugin's registered channel, and fall back to
    // `thread_id` only if it stays within the task's plugin channel.
    let registered = list_registered_plugin_channels(store).ok()?;
    let user_channels = list_registered_user_channels(store).ok()?;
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
            let Some(root) = walk_to_thread_root(store, thread_node) else {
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
        let Some(root) = walk_to_thread_root(store, thread_node) else {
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
    store: &Store,
    trigger_node: &Node,
    root_node: &Node,
    cfg_path: Option<&std::path::Path>,
) -> String {
    let multi_user = is_multi_user_config_path(cfg_path) || is_multi_user_store(store);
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
    store: &Store,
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
        store,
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

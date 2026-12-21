//! Store error escalation (`turn.error` / `turn.done`) and fatal worker exit relay.

use crate::actors::{actor_get, actor_patch_meta, agent_list, set_working_on, strip_agent_prefix};
use crate::conversation::{reply_in_store, ReplyReq};
use crate::process::opt_trimmed;
use crate::store_util::has_tag;
use impromptu_core::{lock_or_recover, Context, Output};
use impromptu_turn::ContextTurnExt;
use impromptu_store::{Caller, Handle, Store, DEFAULT_HUMAN_PRINCIPAL};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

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
        let _ = set_working_on(&self.store, &self.caller, None);
        let _ = crate::activity::record_turn_end(&self.store, &self.caller.principal, None);
        emit_worker_err(
            &self.store,
            &self.caller,
            self.role.as_deref(),
            &self.target,
            "fatal_exit",
            err,
            None,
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
    let active_trigger: Arc<Mutex<Option<(u64, String)>>> = Arc::new(Mutex::new(None));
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
            *lock_or_recover(&trig_slot) =
                extract_store_trigger_node_id(&inp.event.payload).map(|id| (turn, id));
            *lock_or_recover(&esc_slot) = None;
            let _ = tokio::task::spawn_blocking(move || set_last_turn_error(&st_c, &p_c, None)).await;
            Ok(Output::default())
        }
    });

    let (st_d, caller_d, role_d, target_d, trig_d, esc_d) = (
        st.clone(),
        caller.clone(),
        role_owned.clone(),
        target.clone(),
        Arc::clone(&active_trigger),
        Arc::clone(&escalated_turn),
    );
    ctx.on("store:error_escalation", ["turn.error", "turn.done"], move |inp, _| {
        let (st_c, caller_c, role_c, target_c, trig_slot, esc_slot) = (
            st_d.clone(),
            caller_d.clone(),
            role_d.clone(),
            target_d.clone(),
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

            if is_err {
                {
                    let mut g = lock_or_recover(&esc_slot);
                    if *g == Some(turn) {
                        return Ok(Output::default());
                    }
                    *g = Some(turn);
                }
                let trig_nid = match lock_or_recover(&trig_slot).take() {
                    Some((t, id)) if t == turn => Some(id),
                    _ => None,
                };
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
                                role_c.as_deref(),
                                tgt,
                                &st_o,
                                &ft_o,
                                Some((turn, steps)),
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
                    if let Some(ref tid) = trig_nid {
                        surface_conversational_turn_error(
                            &st_c,
                            &caller_c,
                            role_c.as_deref(),
                            tid,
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

fn emit_worker_err(
    st: &Store,
    caller: &Caller,
    role: Option<&str>,
    sp: &str,
    status: &str,
    detail: &str,
    turn: Option<(u64, u32)>,
) {
    let me = caller.principal.as_str();
    let short_me = strip_agent_prefix(me);
    let r = if sp.contains(':') { sp.to_string() } else { format!("role:{sp}") };
    let targets: Vec<String> = if actor_get(st, sp)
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

fn surface_conversational_turn_error(
    store: &Store,
    caller: &Caller,
    role: Option<&str>,
    trigger_id: &str,
    summary: &str,
) {
    let Some(trigger_node) = store.node_get(trigger_id).ok().flatten().filter(|n| !n.deleted) else {
        return;
    };
    let trigger_ts = trigger_node.updated_at;
    let mut cur = trigger_node;
    let mut seen = HashSet::from([cur.id.clone()]);
    for _ in 0..8 {
        let next_id = opt_trimmed(cur.body["reply_to"].as_str())
            .or_else(|| opt_trimmed(cur.body["node_id"].as_str()))
            .or_else(|| {
                store.edge_list(Some(&cur.id), None).ok().and_then(|es| {
                    es.into_iter().find_map(|e| match Handle::parse(&e.dst) {
                        Ok(Handle::Node(id)) => Some(id),
                        _ => None,
                    })
                })
            });
        let Some(nid) = next_id.filter(|id| !seen.contains(id)) else {
            break;
        };
        let Some(parent) = store.node_get(&nid).ok().flatten().filter(|n| !n.deleted) else {
            break;
        };
        seen.insert(parent.id.clone());
        cur = parent;
    }
    if !has_tag(&cur.tags, "post") && !has_tag(&cur.tags, "message") {
        return;
    }
    let root_id = cur.id;
    let me = caller.principal.as_str();
    let already_replied = store
        .edge_list(None, Some(&root_id))
        .unwrap_or_default()
        .into_iter()
        .any(|e| {
            store.node_get(&e.src).ok().flatten().is_some_and(|n| {
                !n.deleted
                    && n.owner == me
                    && (n.updated_at >= trigger_ts
                        || ((n.body["error"].as_bool() == Some(true)
                            || n.body["body"].as_str().is_some_and(|b| b.starts_with("⚠️ **@")))
                            && store.now_ms().saturating_sub(n.updated_at) < 30_000))
            })
        });
    if already_replied {
        return;
    }
    let bare_me = strip_agent_prefix(me);
    let body = format!("⚠️ **@{bare_me}** could not respond ({summary})");
    if reply_in_store(
        store,
        caller,
        ReplyReq {
            body,
            thread_id: None,
            node_id: Some(root_id),
            to: vec![DEFAULT_HUMAN_PRINCIPAL.into()],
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

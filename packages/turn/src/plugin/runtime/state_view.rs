use impromptu_core::plugin::DeltaCursor;
use super::super::{EventParams, StateMeta, StateView};
use crate::{lock_or_recover, Message, TurnState as State};
use serde_json::{json, Value};
use std::collections::hash_map::DefaultHasher;
use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

fn hash_msg(m: &Message) -> u64 {
    let mut h = DefaultHasher::new();
    m.role.hash(&mut h);
    m.content.hash(&mut h);
    m.thought.hash(&mut h);
    m.calls.len().hash(&mut h);
    m.results.len().hash(&mut h);
    h.finish()
}

fn msg_approx_bytes(m: &Message) -> usize {
    // Unsigned `thought` text is a local reasoning trace rather than replayed prompt input;
    // providers that replay thinking blocks attach a message-level `signature`.
    let thought_bytes = if m.signature.is_some() { m.thought.len() } else { 0 };
    m.content.len()
        + thought_bytes
        + m.calls.iter().map(|c| c.name.len() + c.args.to_string().len() + 32).sum::<usize>()
        + m.results
            .iter()
            .map(|r| {
                r.name.len()
                    + r.output.as_ref().map_or_else(|e| e.len(), String::len)
                    + 32
            })
            .sum::<usize>()
}

/// Public incremental cursor handle for [`build_callback_event_params`] (`StateView::Delta`).
#[derive(Debug, Default)]
pub struct StateDeltaCursor(Mutex<DeltaCursor>);

/// Builds an [`EventParams`] payload for the given [`StateView`], advancing `cursor` for [`StateView::Delta`].
pub fn build_callback_event_params(
    plugin_name: &str,
    view: StateView,
    kind: &str,
    turn: u64,
    payload: &Value,
    state: &State,
    cursor: Option<&StateDeltaCursor>,
) -> EventParams {
    build_event_params(plugin_name, view, kind, turn, payload, state, cursor.map(|c| &c.0))
}

pub(crate) fn compute_state_meta(state: &State, payload: &Value) -> StateMeta {
    let msg_bytes: usize = state.messages.iter().map(msg_approx_bytes).sum();
    let has_system_msg = state.messages.first().is_some_and(|m| m.role == "system");
    let sys_bytes = if has_system_msg { 0 } else { state.system_prompt.len() };
    let approx_bytes = sys_bytes + msg_bytes;
    let est_tokens = approx_bytes.div_ceil(4) + state.tool_specs.len() * 60;
    let model = state
        .plugin_state
        .get("model_hint")
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .map(str::to_string);
    StateMeta {
        turns: state.turns,
        step: payload.get("step").and_then(Value::as_u64).unwrap_or(0),
        message_count: state.messages.len(),
        est_tokens,
        approx_bytes,
        model,
        shutting_down: state.shutting_down,
    }
}

fn own_plugin_state(plugin_name: &str, state: &State, include_model_hint: bool) -> BTreeMap<String, Value> {
    let prefix = format!("{plugin_name}.");
    state
        .plugin_state
        .iter()
        .filter(|(k, _)| {
            *k == plugin_name
                || k.starts_with(&prefix)
                || (include_model_hint && (*k == "model_hint" || *k == "models.active"))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn build_delta_event_params(
    kind: &str,
    turn: u64,
    payload: &Value,
    state: &State,
    cursor: Option<&Mutex<DeltaCursor>>,
) -> EventParams {
    let meta = compute_state_meta(state, payload);
    let sys_hash = hash_str(&state.system_prompt);
    let msgs = &*state.messages;
    let cur_ptr = msgs.as_ptr() as usize;
    let cur_len = msgs.len();
    let tool_names: Vec<&str> = state
        .tool_specs
        .iter()
        .filter_map(|v| {
            v.get("name")
                .or_else(|| v.get("function").and_then(|f| f.get("name")))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .collect();
    let tools_hash = (!tool_names.is_empty()).then(|| hash_str(&tool_names.join("\0")));
    let (from_idx, reset, sys_changed, tools_changed, ps_delta) =
        if let Some(c_mtx) = cursor {
            let mut cur = lock_or_recover(c_mtx);
            let first_call = cur.last_sys_hash.is_none();
            let prefix_ok = cur_len == 0
                || (cur_len >= cur.last_len
                    && (cur.last_len == 0
                        || (hash_msg(&msgs[0]) == cur.last_first_hash
                            && hash_msg(&msgs[cur.last_len - 1]) == cur.last_tail_hash)));
            let unchanged_arc = !first_call
                && cur.last_arc_ptr == cur_ptr
                && cur.last_len == cur_len
                && prefix_ok;
            let append_only =
                !first_call && !unchanged_arc && cur_len >= cur.last_len && prefix_ok;
            let (from, rst) = if first_call {
                (0, true)
            } else if unchanged_arc {
                (cur_len, false)
            } else if append_only {
                (cur.last_len, false)
            } else {
                (0, true)
            };
            let sc = cur.last_sys_hash != Some(sys_hash);
            let tc = cur.last_tools_hash != tools_hash;
            let mut ps_out = BTreeMap::new();
            for (k, v) in &state.plugin_state {
                let vh = hash_str(&v.to_string());
                if cur.last_ps_hashes.get(k) != Some(&vh) {
                    cur.last_ps_hashes.insert(k.clone(), vh);
                    ps_out.insert(k.clone(), v.clone());
                }
            }
            cur.last_arc_ptr = cur_ptr;
            cur.last_len = cur_len;
            cur.last_first_hash = msgs.first().map(hash_msg).unwrap_or(0);
            cur.last_tail_hash = msgs.last().map(hash_msg).unwrap_or(0);
            cur.last_sys_hash = Some(sys_hash);
            cur.last_tools_hash = tools_hash;
            (from, rst, sc, tc, ps_out)
        } else {
            (0, true, true, tools_hash.is_some(), state.plugin_state.clone())
        };
    let delta_msgs = &msgs[from_idx..];
    let mut obj = serde_json::Map::new();
    obj.insert("turns".into(), json!(state.turns));
    obj.insert("shutting_down".into(), json!(state.shutting_down));
    obj.insert("plugin_state".into(), json!(ps_delta));
    obj.insert("messages".into(), json!(delta_msgs));
    obj.insert(
        "__delta".into(),
        json!({
            "reset": reset,
            "from_index": from_idx,
            "total_len": cur_len,
        }),
    );
    if sys_changed {
        obj.insert("system_prompt".into(), json!(state.system_prompt));
    }
    if tools_changed {
        obj.insert("tool_names".into(), json!(tool_names));
    }
    EventParams {
        kind: kind.to_string(),
        turn,
        payload: payload.clone(),
        state: Some(Value::Object(obj)),
        state_meta: Some(meta),
    }
}

pub(crate) fn build_event_params(
    plugin_name: &str,
    view: StateView,
    kind: &str,
    turn: u64,
    payload: &Value,
    state: &State,
    cursor: Option<&Mutex<DeltaCursor>>,
) -> EventParams {
    match view {
        StateView::None => EventParams {
            kind: kind.to_string(),
            turn,
            payload: payload.clone(),
            state: None,
            state_meta: None,
        },
        StateView::Meta => {
            let meta = compute_state_meta(state, payload);
            let ps = own_plugin_state(plugin_name, state, true);
            let st_val = json!({
                "turns": state.turns,
                "shutting_down": state.shutting_down,
                "plugin_state": ps,
            });
            EventParams {
                kind: kind.to_string(),
                turn,
                payload: payload.clone(),
                state: Some(st_val),
                state_meta: Some(meta),
            }
        }
        StateView::Own => {
            let ps = own_plugin_state(plugin_name, state, kind == "app.start");
            let mut obj = serde_json::Map::new();
            obj.insert("turns".into(), json!(state.turns));
            obj.insert("shutting_down".into(), json!(state.shutting_down));
            obj.insert("plugin_state".into(), json!(ps));
            if kind == "app.start" && !state.system_prompt.is_empty() {
                obj.insert("system_prompt".into(), json!(state.system_prompt));
            }
            EventParams {
                kind: kind.to_string(),
                turn,
                payload: payload.clone(),
                state: Some(Value::Object(obj)),
                state_meta: None,
            }
        }
        StateView::Delta => build_delta_event_params(kind, turn, payload, state, cursor),
        StateView::Full => {
            let meta = compute_state_meta(state, payload);
            EventParams {
                kind: kind.to_string(),
                turn,
                payload: payload.clone(),
                state: serde_json::to_value(state).ok(),
                state_meta: Some(meta),
            }
        }
    }
}

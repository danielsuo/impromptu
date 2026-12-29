use super::EventHandleResult;
use crate::{Event, Output, StatePatch};
use impromptu_core::plugin::{Capability, CapabilitySet, EmitMsg, PluginSpec};
use serde_json::Value;

pub(crate) fn validate_emit_allowed(
    allowed: &CapabilitySet,
    emit_allow: &[String],
    msg: EmitMsg,
) -> Result<Event, String> {
    if !allowed.allows(Capability::EventsEmit) {
        return Err("capability 'events.emit' is not granted".into());
    }
    let ev = msg.into_event()?;
    if !emit_allow.is_empty()
        && !emit_allow.iter().any(|k| {
            k == "*"
                || k == &ev.kind
                || (k.ends_with(".*") && ev.kind.starts_with(&k[..k.len() - 1]))
        })
    {
        return Err(format!("emit event kind '{}' is not in emit_allow", ev.kind));
    }
    Ok(ev)
}

pub(crate) fn is_own_state_key(plugin_name: &str, key: &str) -> bool {
    key == plugin_name || key.strip_prefix(plugin_name).is_some_and(|rest| rest.starts_with('.'))
}

fn is_store_graph_query_key(key: &str) -> bool {
    key.starts_with("node:")
        || key == "nodes"
        || key.starts_with("nodes?")
        || key == "edges"
        || key.starts_with("edges?")
        || key == "events"
        || key.starts_with("events?")
}

pub(crate) fn validate_state_keys_scoped<'a>(
    plugin_name: &str,
    store_scope: bool,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<(), String> {
    for key in keys {
        let store_shared = store_scope
            && !is_store_graph_query_key(key)
            && !key.starts_with("state:")
            && key.strip_prefix("swarm.").is_some_and(|rest| !rest.is_empty());
        if !is_own_state_key(plugin_name, key) && !store_shared {
            return Err(format!(
                "plugin '{plugin_name}' attempted to patch foreign plugin_state key '{key}'"
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_state_keys_for_spec<'a, T>(
    spec: &PluginSpec<T>,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<(), String> {
    let store_scope = spec.is_store_scope();
    for key in keys {
        let store_shared = store_scope
            && !is_store_graph_query_key(key)
            && !key.starts_with("state:")
            && key.strip_prefix("swarm.").is_some_and(|rest| !rest.is_empty());
        let group_declared =
            !is_store_graph_query_key(key) && spec.allows_group_state_key(key, true);
        if !is_own_state_key(&spec.name, key) && !store_shared && !group_declared {
            return Err(format!(
                "plugin '{}' attempted to patch foreign plugin_state key '{key}'",
                spec.name
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_state_keys<'a>(
    plugin_name: &str,
    keys: impl IntoIterator<Item = &'a String>,
) -> Result<(), String> {
    validate_state_keys_scoped(plugin_name, false, keys)
}

pub(crate) fn validate_patch_namespace(
    plugin_name: &str,
    patch: &StatePatch,
) -> Result<(), String> {
    validate_state_keys(plugin_name, patch.plugin_state_patch.keys())
}

pub(crate) fn apply_callback_result_scoped(
    plugin_name: &str,
    store_scope: bool,
    allowed: &CapabilitySet,
    emit_allow: &[String],
    prev_plugin_state: Option<&std::collections::BTreeMap<String, Value>>,
    res: EventHandleResult,
    spec_opt: Option<&PluginSpec>,
) -> Result<Output, String> {
    use crate::OutputTurnExt;
    let mut out = Output::default().with_retry(res.retry).with_compact(res.compact);
    if let Some(decision) = res.decision {
        out = out.with_decision(decision);
    }
    if let Some(mut next) = res.next {
        for (k, v) in &next.plugin_state {
            if !is_own_state_key(plugin_name, k)
                && prev_plugin_state.and_then(|p| p.get(k)) != Some(v)
            {
                return Err(format!(
                    "plugin '{plugin_name}' cannot write foreign state key '{k}'"
                ));
            }
        }
        if let Some(prev) = prev_plugin_state {
            for (k, v) in prev {
                if !is_own_state_key(plugin_name, k) && !next.plugin_state.contains_key(k) {
                    next.plugin_state.insert(k.clone(), v.clone());
                }
            }
        }
        out = out.with_next(next);
    }
    if let Some(patch) = res.patch {
        validate_patch_namespace(plugin_name, &patch)?;
        if !patch.plugin_state_patch.is_empty()
            || patch.tainted.is_some()
            || patch.append_system.is_some()
            || patch.prepend_system.is_some()
            || patch.allow_tools.is_some()
            || patch.deny_tools.is_some()
            || patch.replace_messages.is_some()
            || !patch.append_messages.is_empty()
        {
            out = out.with_patch(patch);
        }
    }
    if let Some(state_val) = res.state {
        let k = plugin_name.to_string();
        out = out.with_directive(crate::TurnDirective {
            mutations: vec![crate::TurnMutation::StatePatch(
                std::collections::BTreeMap::from([(k.clone(), Some(state_val.clone()))]),
            )],
            ..Default::default()
        });
        out.state_patch.insert(k, Some(state_val));
    }
    if !res.state_patch.is_empty() {
        match spec_opt {
            Some(sp) => validate_state_keys_for_spec(sp, res.state_patch.keys())?,
            None => validate_state_keys_scoped(plugin_name, store_scope, res.state_patch.keys())?,
        }
        out = out.with_directive(crate::TurnDirective {
            mutations: vec![crate::TurnMutation::StatePatch(res.state_patch.clone())],
            ..Default::default()
        });
        out.state_patch.extend(res.state_patch);
    }
    for em in res.emit {
        if !store_scope && em.kind == "store.commit.apply" {
            return Err(format!(
                "plugin '{plugin_name}' cannot emit store-only event 'store.commit.apply'"
            ));
        }
        out.emit
            .push(validate_emit_allowed(allowed, emit_allow, em)?);
    }
    Ok(out)
}


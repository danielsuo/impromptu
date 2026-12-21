pub use impromptu_core::plugin::supervisor::{
    is_own_state_key, validate_state_keys_for_spec, validate_state_keys_scoped,
};

pub use impromptu_core::plugin::supervisor::validate_emit_allowed;

use super::EventHandleResult;
use crate::{Output, StatePatch};
use impromptu_core::plugin::{CapabilitySet, PluginSpec};
use serde_json::Value;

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


use super::types::{
    ConfigInspection, ConfigKeyProvenance, ConfigLayer, ConfigLayerInput, ConfigOverrideEntry,
    MethodInspectEntry, RpcDryRunResult, ToolDryRunResult, ToolInspectEntry,
};
use impromptu_host::config::redact_json;
use impromptu_host::rpc::{validate_json_schema, validate_method_name, Request};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

fn flatten_leaves(prefix: &str, val: &Value, out: &mut BTreeMap<String, Value>) {
    match val {
        Value::Object(map) if !map.is_empty() => {
            for (k, v) in map {
                let next = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten_leaves(&next, v, out);
            }
        }
        _ => {
            if !prefix.is_empty() {
                out.insert(prefix.to_string(), val.clone());
            }
        }
    }
}

fn deep_merge_objects(dst: &mut Map<String, Value>, src: &Map<String, Value>) {
    for (k, v) in src {
        match (dst.get_mut(k), v) {
            (Some(Value::Object(dm)), Value::Object(sm)) => deep_merge_objects(dm, sm),
            _ => {
                dst.insert(k.clone(), v.clone());
            }
        }
    }
}

fn contains_redacted(val: &Value) -> bool {
    match val {
        Value::String(s) => s == "[REDACTED]" || s == "[REDACTED_PRIVATE_KEY]",
        Value::Array(arr) => arr.iter().any(contains_redacted),
        Value::Object(map) => map.values().any(contains_redacted),
        _ => false,
    }
}

fn is_restart_key(key: &str, restart_required: &[&str]) -> bool {
    restart_required
        .iter()
        .any(|rk| key == *rk || key.starts_with(&format!("{rk}.")))
}

/// Computes the secret-redacted effective configuration and per-key provenance stack from
/// ordered [`ConfigLayerInput`] layers (lowest precedence first, highest precedence last).
pub fn build_config_provenance(
    config_path: Option<String>,
    exists: bool,
    layer_inputs: Vec<ConfigLayerInput>,
    restart_required: &[&str],
) -> ConfigInspection {
    let mut effective_map = Map::new();
    let mut layers = Vec::with_capacity(layer_inputs.len());
    let mut history: BTreeMap<String, Vec<(usize, Value)>> = BTreeMap::new();

    for (idx, layer) in layer_inputs.into_iter().enumerate() {
        let redacted = redact_json(&layer.values);
        let mut leaves = BTreeMap::new();
        if layer.loaded {
            if let Value::Object(ref obj) = redacted {
                deep_merge_objects(&mut effective_map, obj);
            }
            flatten_leaves("", &redacted, &mut leaves);
            for (k, v) in &leaves {
                history.entry(k.clone()).or_default().push((idx, v.clone()));
            }
        }
        layers.push(ConfigLayer {
            id: layer.id,
            kind: layer.kind,
            label: layer.label,
            path: layer.path,
            loaded: layer.loaded,
            precedence: idx + 1,
            key_count: leaves.len(),
        });
    }

    let mut effective_leaves = BTreeMap::new();
    let effective = Value::Object(effective_map);
    flatten_leaves("", &effective, &mut effective_leaves);

    let mut entries = Vec::with_capacity(effective_leaves.len());
    let mut override_count = 0usize;
    for (key, value) in effective_leaves {
        let chain = history.remove(&key).unwrap_or_default();
        let (win_idx, prior) = match chain.split_last() {
            Some(((wi, _), rest)) => (*wi, rest),
            None => (0, &[][..]),
        };
        let win_layer = layers.get(win_idx);
        let source_id = win_layer.map_or_else(|| "default".into(), |l| l.id.clone());
        let source_kind = win_layer.map_or_else(|| "default".into(), |l| l.kind.clone());
        let source_path = win_layer.and_then(|l| l.path.clone());
        let overridden: Vec<ConfigOverrideEntry> = prior
            .iter()
            .filter_map(|(li, val)| {
                let l = layers.get(*li)?;
                Some(ConfigOverrideEntry {
                    layer_id: l.id.clone(),
                    layer_kind: l.kind.clone(),
                    value: val.clone(),
                })
            })
            .collect();
        let is_override = source_kind != "default";
        if is_override {
            override_count += 1;
        }
        let redacted = contains_redacted(&value)
            || overridden.iter().any(|o| contains_redacted(&o.value));
        entries.push(ConfigKeyProvenance {
            restart_required: is_restart_key(&key, restart_required),
            key,
            value,
            source_id,
            source_kind,
            source_path,
            overridden,
            is_override,
            redacted,
        });
    }

    ConfigInspection {
        config_path,
        exists,
        effective,
        layers,
        entries,
        override_count,
    }
}

/// Validates a candidate `core::rpc` call/notification against known [`MethodInspectEntry`]
/// schemas without transmitting or mutating runtime state.
pub fn dry_run_rpc(
    methods: &[MethodInspectEntry],
    method: &str,
    params: Value,
) -> RpcDryRunResult {
    let trimmed = method.trim();
    let mut errors = Vec::new();
    if let Err(e) = validate_method_name(trimmed) {
        errors.push(e);
    }
    let found = methods.iter().find(|m| m.method == trimmed);
    let is_notify = found.is_some_and(|m| m.mode == "notify");
    let wire_req = if is_notify {
        Request::notify(trimmed, params.clone())
    } else {
        Request::call("scratch-1", trimmed, params.clone())
    };
    let request = redact_json(&serde_json::to_value(&wire_req).unwrap_or(Value::Null));

    let Some(spec) = found else {
        if errors.is_empty() {
            errors.push(format!("unknown RPC method '{trimmed}'"));
        }
        return RpcDryRunResult {
            dry_run: true,
            persisted: false,
            valid: false,
            method: trimmed.into(),
            mode: None,
            category: None,
            providers: Vec::new(),
            request,
            errors,
            input_schema: None,
            output_schema: None,
            chunk_schema: None,
            simulated_result: None,
        };
    };

    if let Err(e) = validate_json_schema(&spec.input_schema, &params) {
        errors.push(format!("params failed input_schema for '{trimmed}': {e}"));
    }

    RpcDryRunResult {
        dry_run: true,
        persisted: false,
        valid: errors.is_empty(),
        method: spec.method.clone(),
        mode: Some(spec.mode.clone()),
        category: Some(spec.category.clone()),
        providers: spec.providers.clone(),
        request,
        errors,
        input_schema: Some(spec.input_schema.clone()),
        output_schema: spec.output_schema.clone(),
        chunk_schema: spec.chunk_schema.clone(),
        simulated_result: None,
    }
}

/// Validates a candidate tool invocation against a [`ToolInspectEntry`]'s JSON Schema and
/// capability/door metadata without executing the tool.
pub fn dry_run_tool(
    tools: &[ToolInspectEntry],
    tool_name: &str,
    args: Value,
) -> ToolDryRunResult {
    let trimmed = tool_name.trim();
    let redacted_args = redact_json(&args);
    let Some(tool) = tools
        .iter()
        .filter(|t| t.name == trimmed)
        .max_by_key(|t| (t.permitted, t.enabled))
    else {
        return ToolDryRunResult {
            dry_run: true,
            persisted: false,
            valid: false,
            tool: trimmed.into(),
            source: None,
            door: None,
            enabled: false,
            permitted: false,
            timeout_ms: None,
            args: redacted_args,
            errors: vec![format!("unknown tool '{trimmed}'")],
            parameters: None,
        };
    };

    let mut errors = Vec::new();
    if !args.is_object() {
        errors.push("tool arguments must be a JSON object".into());
    } else if !tool.parameters.is_null() {
        if let Err(e) = validate_json_schema(&tool.parameters, &args) {
            errors.push(format!("args failed parameters schema for '{trimmed}': {e}"));
        }
    }
    if !tool.enabled {
        errors.push(format!("owning plugin '{}' is disabled", tool.source));
    } else if !tool.permitted {
        errors.push(format!(
            "tool '{trimmed}' is not granted `tools` capability on plugin '{}'",
            tool.source
        ));
    }

    ToolDryRunResult {
        dry_run: true,
        persisted: false,
        valid: errors.is_empty(),
        tool: tool.name.clone(),
        source: Some(tool.source.clone()),
        door: Some(tool.door),
        enabled: tool.enabled,
        permitted: tool.permitted,
        timeout_ms: tool.timeout_ms,
        args: redacted_args,
        errors,
        parameters: Some(tool.parameters.clone()),
    }
}

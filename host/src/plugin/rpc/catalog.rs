use super::super::protocol::{EmitMsg, WidgetActionResult};
use super::methods::*;
use super::payloads::*;
use crate::rpc::MethodSpec;
use crate::StreamChunk;
use serde_json::Value;

// ── Collected `MethodSpec` catalogs (used by `imp plugin schema` & contract audits) ───────────

/// Returns all host-exposed [`MethodSpec`] entries (inbound from plugins to host).
pub fn host_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::notify::<EmitMsg>(METHOD_EVENT_EMIT),
        MethodSpec::rpc::<StateGetParams, StateGetResult>(METHOD_STATE_GET),
        MethodSpec::rpc::<StoreEnsureTablesParams, StoreOkResult>(METHOD_STORE_ENSURE_TABLES),
        MethodSpec::rpc::<StoreTableQueryParams, StoreRowsResult>(METHOD_STORE_TABLE_QUERY),
        MethodSpec::rpc::<StoreTableGetParams, StoreRowResult>(METHOD_STORE_TABLE_GET),
        MethodSpec::rpc::<StoreTablePutParams, StoreRowResult>(METHOD_STORE_TABLE_PUT),
        MethodSpec::rpc::<StoreTablePatchParams, StoreRowResult>(METHOD_STORE_TABLE_PATCH),
        MethodSpec::rpc::<StoreTableDeleteParams, StoreDeletedResult>(METHOD_STORE_TABLE_DELETE),
    ]
}

/// Returns all `StoreBackend` [`MethodSpec`] entries (`store/{open,close,ensure_table,read,try_read_table,commit,watch}`).
pub fn store_backend_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_OPEN),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_CLOSE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_READ),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_TRY_READ_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_COMMIT),
        MethodSpec::stream::<Value, Value, Value>(METHOD_STORE_WATCH),
    ]
}

/// Returns all plugin-exposed [`MethodSpec`] contracts across the 6 solidified plugin interfaces.
pub fn plugin_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<HelloParams, HelloReply>(METHOD_PLUGIN_HELLO),
        MethodSpec::notify::<ShutdownParams>(METHOD_PLUGIN_SHUTDOWN),
        MethodSpec::rpc::<ConfigReloadParams, ConfigReloadResult>(METHOD_CONFIG_RELOAD),
        MethodSpec::rpc::<ToolsListParams, ToolsListResult>(METHOD_TOOLS_LIST),
        MethodSpec::rpc::<ToolCallParams, ToolCallResult>(METHOD_TOOLS_CALL),
        MethodSpec::stream::<ModelCompleteParams, StreamChunk, ModelCompleteResult>(
            METHOD_MODEL_COMPLETE,
        ),
        MethodSpec::stream::<PromptParams, StreamChunk, ModelCompleteResult>(METHOD_PROMPT),
        MethodSpec::rpc::<EventParams, EventHandleResult>(METHOD_EVENT_HANDLE),
        MethodSpec::notify::<EventParams>(METHOD_EVENT_OBSERVE),
        MethodSpec::rpc::<CompactParams, CompactResult>(METHOD_CONTEXT_COMPACT),
        MethodSpec::rpc::<TapeLoadParams, TapeLoadResult>(METHOD_TAPE_LOAD),
        MethodSpec::rpc::<TapeLatestSeqParams, TapeLatestSeqResult>(METHOD_TAPE_LATEST_SEQ),
        MethodSpec::rpc::<TapeSinceSeqParams, Value>(METHOD_TAPE_SINCE_SEQ),
        MethodSpec::rpc::<TapeSkillUsageParams, Value>(METHOD_TAPE_SKILL_USAGE),
        MethodSpec::rpc::<SkillReadParams, SkillReadResult>(METHOD_SKILL_READ),
        MethodSpec::rpc::<WidgetActionParams, WidgetActionResult>(METHOD_WIDGET_ACTION),
        MethodSpec::rpc::<(), PingResult>(METHOD_AGENT_PING),
        MethodSpec::rpc::<(), Vec<MethodSpec>>(crate::rpc::RPC_METHODS_METHOD),
        MethodSpec::notify::<crate::rpc::CancelParams>(crate::rpc::RPC_CANCEL_METHOD),
    ]
}

/// Returns the full deduplicated catalog of core plugin + host + store backend [`MethodSpec`]s.
pub fn all_contract_methods() -> Vec<MethodSpec> {
    let mut out = plugin_methods();
    out.extend(host_methods());
    out.extend(store_backend_methods());
    out
}

pub fn contract_method_spec(method: &str) -> Option<MethodSpec> {
    all_contract_methods().into_iter().find(|m| m.method == method)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaDir {
    Input,
    Output,
}

fn str_list(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn schema_branches(v: &Value) -> Option<&Vec<Value>> {
    v.get("anyOf").or_else(|| v.get("oneOf")).and_then(Value::as_array)
}

pub fn check_schema_compatible(
    path: &str,
    base: &Value,
    cur: &Value,
    dir: SchemaDir,
) -> Result<(), String> {
    if base == cur {
        return Ok(());
    }
    if base.is_boolean() || cur.is_boolean() {
        return Err(format!("{path}: boolean schema changed from {base} to {cur}"));
    }
    if let (Some(bv), Some(cv)) = (schema_branches(base), schema_branches(cur)) {
        let (need, pool, label) =
            if dir == SchemaDir::Input { (bv, cv, "input") } else { (cv, bv, "output") };
        for (i, want) in need.iter().enumerate() {
            let p = format!("{path}[{i}]");
            if !pool.iter().any(|cand| {
                let (b, c) = if dir == SchemaDir::Input { (want, cand) } else { (cand, want) };
                check_schema_compatible(&p, b, c, dir).is_ok()
            }) {
                return Err(format!("{path}: incompatible {label} union variant [{i}]"));
            }
        }
        return Ok(());
    }
    if schema_branches(base).is_some() != schema_branches(cur).is_some() {
        return Err(format!("{path}: union structure changed incompatibly"));
    }
    let (bt, ct) = (str_list(base.get("type")), str_list(cur.get("type")));
    if bt.is_empty() != ct.is_empty() {
        return Err(format!("{path}: schema type presence changed"));
    }
    if !bt.is_empty() {
        let (sub, sup, lbl) = if dir == SchemaDir::Input { (&bt, &ct, "input") } else { (&ct, &bt, "output") };
        if let Some(bad) = sub.iter().find(|t| !sup.contains(t)) {
            return Err(format!("{path}: {lbl} type '{bad}' incompatible ({bt:?} -> {ct:?})"));
        }
    }
    if base.get("const") != cur.get("const") || base.get("format") != cur.get("format") {
        return Err(format!("{path}: const/format changed"));
    }
    if let (Some(be), Some(ce)) =
        (base.get("enum").and_then(Value::as_array), cur.get("enum").and_then(Value::as_array))
    {
        let (sub, sup, lbl) = if dir == SchemaDir::Input { (be, ce, "input") } else { (ce, be, "output") };
        if let Some(bad) = sub.iter().find(|v| !sup.contains(v)) {
            return Err(format!("{path}: {lbl} enum variant {bad} incompatible"));
        }
    }
    let (br, cr) = (str_list(base.get("required")), str_list(cur.get("required")));
    let (sub, sup, lbl) = if dir == SchemaDir::Input { (&cr, &br, "new required input") } else { (&br, &cr, "dropped required output") };
    if let Some(bad) = sub.iter().find(|r| !sup.contains(r)) {
        return Err(format!("{path}: {lbl} field '{bad}'"));
    }
    if let Some(bp) = base.get("properties").and_then(Value::as_object) {
        let cp = cur.get("properties").and_then(Value::as_object).ok_or_else(|| format!("{path}: properties removed"))?;
        for (k, bv) in bp {
            let cv = cp.get(k).ok_or_else(|| format!("{path}: property '{k}' removed"))?;
            check_schema_compatible(&format!("{path}.{k}"), bv, cv, dir)?;
        }
    }
    if let (Some(bi), Some(ci)) = (base.get("items"), cur.get("items")) {
        check_schema_compatible(&format!("{path}[]"), bi, ci, dir)?;
    }
    if let (Some(ba), Some(ca)) = (base.get("additionalProperties"), cur.get("additionalProperties")) {
        if ba.is_object() && ca.is_object() {
            check_schema_compatible(&format!("{path}.*"), ba, ca, dir)?;
        } else if ba != ca {
            return Err(format!("{path}: additionalProperties changed from {ba} to {ca}"));
        }
    }
    Ok(())
}

fn schema_matches_contract(
    expected: &Option<Value>,
    actual: &Option<Value>,
    any_value_schema: &Value,
    dir: SchemaDir,
) -> bool {
    match (expected, actual) {
        (None, None) => true,
        (Some(exp), Some(act)) => {
            exp == act
                || exp == any_value_schema
                || check_schema_compatible("contract", act, exp, dir).is_ok()
        }
        _ => false,
    }
}

/// Validates live `MethodSpec` entries advertised in [`HelloReply::methods`] against
/// `core::plugin::rpc::all_contract_methods()` (skipping when `methods` is empty for
/// minimal external scripts that omit method introspection on `plugin/hello`).
pub fn validate_hello_methods(plugin: &str, methods: &[MethodSpec]) -> Result<(), String> {
    if methods.is_empty() {
        return Ok(());
    }
    let contracts = all_contract_methods();
    let any_value_schema = crate::schema_for::<Value>();
    let mut seen = std::collections::BTreeSet::new();
    for spec in methods {
        spec.validate()
            .map_err(|e| format!("plugin '{plugin}': invalid HelloReply MethodSpec: {e}"))?;
        if !seen.insert(spec.method.as_str()) {
            return Err(format!(
                "plugin '{plugin}': duplicate method '{}' in HelloReply.methods",
                spec.method
            ));
        }
        if let Some(expected) = contracts.iter().find(|c| c.method == spec.method) {
            if spec.is_notify() != expected.is_notify() {
                return Err(format!(
                    "plugin '{plugin}': method '{}' notify/rpc mode mismatch with core::rpc contract",
                    spec.method
                ));
            }
            if spec.chunk_schema.is_some() != expected.chunk_schema.is_some() {
                return Err(format!(
                    "plugin '{plugin}': method '{}' streaming chunk_schema mismatch with core::rpc contract",
                    spec.method
                ));
            }
            let in_ok = expected.input_schema == spec.input_schema
                || expected.input_schema == any_value_schema
                || check_schema_compatible("input", &spec.input_schema, &expected.input_schema, SchemaDir::Input).is_ok();
            let out_ok = schema_matches_contract(
                &expected.output_schema,
                &spec.output_schema,
                &any_value_schema,
                SchemaDir::Output,
            );
            let chunk_ok = schema_matches_contract(
                &expected.chunk_schema,
                &spec.chunk_schema,
                &any_value_schema,
                SchemaDir::Output,
            );
            if !in_ok || !out_ok || !chunk_ok {
                return Err(format!(
                    "plugin '{plugin}': method '{}' schema drift vs core::rpc contract",
                    spec.method
                ));
            }
        }
    }
    for req in [METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN] {
        if !seen.contains(req) {
            return Err(format!(
                "plugin '{plugin}': HelloReply.methods missing lifecycle method '{req}'"
            ));
        }
    }
    Ok(())
}

/// Verifies that when a plugin advertises [`HelloReply::methods`], every enabled capability
/// surface (`tools`, `callbacks`, `models`) has its corresponding typed RPC handler registered.
pub fn validate_hello_surface_methods(
    plugin: &str,
    exposes_tools: bool,
    exposes_blocking_or_async_cb: bool,
    exposes_observe_cb: bool,
    exposes_models: bool,
    methods: &[MethodSpec],
) -> Result<(), String> {
    if methods.is_empty() {
        return Ok(());
    }
    let has = |m: &str| methods.iter().any(|s| s.method == m);
    if exposes_tools && (!has(METHOD_TOOLS_LIST) || !has(METHOD_TOOLS_CALL)) {
        return Err(format!(
            "plugin '{plugin}': exposes tools but HelloReply.methods lacks tools/list or tools/call"
        ));
    }
    if exposes_blocking_or_async_cb && !has(METHOD_EVENT_HANDLE) {
        return Err(format!(
            "plugin '{plugin}': exposes blocking/async callbacks but HelloReply.methods lacks event/handle"
        ));
    }
    if exposes_observe_cb && !has(METHOD_EVENT_OBSERVE) {
        return Err(format!(
            "plugin '{plugin}': exposes observe callbacks but HelloReply.methods lacks event/observe"
        ));
    }
    if exposes_models && !has(METHOD_MODEL_COMPLETE) {
        return Err(format!(
            "plugin '{plugin}': exposes models but HelloReply.methods lacks model/complete"
        ));
    }
    Ok(())
}

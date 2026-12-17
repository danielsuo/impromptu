use super::emit::{
    dispatch_validated_emit_targets, is_own_state_key, validate_emit_msg, ActiveStateSlot,
    EmitInbox,
};
use super::super::runtime::ContextToolBridge;
use super::super::{
    Capability, EmitMsg, PluginSpec, PluginStoreBridge, StateGetParams,
    StateGetResult, StoreEnsureTablesParams, StoreOkResult, ToolCallParams, ToolsListParams,
    ToolsListResult, METHOD_EVENT_EMIT, METHOD_STATE_GET, METHOD_STORE_ENSURE_TABLES,
    METHOD_STORE_TABLE_DELETE, METHOD_STORE_TABLE_GET, METHOD_STORE_TABLE_PATCH,
    METHOD_STORE_TABLE_PUT, METHOD_STORE_TABLE_QUERY, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use crate::rpc::{RpcError, RpcErrorCode, RpcRegistry};
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone, Default)]
pub(crate) struct HostBridges {
    pub(crate) store: Option<Arc<dyn PluginStoreBridge>>,
    pub(crate) tool: Option<Arc<ContextToolBridge>>,
    pub(crate) emit_router: Option<Arc<crate::emit::EmitRouter>>,
}

fn register_event_emit(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    inbox: EmitInbox,
    bridge_emit_router: Option<Arc<crate::emit::EmitRouter>>,
) -> Result<(), String> {
    let (allowed, emit_allow) = (spec.allowed.clone(), spec.emit_allow.clone());
    reg.register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
        let (allowed, emit_allow, inbox, emit_router) = (
            allowed.clone(),
            emit_allow.clone(),
            inbox.clone(),
            bridge_emit_router.clone(),
        );
        async move {
            let (ev, targets) = validate_emit_msg(&allowed, &emit_allow, msg)
                .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
            if targets.is_empty() && ev.kind == "io.stdout" {
                if let Some(text) = ev.payload.get("text").and_then(Value::as_str) {
                    let nl = ev
                        .payload
                        .get("newline")
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    if nl {
                        println!("{text}");
                    } else {
                        use std::io::Write;
                        print!("{text}");
                        let _ = std::io::stdout().flush();
                    }
                }
                return Ok(());
            }
            let router = emit_router.or_else(|| inbox.emit_router());
            dispatch_validated_emit_targets(ev, &targets, router.as_ref(), |e| inbox.push(e))
                .await
                .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))
        }
    })
}

fn register_store_ensure_tables(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    bridge: Option<Arc<dyn PluginStoreBridge>>,
) -> Result<(), String> {
    let spec_et = spec.clone();
    reg.register_rpc(
        METHOD_STORE_ENSURE_TABLES,
        move |mut req: StoreEnsureTablesParams| {
            let (spec_et, bridge) = (spec_et.clone(), bridge.clone());
            async move {
                let pname = &spec_et.name;
                if !spec_et.allowed.allows(Capability::Tables) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("plugin '{pname}': capability 'tables' denied"),
                    ));
                }
                let req_file = req
                    .file
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                for t in &mut req.tables {
                    let Some(manifest_decl) = spec_et.tables.iter().find(|d| d.name == t.name) else {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!("plugin '{pname}': table '{}' is not declared in manifest", t.name),
                        ));
                    };
                    let expected_file = manifest_decl
                        .file
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    if let Some(rf) = req_file {
                        if Some(rf) != expected_file {
                            return Err(RpcError::new(
                                RpcErrorCode::Forbidden,
                                format!(
                                    "plugin '{pname}': table '{}' is bound to file {:?}, not '{rf}'",
                                    t.name, expected_file
                                ),
                            ));
                        }
                    }
                    let t_file = t.file.as_deref().map(str::trim).filter(|s| !s.is_empty());
                    if let Some(tf) = t_file {
                        if Some(tf) != expected_file {
                            return Err(RpcError::new(
                                RpcErrorCode::Forbidden,
                                format!(
                                    "plugin '{pname}': table '{}' is bound to file {:?}, not '{tf}'",
                                    t.name, expected_file
                                ),
                            ));
                        }
                    }
                    t.file = manifest_decl.file.clone();
                }
                let Some(b) = bridge else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "Store bridge unavailable",
                    ));
                };
                b.ensure_tables(pname, &req.tables)
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
                Ok(StoreOkResult { ok: true })
            }
        },
    )
}

fn register_store_table_ops(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
) -> Result<(), String> {
    for (method, write) in [
        (METHOD_STORE_TABLE_QUERY, false),
        (METHOD_STORE_TABLE_GET, false),
        (METHOD_STORE_TABLE_PUT, true),
        (METHOD_STORE_TABLE_PATCH, true),
        (METHOD_STORE_TABLE_DELETE, true),
    ] {
        let spec_c = spec.clone();
        let bridge_c = store_bridge.clone();
        reg.register_rpc(method, move |params: Value| {
            let (spec_c, bridge_c) = (spec_c.clone(), bridge_c.clone());
            async move {
                if !spec_c.allowed.allows(Capability::Tables) {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!("plugin '{}': capability 'tables' denied", spec_c.name),
                    ));
                }
                let table = params
                    .get("table")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "missing 'table'"))?;
                spec_c
                    .check_table_access(table, write)
                    .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))?;
                if let Some(raw_f) = params.get("file").filter(|v| !v.is_null()) {
                    let req_f = raw_f
                        .as_str()
                        .ok_or_else(|| RpcError::new(RpcErrorCode::InvalidParams, "'file' must be a string"))?
                        .trim();
                    let expected_file = spec_c.declared_table_file(table);
                    if !req_f.is_empty() && Some(req_f) != expected_file {
                        return Err(RpcError::new(
                            RpcErrorCode::Forbidden,
                            format!(
                                "plugin '{}': table '{table}' is bound to file {:?}, not '{req_f}'",
                                spec_c.name, expected_file
                            ),
                        ));
                    }
                }
                let Some(b) = bridge_c else {
                    return Err(RpcError::new(
                        RpcErrorCode::InternalError,
                        "Store bridge unavailable",
                    ));
                };
                b.call_rpc(&spec_c.name, method, params)
            }
        })?;
    }
    Ok(())
}

fn register_tool_bridge_ops(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    tool_bridge: Option<Arc<ContextToolBridge>>,
) -> Result<(), String> {
    let spec_tl = spec.clone();
    let tb_list = tool_bridge.clone();
    reg.register_rpc(METHOD_TOOLS_LIST, move |_params: ToolsListParams| {
        let spec_t = spec_tl.clone();
        let tb = tb_list.clone();
        async move {
            if !spec_t.allowed.allows(Capability::ToolsInvoke) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{}' lacks capability 'tools.invoke'", spec_t.name),
                ));
            }
            let Some(bridge) = tb else {
                return Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "tools/list bridge unavailable",
                ));
            };
            let mut res: ToolsListResult = bridge.list_tools(&spec_t.name).await?;
            res.tools
                .retain(|d| !spec_t.tools.iter().any(|own| own.name == d.name));
            Ok(res)
        }
    })?;

    let spec_tc = spec.clone();
    let tb_call = tool_bridge;
    reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
        let spec_t = spec_tc.clone();
        let tb = tb_call.clone();
        async move {
            if !spec_t.allowed.allows(Capability::ToolsInvoke) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{}' lacks capability 'tools.invoke'", spec_t.name),
                ));
            }
            let tname = params.name.trim();
            if tname.is_empty() {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "missing tool 'name'",
                ));
            }
            if spec_t.tools.iter().any(|own| own.name == tname) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "plugin '{}' cannot recursively invoke its own tool '{tname}'",
                        spec_t.name
                    ),
                ));
            }
            let Some(bridge) = tb else {
                return Err(RpcError::new(
                    RpcErrorCode::InternalError,
                    "tools/call bridge unavailable",
                ));
            };
            bridge.call_tool(&spec_t.name, params).await
        }
    })
}

fn register_state_get(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
    state_slot: ActiveStateSlot,
    store_bridge: Option<Arc<dyn PluginStoreBridge>>,
) -> Result<(), String> {
    let spec_sg = spec.clone();
    reg.register_rpc(METHOD_STATE_GET, move |params: StateGetParams| {
        let spec_s = spec_sg.clone();
        let state_slot = state_slot.clone();
        let bridge_s = store_bridge.clone();
        async move {
            let pname = spec_s.name.as_str();
            let key = params.key.trim();
            if key.is_empty() {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, "missing 'key'"));
            }
            let node_read_via_bridge = key.starts_with("node:")
                && !key.starts_with("node:state:")
                && spec_s.allowed.allows(Capability::Tables);
            let value = if let Some((state_fn, allow_foreign)) = state_slot.current() {
                if !allow_foreign
                    && !node_read_via_bridge
                    && !is_own_state_key(pname, key)
                    && !spec_s.allows_group_state_key(key, false)
                {
                    return Err(RpcError::new(
                        RpcErrorCode::Forbidden,
                        format!(
                            "plugin '{pname}' cannot read foreign state key '{key}' under current state view"
                        ),
                    ));
                }
                state_fn(key.to_string())
                    .await
                    .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
            } else {
                None
            };
            if value.is_none() && node_read_via_bridge {
                if let Some(b) = bridge_s {
                    let val = b.call_rpc(pname, METHOD_STATE_GET, json!({ "key": key }))?;
                    return Ok(StateGetResult {
                        value: if val.is_null() { None } else { Some(val) },
                    });
                }
            }
            Ok(StateGetResult { value })
        }
    })
}

pub(crate) fn build_host_registry(
    spec: &PluginSpec,
    inbox: EmitInbox,
    bridges: HostBridges,
    state_slot: ActiveStateSlot,
) -> Result<RpcRegistry, String> {
    let HostBridges {
        store: store_bridge,
        tool: tool_bridge,
        emit_router: bridge_emit_router,
    } = bridges;
    let mut reg = RpcRegistry::new();
    register_event_emit(&mut reg, spec, inbox, bridge_emit_router)?;
    register_store_ensure_tables(&mut reg, spec, store_bridge.clone())?;
    register_store_table_ops(&mut reg, spec, store_bridge.clone())?;
    register_tool_bridge_ops(&mut reg, spec, tool_bridge)?;
    register_state_get(&mut reg, spec, state_slot, store_bridge)?;
    Ok(reg)
}

use super::{
    allows_tool_patterns, anti_circumvention_denial, anti_circumvention_hard_denial,
    any_rule_denies_access, extract_tool_resource_accesses, glob_match, is_effectively_tainted,
    ToolPolicy, STATE_ELEV_NODES_GLOB, STATE_POLICY_TAINT, TOOL_POLICY_EVENTS, TOOL_POLICY_NAME,
};
use crate::tool_access::{
    confirm_cross_store_one_way, resolve_cross_store_read_source,
    should_suppress_auto_mode_telemetry,
};
use impromptu_core::{Input, Output, RefFut, StateFn};
use impromptu_core::agent::model::{light_turn_snapshot, push_turn_patch, read_turn_state};
use impromptu_core::agent::{
    StatePatch, ToolCall, TurnState, TurnToolAuthorizer as ToolAuthorizer,
};
use impromptu_core::tool::{
    check_shared_turn_tool_call_in_ctx, cross_store_read_one_way_reason,
    cross_store_read_source_for_outcome, current_tool_auth_context,
    filter_shared_turn_tool_names_for_specs, is_cross_store_one_way_confirmed,
    merge_cross_store_read_taint, scope_tool_auth_context, DoorClass, FuncToolExt, TrustedConfig,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

fn state_elevation_allows_tool(node_val: &serde_json::Value, tool_name: &str, now_ms: i64) -> bool {
    if node_val.get("deleted").and_then(serde_json::Value::as_bool) == Some(true) {
        return false;
    }
    let body = node_val.get("body").unwrap_or(node_val);
    let tags_active = node_val
        .get("tags")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|ts| ts.iter().any(|t| t.as_str() == Some("status:active")));
    let body_active = body.get("status").and_then(serde_json::Value::as_str) == Some("active");
    if !tags_active && !body_active {
        return false;
    }
    if let Some(exp) = body.get("expires_at_ms").and_then(serde_json::Value::as_i64) {
        if exp <= now_ms {
            return false;
        }
    }
    if let Some(tools) = body.get("tools").and_then(serde_json::Value::as_array) {
        let patterns: Vec<String> = tools
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if !patterns.is_empty() {
            return allows_tool_patterns(&patterns, tool_name);
        }
    }
    if let Some(t) = body.get("tool").and_then(serde_json::Value::as_str) {
        if !t.trim().is_empty() {
            return glob_match(t.trim(), tool_name);
        }
    }
    false
}

fn epoch_ms_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn is_full_taint_value(v: &Value) -> bool {
    v.as_bool() == Some(true) || v.get("tainted").and_then(Value::as_bool) == Some(true)
}

async fn read_persisted_taint_value(state: &Option<StateFn>) -> Option<Value> {
    let sf = state.as_ref()?;
    sf(STATE_POLICY_TAINT.to_string()).await.ok().flatten()
}

#[cfg(test)]
async fn read_persisted_taint(state: &Option<StateFn>) -> bool {
    read_persisted_taint_value(state).await.as_ref().is_some_and(is_full_taint_value)
}

fn has_cross_store_read_field(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.contains_key("cross_store_read"))
}

fn strip_cross_store_read_fields(v: &Value) -> Option<Value> {
    let mut obj = v.as_object()?.clone();
    obj.remove("cross_store_read");
    obj.remove("source");
    obj.remove("turn");
    (!obj.is_empty()).then_some(Value::Object(obj))
}

async fn handle_turn_start(inp: &Input, state: &Option<StateFn>) -> Result<Output, String> {
    let payload_tainted =
        inp.event.payload.get("tainted").and_then(Value::as_bool).unwrap_or(false);
    let prior_val = read_persisted_taint_value(state).await;
    let prior_tainted = prior_val.as_ref().is_some_and(is_full_taint_value);
    let mut app = inp.ctx().map(read_turn_state).unwrap_or_default();
    if payload_tainted || prior_tainted || is_effectively_tainted(&app) {
        app.tainted = true;
        let mut out = push_turn_patch(
            Output::default(),
            StatePatch { tainted: Some(true), ..Default::default() },
        );
        out.state_patch.insert(
            STATE_POLICY_TAINT.to_string(),
            Some(json!({"tainted": true})),
        );
        return Ok(out);
    }
    let local_val = app.plugin_state.get(STATE_POLICY_TAINT);
    if prior_val.as_ref().is_some_and(has_cross_store_read_field)
        || local_val.is_some_and(has_cross_store_read_field)
    {
        let mut out = Output::default();
        let next = prior_val.as_ref().or(local_val).and_then(strip_cross_store_read_fields);
        out.state_patch.insert(STATE_POLICY_TAINT.to_string(), next);
        return Ok(out);
    }
    Ok(Output::default())
}

async fn check_tool_elevation(
    policy: &ToolPolicy,
    state: &Option<StateFn>,
    inp: &Input,
    name: &str,
    tc: &ToolCall,
    tainted: bool,
) -> Result<bool, String> {
    if tainted || policy.is_tool_denied(name) {
        return Ok(false);
    }
    let (Some(sf), Some(elev_id)) = (
        state.as_ref(),
        inp.event
            .payload
            .get("elevation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) else {
        return Ok(false);
    };
    let key = if elev_id.starts_with("node:elev:") {
        elev_id.to_string()
    } else if elev_id.starts_with("elev:") {
        format!("node:{elev_id}")
    } else {
        format!("node:elev:{elev_id}")
    };
    let node_val = if let Some(c) = inp.ctx().filter(|c| {
        TrustedConfig::get_from(c)
            .get(impromptu_core::state::TRUSTED_TURN_STORE)
            .is_some_and(|v| !v.is_null())
    }) {
        let Ok(Some(sc)) =
            impromptu_core::state::turn_store_scope_from_trusted(&TrustedConfig::get_from(c))
        else {
            return Ok(false);
        };
        if crate::services::context_has_store_binding(c) {
            let Ok(resolved) = crate::services::resolve_turn_store(
                Some(c),
                None,
                None,
                &impromptu_core::state::Caller::default(),
                impromptu_core::state::StoreAccessKind::Read,
            ) else {
                return Ok(false);
            };
            if resolved.primary {
                let Ok(Some(v)) = sf(key).await else {
                    return Ok(false);
                };
                v
            } else {
                use impromptu_core::state::StoreBackendExt as _;
                let nid = key.strip_prefix("node:").unwrap_or(&key).to_string();
                let st = Arc::clone(&resolved.store);
                let Ok(Ok(Some(node))) =
                    tokio::task::spawn_blocking(move || st.node_get(&nid)).await
                else {
                    return Ok(false);
                };
                let Ok(v) = serde_json::to_value(node) else {
                    return Ok(false);
                };
                v
            }
        } else {
            if sc.origin_alias != impromptu_core::state::DEFAULT_STORE_ALIAS
                || !sc.allowed_read.iter().any(|a| a == &sc.origin_alias)
            {
                return Ok(false);
            }
            let Ok(Some(v)) = sf(key).await else {
                return Ok(false);
            };
            v
        }
    } else {
        let Ok(Some(v)) = sf(key).await else {
            return Ok(false);
        };
        v
    };
    let now_ms = inp
        .event
        .payload
        .get("now_ms")
        .and_then(Value::as_i64)
        .unwrap_or_else(epoch_ms_now);
    if !state_elevation_allows_tool(&node_val, name, now_ms) {
        return Ok(false);
    }
    for res in extract_tool_resource_accesses(tc) {
        if any_rule_denies_access(&policy.deny_resources, &tc.name, &res) {
            return Err(anti_circumvention_denial(&format!(
                "tool '{}' resource blocked by policy deny_resources",
                tc.name
            )));
        }
    }
    Ok(true)
}

fn disable_interactive_one_way(pol: &mut ToolPolicy) {
    pol.require_one_way_confirmation = false;
    pol.confirm_one_way = None;
    pol.auto_mode.enabled = false;
    pol.auto_mode_judge = None;
    pol.auto_mode_telemetry = None;
}

async fn check_policy_with_turn_guards(
    policy: &ToolPolicy,
    app: &TurnState,
    tc: &ToolCall,
    door: DoorClass,
    dry_run: bool,
) -> Result<(), String> {
    let active_ctx = current_tool_auth_context();
    if let Some(ref c) = active_ctx {
        check_shared_turn_tool_call_in_ctx(c, &tc.name, &tc.args)
            .map_err(|e| anti_circumvention_hard_denial(&e))?;
    }
    let cross_store_src = if door == DoorClass::OneWay
        && tc.name != "return_output"
        && !is_cross_store_one_way_confirmed()
    {
        resolve_cross_store_read_source(app, active_ctx.as_deref(), None, None).await
    } else {
        None
    };
    let mut check_policy = policy.clone();
    if check_policy.auto_mode_telemetry.is_some()
        && active_ctx.as_deref().is_some_and(should_suppress_auto_mode_telemetry)
    {
        check_policy.auto_mode_telemetry = None;
    }
    if cross_store_src.is_some() {
        disable_interactive_one_way(&mut check_policy);
    } else if dry_run {
        check_policy.confirm_one_way = None;
    }
    check_policy.check_call_with_door(app, tc, door).await?;
    if let Some(ref src) = cross_store_src {
        if dry_run {
            return Err(anti_circumvention_denial(&cross_store_read_one_way_reason(
                &tc.name, src,
            )));
        }
        confirm_cross_store_one_way(policy.confirm_one_way.as_ref(), tc, door, src).await?;
    }
    Ok(())
}

/// Authorizer wrapper installed by `ToolPolicy::register` so bare `ToolPolicy` contexts enforce
/// shared-Store clamping, telemetry suppression, and single-prompt cross-store-read confirmation
/// without mutating `ToolPolicy`'s stored extension value.
struct TurnScopedToolPolicy(ToolPolicy);

impl ToolAuthorizer for TurnScopedToolPolicy {
    fn filter_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let base = self.0.filter_tool_names_with_doors(state, doors);
        match current_tool_auth_context() {
            Some(ctx) => filter_shared_turn_tool_names_for_specs(&ctx, &state.tool_specs, doors, base),
            None => base,
        }
    }

    fn filter_visible_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        let base = self.0.filter_visible_tool_names_with_doors(state, doors);
        match current_tool_auth_context() {
            Some(ctx) => filter_shared_turn_tool_names_for_specs(&ctx, &state.tool_specs, doors, base),
            None => base,
        }
    }

    fn check_call<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(check_policy_with_turn_guards(&self.0, state, call, door, false))
    }

    fn check_call_dry_run<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(check_policy_with_turn_guards(&self.0, state, call, door, true))
    }
}

async fn handle_tool_call(
    policy: &ToolPolicy,
    inp: &Input,
    state: &Option<StateFn>,
) -> Result<Output, String> {
    let persisted_val = read_persisted_taint_value(state).await;
    let persisted_taint = persisted_val.as_ref().is_some_and(is_full_taint_value);
    let mut app = inp.ctx().map(read_turn_state).unwrap_or_default();
    if persisted_taint
        || inp.event.payload.get("tainted").and_then(Value::as_bool) == Some(true)
    {
        app.tainted = true;
    }
    let Some(name) = inp
        .event
        .payload
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(Output::default());
    };
    let args = inp.event.payload.get("args").cloned().unwrap_or_else(|| json!({}));
    if let Some(c) = inp.ctx() {
        check_shared_turn_tool_call_in_ctx(c, name, &args)
            .map_err(|e| anti_circumvention_hard_denial(&e))?;
    }
    let door = inp
        .event
        .payload
        .get("door")
        .and_then(Value::as_str)
        .and_then(ToolPolicy::parse_max_door_value)
        .or_else(|| {
            inp.ctx().and_then(|c| {
                c.funcs
                    .iter()
                    .find(|f| f.name == name)
                    .and_then(|f| f.meta.get("door"))
                    .and_then(Value::as_str)
                    .and_then(ToolPolicy::parse_max_door_value)
            })
        })
        .unwrap_or(DoorClass::Read);
    let tc = ToolCall {
        id: inp.event.payload.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
        name: name.to_string(),
        args,
        signature: None,
    };
    let cross_store_src = if door == DoorClass::OneWay
        && name != "return_output"
        && !is_cross_store_one_way_confirmed()
    {
        resolve_cross_store_read_source(&app, inp.ctx(), persisted_val.as_ref(), Some(inp.seq))
            .await
    } else {
        None
    };
    let elevated =
        check_tool_elevation(policy, state, inp, name, &tc, is_effectively_tainted(&app)).await?;
    if !elevated {
        // Avoid double interactive confirmation or judge calls when `ToolAuthorizer` is also installed
        // on the live `Context` (`authorize_and_prepare_tool` already runs `ToolAuthorizer::check_call`).
        let mut check_policy = policy.clone();
        if inp.ctx().is_some_and(|c| c.extensions.get::<Arc<dyn ToolAuthorizer>>().is_some())
            || (inp.ctx().is_some() && check_policy.confirm_one_way.is_some())
            || cross_store_src.is_some()
        {
            disable_interactive_one_way(&mut check_policy);
        }
        if let Some(c) = inp.ctx() {
            if check_policy.auto_mode_telemetry.is_some() && should_suppress_auto_mode_telemetry(c)
            {
                check_policy.auto_mode_telemetry = None;
            }
            let snap = light_turn_snapshot(c, &c.cancel);
            scope_tool_auth_context(
                snap,
                check_policy.check_call_with_door(&app, &tc, door),
            )
            .await?;
        } else {
            check_policy.check_call_with_door(&app, &tc, door).await?;
        }
    }
    if let Some(ref src) = cross_store_src {
        if let Some(c) = inp.ctx() {
            let snap = light_turn_snapshot(c, &c.cancel);
            scope_tool_auth_context(
                snap,
                confirm_cross_store_one_way(policy.confirm_one_way.as_ref(), &tc, door, src),
            )
            .await?;
        } else {
            confirm_cross_store_one_way(policy.confirm_one_way.as_ref(), &tc, door, src).await?;
        }
    }
    Ok(Output::default())
}

async fn handle_tool_done(inp: &Input, state: &Option<StateFn>) -> Output {
    let taints = inp.event.payload.get("taint").and_then(Value::as_bool).unwrap_or(false)
        || inp.event.payload.get("untrusted").and_then(Value::as_bool).unwrap_or(false);
    let call_obj = inp.event.payload.get("call").unwrap_or(&inp.event.payload);
    let tool_name = inp
        .event
        .payload
        .get("name")
        .or_else(|| call_obj.get("name"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let ok = inp.event.payload.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let cross_store_src = match (inp.ctx(), tool_name) {
        (Some(c), Some(name)) => {
            let args = call_obj
                .get("args")
                .or_else(|| inp.event.payload.get("args"))
                .unwrap_or(&Value::Null);
            let known_door = inp
                .event
                .payload
                .get("door")
                .or_else(|| call_obj.get("door"))
                .and_then(Value::as_str)
                .and_then(ToolPolicy::parse_max_door_value)
                .or_else(|| {
                    c.funcs
                        .iter()
                        .find(|f| f.is_tool() && f.name == name)
                        .map(FuncToolExt::door)
                });
            cross_store_read_source_for_outcome(c, name, known_door, args, ok)
        }
        _ => None,
    };
    if taints {
        let src = tool_name.unwrap_or("tool");
        let mut out = push_turn_patch(
            Output::default(),
            StatePatch { tainted: Some(true), ..Default::default() },
        );
        let val = match cross_store_src {
            Some(cs_src) => merge_cross_store_read_taint(None, &cs_src, inp.seq, true),
            None => json!({"tainted": true, "source": src}),
        };
        out.state_patch.insert(STATE_POLICY_TAINT.to_string(), Some(val));
        return out;
    }
    let Some(cs_src) = cross_store_src else {
        return Output::default();
    };
    let persisted = read_persisted_taint_value(state).await;
    let app = inp.ctx().map(read_turn_state).unwrap_or_default();
    let local = app.plugin_state.get(STATE_POLICY_TAINT);
    let full = is_effectively_tainted(&app)
        || persisted.as_ref().is_some_and(is_full_taint_value)
        || local.is_some_and(is_full_taint_value);
    let merged = merge_cross_store_read_taint(persisted.as_ref().or(local), &cs_src, inp.seq, full);
    let mut out = Output::default();
    out.state_patch.insert(STATE_POLICY_TAINT.to_string(), Some(merged));
    out
}

impl impromptu_core::Plugin for ToolPolicy {
    fn name(&self) -> &str {
        TOOL_POLICY_NAME
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        use super::ContextPolicyExt;
        ctx.set_tool_policy(self.clone());
        ctx.funcs.retain(|f| f.name != TOOL_POLICY_NAME);
        if !self.enabled {
            return Ok(());
        }
        let scoped_auth: Arc<dyn ToolAuthorizer> = Arc::new(TurnScopedToolPolicy(self.clone()));
        ctx.extensions.insert(scoped_auth);
        let policy = self.clone();
        let func = impromptu_core::annotate_contract(
            impromptu_core::Func::on(
                TOOL_POLICY_NAME,
                TOOL_POLICY_EVENTS.iter().copied(),
                move |inp, state| {
                    let policy = policy.clone();
                    async move {
                        match inp.event.kind.as_str() {
                            "turn.start" => handle_turn_start(&inp, &state).await,
                            "tool.call" => handle_tool_call(&policy, &inp, &state).await,
                            "tool.done" => Ok(handle_tool_done(&inp, &state).await),
                            _ => Ok(Output::default()),
                        }
                    }
                },
            )
            .with_priority(-100),
            "Enforce role allow/deny tool globs, resource scopes, door classifications, taint, and active elevations",
            &[],
            &[STATE_POLICY_TAINT, STATE_ELEV_NODES_GLOB],
            &[STATE_POLICY_TAINT],
            &[],
        )
        .with_meta_field("scope", serde_json::json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::ResourceScopeRule;
    use impromptu_core::{CancellationToken, Context, Event};
    use impromptu_turn::{ContextTurnExt, OutputTurnExt};
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn make_input(kind: &str, payload: Value, tainted: bool, pending: Option<Value>) -> Input {
        let mut ctx = Context::new();
        ctx.update_turn_state(|s| {
            s.tainted = tainted;
            if let Some(val) = pending {
                s.plugin_state.insert("computer.taint_pending".into(), val);
            }
        });
        let snap = ctx.light_snapshot(&CancellationToken::new());
        Input::new(TOOL_POLICY_NAME, Event::new(kind, payload), 1).with_ctx(snap)
    }

    fn map_state_fn(entries: BTreeMap<String, Value>) -> Option<StateFn> {
        let entries = Arc::new(entries);
        Some(Arc::new(move |key: String| {
            let val = entries.get(&key).cloned();
            Box::pin(async move { Ok(val) })
        }))
    }

    fn active_elevation_state(tools: &[&str]) -> Option<StateFn> {
        let mut map = BTreeMap::new();
        map.insert(
            "node:elev:el-1".into(),
            json!({
                "tags": ["status:active"],
                "body": {
                    "status": "active",
                    "expires_at_ms": 2_000,
                    "tools": tools,
                }
            }),
        );
        map_state_fn(map)
    }

    #[tokio::test]
    async fn handle_turn_start_latches_pending_taint_and_preserves_distinct_persisted_fields() {
        // Absent, false, and non-bool values stay untainted when TurnState.tainted is false.
        for pending in [None, Some(json!(false)), Some(json!("true")), Some(json!(1)), Some(Value::Null)] {
            let inp = make_input("turn.start", json!({}), false, pending.clone());
            let out = handle_turn_start(&inp, &None).await.expect("turn.start");
            assert!(out.directive().is_none(), "unexpected directive for {pending:?}");
            assert!(
                !out.state_patch.contains_key(STATE_POLICY_TAINT),
                "unexpected persisted taint for {pending:?}"
            );
        }

        // A separate cross-store field in STATE_POLICY_TAINT without tainted=true stays untainted.
        let cross_store = map_state_fn(BTreeMap::from([(
            STATE_POLICY_TAINT.to_string(),
            json!({"cross_store_read": true, "source": "team-a"}),
        )]));
        assert!(!read_persisted_taint(&cross_store).await);
        let out_cs = handle_turn_start(&make_input("turn.start", json!({}), false, None), &cross_store)
            .await
            .expect("turn.start cross-store");
        assert!(out_cs.directive().is_none());
        assert_ne!(
            out_cs
                .state_patch
                .get(STATE_POLICY_TAINT)
                .and_then(|v| v.as_ref())
                .and_then(|v| v.get("tainted"))
                .and_then(Value::as_bool),
            Some(true)
        );

        // Persisted tainted=true still latches.
        let persisted = map_state_fn(BTreeMap::from([(
            STATE_POLICY_TAINT.to_string(),
            json!({"tainted": true}),
        )]));
        assert!(read_persisted_taint(&persisted).await);

        // Pending taint latches StatePatch { tainted: Some(true) } and STATE_POLICY_TAINT.
        let inp = make_input("turn.start", json!({}), false, Some(json!(true)));
        let out = handle_turn_start(&inp, &None).await.expect("turn.start pending");
        let dir = out.directive().expect("pending taint must emit StatePatch directive");
        let (_, patch) = dir.collapse_next_and_patch();
        assert_eq!(patch.and_then(|p| p.tainted), Some(true));
        assert_eq!(
            out.state_patch.get(STATE_POLICY_TAINT),
            Some(&Some(json!({"tainted": true})))
        );
    }

    #[tokio::test]
    async fn handle_tool_call_blocks_elevation_bypass_on_pending_taint() {
        let policy = ToolPolicy::default().allow(["read_file"]);
        let state = active_elevation_state(&["edit_file"]);
        let edit_payload = json!({
            "id": "c1",
            "name": "edit_file",
            "door": "two_way",
            "args": {"path": "src/lib.rs"},
            "elevation_id": "el-1",
            "now_ms": 1_000,
        });

        for pending in [None, Some(json!(false)), Some(json!("true")), Some(json!(1))] {
            let inp = make_input("tool.call", edit_payload.clone(), false, pending.clone());
            assert!(
                handle_tool_call(&policy, &inp, &state).await.is_ok(),
                "untainted control {pending:?} should allow active elevation"
            );
        }

        // Allowed read-only tools remain unaffected under pending taint.
        let read_inp = make_input(
            "tool.call",
            json!({"id": "r1", "name": "read_file", "door": "read", "args": {"path": "src/lib.rs"}}),
            false,
            Some(json!(true)),
        );
        assert!(handle_tool_call(&policy, &read_inp, &state).await.is_ok());

        let hard_err = handle_tool_call(
            &policy,
            &make_input("tool.call", edit_payload.clone(), true, None),
            &state,
        )
        .await
        .expect_err("hard-tainted turn must block elevation");
        let pending_err = handle_tool_call(
            &policy,
            &make_input("tool.call", edit_payload, false, Some(json!(true))),
            &state,
        )
        .await
        .expect_err("pending-tainted turn must block elevation");
        assert_eq!(pending_err, hard_err);
        assert!(pending_err.contains("tainted turn restricts"), "{pending_err}");
    }

    #[tokio::test]
    async fn check_tool_elevation_rejects_denied_cdp_url_on_dual_target_computer_session() {
        let policy = ToolPolicy::default()
            .allow(["read_file"])
            .with_deny_resources([ResourceScopeRule::parse("net:denied.example").unwrap()]);
        let state = active_elevation_state(&["computer_session"]);
        let call_payload = |args: Value| {
            json!({
                "id": "cs1",
                "name": "computer_session",
                "door": "two_way",
                "args": args,
                "elevation_id": "el-1",
                "now_ms": 1_000,
            })
        };

        // Benign dual-target and 0-target calls remain allowed via the active elevation.
        for ok_args in [
            json!({
                "action": "open",
                "url": "https://allowed.example",
                "cdp_url": "http://allowed.example:9222",
            }),
            json!({"action": "list"}),
        ] {
            let inp = make_input("tool.call", call_payload(ok_args.clone()), false, None);
            assert!(
                handle_tool_call(&policy, &inp, &state).await.is_ok(),
                "expected allowed for {ok_args}"
            );
        }

        for denied_cdp in [
            "http://denied.example:9222",
            "ws://denied.example:9222/devtools/browser/1",
        ] {
            let inp = make_input(
                "tool.call",
                call_payload(json!({
                    "action": "open",
                    "mode": "attach",
                    "url": "https://allowed.example",
                    "cdp_url": denied_cdp,
                })),
                false,
                None,
            );
            let err = handle_tool_call(&policy, &inp, &state)
                .await
                .expect_err("denied cdp_url must be rejected despite allowed url and elevation");
            assert!(err.contains("deny_resources"), "{denied_cdp}: {err}");
        }
    }

    fn mk_test_tool(name: &str, door: DoorClass, err: Option<&'static str>) -> impromptu_core::Func {
        impromptu_core::Func::tool(
            json!({ "name": name, "description": "test tool", "parameters": { "type": "object" } }),
            move |_| async move {
                match err {
                    Some(msg) => Err(msg.to_string()),
                    None => Ok(Output::text("ok")),
                }
            },
        )
        .with_door(door)
        .with_meta_field("plugin", json!("actor_bridge"))
    }

    fn multi_store_ctx(register_transfers: bool) -> Context {
        use impromptu_turn::ContextToolExt;
        let mut ctx = Context::new();
        ctx.set_trusted(
            "stores",
            json!({
                "personal": {
                    "primary": true, "mode": "rw", "profile": "personal", "remote": true,
                    "store_uid": "11111111111111111111111111111111"
                },
                "team-a": {
                    "primary": false, "mode": "rw", "profile": "shared", "remote": true,
                    "store_uid": "22222222222222222222222222222222"
                },
                "personal-2": {
                    "primary": false, "mode": "rw", "profile": "personal", "remote": false,
                    "store_uid": "33333333333333333333333333333333"
                }
            }),
        );
        ctx.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "personal", "origin_profile": "personal", "origin_remote": true,
                "allowed_read": ["personal", "team-a", "personal-2"], "allowed_write": ["personal"],
                "initiating_principal": "human:owner", "provenance": "directive"
            }),
        );
        ctx.tool(mk_test_tool("node_get", DoorClass::Read, None));
        ctx.tool(mk_test_tool("store_reply", DoorClass::TwoWay, None));
        if register_transfers {
            ctx.tool(mk_test_tool("store_save_to_personal", DoorClass::TwoWay, None));
            ctx.tool(mk_test_tool("store_promote", DoorClass::OneWay, None));
        }
        ctx
    }

    fn ctx_input(ctx: &Context, kind: &str, payload: Value, turn: u64) -> Input {
        let snap = ctx.light_snapshot(&CancellationToken::new());
        Input::new(TOOL_POLICY_NAME, Event::new(kind, payload), turn).with_ctx(snap)
    }

    fn taint_state(val: Value) -> Option<StateFn> {
        map_state_fn(BTreeMap::from([(STATE_POLICY_TAINT.to_string(), val)]))
    }

    #[tokio::test]
    async fn handle_tool_done_taints_cross_store_transfers_and_blocks_one_way() {
        let policy = ToolPolicy::default().allow_one_way(["store_promote"]);
        let ctx = multi_store_ctx(true);
        let promote_call = json!({
            "id": "p1", "name": "store_promote", "door": "one_way",
            "args": { "from_store": "personal", "to_store": "team-a", "confirm": true }
        });

        for (tool, args) in [
            ("store_save_to_personal", json!({ "from_store": "team-a", "to_store": "personal", "preview_only": true })),
            ("store_save_to_personal", json!({ "from_store": "team-a", "to_store": "personal" })),
            ("store_promote", json!({ "from_store": "team-a", "to_store": "personal", "preview_only": true })),
            ("store_promote", json!({ "from_store": "team-a", "to_store": "personal" })),
        ] {
            let inp = ctx_input(
                &ctx,
                "tool.done",
                json!({ "ok": true, "call": { "id": "c1", "name": tool, "args": args } }),
                1,
            );
            let out = handle_tool_done(&inp, &None).await;
            assert!(out.directive().is_none(), "{tool} must not set TurnState.tainted");
            let expected = json!({ "cross_store_read": true, "source": format!("{tool}:team-a"), "turn": 1 });
            assert_eq!(out.state_patch.get(STATE_POLICY_TAINT), Some(&Some(expected.clone())));

            let state = taint_state(expected);
            for (name, door, call_args) in [
                ("node_get", "read", json!({ "store": "personal", "id": "vc_ext" })),
                ("store_reply", "two_way", json!({ "body": "ok" })),
                ("store_save_to_personal", "two_way", json!({ "from_store": "team-a", "to_store": "personal" })),
            ] {
                let ci = ctx_input(
                    &ctx,
                    "tool.call",
                    json!({ "id": "ok1", "name": name, "door": door, "args": call_args }),
                    1,
                );
                assert!(handle_tool_call(&policy, &ci, &state).await.is_ok(), "{tool} -> {name}");
            }
            let err = handle_tool_call(&policy, &ctx_input(&ctx, "tool.call", promote_call.clone(), 1), &state)
                .await
                .expect_err("unconfirmed OneWay must fail on same turn");
            assert!(err.contains("cross-store"), "{tool}: {err}");

            // turn.start clears cross_store_read without setting tainted, and turn 2 unblocks.
            let ts = handle_turn_start(&ctx_input(&ctx, "turn.start", json!({}), 2), &state)
                .await
                .expect("turn.start");
            assert!(ts.directive().is_none());
            assert_eq!(ts.state_patch.get(STATE_POLICY_TAINT), Some(&None));
            assert!(handle_tool_call(&policy, &ctx_input(&ctx, "tool.call", promote_call.clone(), 2), &None).await.is_ok());
            assert!(handle_tool_call(&policy, &ctx_input(&ctx, "tool.call", promote_call.clone(), 2), &state).await.is_ok());
        }

        // Prefix normalization, non-primary personal secondary alias, and absent turn_store.
        for (raw, expected_alias) in [(" store:team-a ", "team-a"), ("personal-2", "personal-2")] {
            let inp = ctx_input(
                &ctx,
                "tool.done",
                json!({ "ok": true, "call": { "name": "store_save_to_personal", "args": { "from_store": raw, "to_store": "personal" } } }),
                1,
            );
            let out = handle_tool_done(&inp, &None).await;
            assert_eq!(
                out.state_patch.get(STATE_POLICY_TAINT),
                Some(&Some(json!({ "cross_store_read": true, "source": format!("store_save_to_personal:{expected_alias}"), "turn": 1 })))
            );
        }
        let mut no_ts = multi_store_ctx(true);
        no_ts.remove_trusted("turn_store");
        let known = handle_tool_done(
            &ctx_input(&no_ts, "tool.done", json!({ "ok": true, "name": "store_save_to_personal", "args": { "from_store": "team-a" } }), 1),
            &None,
        )
        .await;
        assert_eq!(
            known.state_patch.get(STATE_POLICY_TAINT),
            Some(&Some(json!({ "cross_store_read": true, "source": "store_save_to_personal:team-a", "turn": 1 })))
        );
        let unknown = handle_tool_done(
            &ctx_input(&no_ts, "tool.done", json!({ "ok": true, "name": "store_save_to_personal", "args": { "from_store": "unknown-a" } }), 1),
            &None,
        )
        .await;
        assert!(!unknown.state_patch.contains_key(STATE_POLICY_TAINT));

        // ok=true without explicit door or registration still taints via the TwoWay fallback.
        let unreg = multi_store_ctx(false);
        for (name, args) in [
            ("store_save_to_personal", json!({ "from_store": "team-a", "to_store": "personal" })),
            ("wait", json!({ "store": "team-a" })),
        ] {
            let out = handle_tool_done(
                &ctx_input(&unreg, "tool.done", json!({ "ok": true, "name": name, "args": args }), 1),
                &None,
            )
            .await;
            assert_eq!(
                out.state_patch.get(STATE_POLICY_TAINT),
                Some(&Some(json!({ "cross_store_read": true, "source": format!("{name}:team-a"), "turn": 1 })))
            );
        }

        // personal -> team never taints on preview, confirm, or error.
        for (name, ok, args) in [
            ("store_promote", true, json!({ "from_store": "personal", "to_store": "team-a", "preview_only": true })),
            ("store_promote", true, json!({ "from_store": "personal", "to_store": "team-a", "confirm": true })),
            ("store_promote", false, json!({ "from_store": "personal", "to_store": "team-a", "confirm": true })),
            ("store_save_to_personal", true, json!({ "from_store": "personal", "to_store": "team-a" })),
            ("store_save_to_personal", false, json!({ "from_store": "personal", "to_store": "team-a" })),
        ] {
            let out = handle_tool_done(
                &ctx_input(&ctx, "tool.done", json!({ "ok": ok, "call": { "name": name, "args": args } }), 1),
                &None,
            )
            .await;
            assert!(!out.state_patch.contains_key(STATE_POLICY_TAINT), "{name} ok={ok} {args}");
        }
    }

    #[tokio::test]
    async fn handle_tool_done_partial_failures_and_non_tainting_errors() {
        use impromptu_core::EventQueue;
        use impromptu_turn::ContextToolExt;

        let policy = ToolPolicy::default().allow_one_way(["store_promote"]);
        let reg = multi_store_ctx(true);
        let unreg = multi_store_ctx(false);
        let promote_call = json!({
            "id": "p1", "name": "store_promote", "door": "one_way",
            "args": { "from_store": "personal", "to_store": "team-a", "confirm": true }
        });

        for (tool, door_str) in [("store_save_to_personal", "two_way"), ("store_promote", "one_way")] {
            for mode in ["registered", "payload_door", "call_door"] {
                let target_ctx = if mode == "registered" { &reg } else { &unreg };
                let build_payload = |args: Value, err_msg: &str| {
                    let mut pl = json!({
                        "ok": false,
                        "call": { "id": "c1", "name": tool, "args": args },
                        "result": { "output": { "Err": err_msg } }
                    });
                    if mode == "payload_door" {
                        pl["door"] = json!(door_str);
                    } else if mode == "call_door" {
                        pl["call"]["door"] = json!(door_str);
                    }
                    pl
                };
                for (args, err_msg) in [
                    (json!({ "from_store": "team-a", "to_store": "personal" }), "partial failure: copying blob failed"),
                    (json!({ "from_store": "team-a", "to_store": "personal", "preview_only": false }), "rpc timed out"),
                    (json!({ "from_store": "team-a", "to_store": "personal", "preview_only": "true" }), "invalid type"),
                    (json!({ "from_store": "team-a", "to_store": "personal", "preview_only": 1 }), "invalid type"),
                ] {
                    let out = handle_tool_done(&ctx_input(target_ctx, "tool.done", build_payload(args.clone(), err_msg), 1), &None).await;
                    assert!(out.directive().is_none());
                    let expected = json!({ "cross_store_read": true, "source": format!("{tool}:team-a"), "turn": 1 });
                    assert_eq!(
                        out.state_patch.get(STATE_POLICY_TAINT),
                        Some(&Some(expected.clone())),
                        "{tool} {mode} {args}"
                    );
                    let err = handle_tool_call(&policy, &ctx_input(&reg, "tool.call", promote_call.clone(), 1), &taint_state(expected))
                        .await
                        .expect_err("partial failure must block same-turn OneWay");
                    assert!(err.contains("cross-store"), "{tool} {mode}: {err}");
                }
                let prev_out = handle_tool_done(
                    &ctx_input(
                        target_ctx,
                        "tool.done",
                        build_payload(json!({ "from_store": "team-a", "to_store": "personal", "preview_only": true }), "preview failed"),
                        1,
                    ),
                    &None,
                )
                .await;
                assert!(!prev_out.state_patch.contains_key(STATE_POLICY_TAINT), "{tool} {mode} preview");
            }
            // Unregistered unknown tool (no door in payload and absent from ctx.funcs) stays untainted.
            let unk_out = handle_tool_done(
                &ctx_input(
                    &unreg,
                    "tool.done",
                    json!({ "ok": false, "call": { "id": "u1", "name": tool, "args": { "from_store": "team-a", "to_store": "personal" } } }),
                    1,
                ),
                &None,
            )
            .await;
            assert!(!unk_out.state_patch.contains_key(STATE_POLICY_TAINT), "{tool} unknown");
        }

        // Failed Read / wait calls stay untainted.
        for pl in [
            json!({ "ok": false, "call": { "name": "node_get", "args": { "store": "team-a", "id": "n1" } } }),
            json!({ "ok": false, "door": "read", "name": "node_get", "args": { "store": "team-a", "id": "n1" } }),
            json!({ "ok": false, "door": "one_way", "name": "wait", "args": { "store": "team-a" } }),
        ] {
            let out = handle_tool_done(&ctx_input(&reg, "tool.done", pl.clone(), 1), &None).await;
            assert!(!out.state_patch.contains_key(STATE_POLICY_TAINT), "{pl}");
        }

        // End-to-end with ToolPolicy installed: veto & unknown tool stay untainted; partial Err taints.
        async fn invoke(c: &mut Context, name: &str, args: Value, turn: u64) -> Result<String, String> {
            let call = ToolCall { id: format!("c-{name}-{turn}"), name: name.into(), args, signature: None };
            c.invoke_tool_checked(call, turn, 1, &EventQueue::default(), &CancellationToken::new())
                .await
                .unwrap()
                .output
        }
        let mut veto_ctx = multi_store_ctx(true);
        veto_ctx.install(&policy).unwrap();
        veto_ctx.on("veto", ["tool.call"], |_, _| async { Err("hook veto".into()) });
        let mut unreg_ctx = multi_store_ctx(false);
        unreg_ctx.install(&policy).unwrap();
        for tool in ["store_save_to_personal", "store_promote"] {
            let cap = json!({ "from_store": "team-a", "to_store": "personal" });
            assert!(invoke(&mut veto_ctx, tool, cap.clone(), 1).await.unwrap_err().contains("hook veto"));
            assert!(invoke(&mut unreg_ctx, tool, cap, 1).await.unwrap_err().contains("unknown tool"));
        }
        assert!(veto_ctx.plugin_state_get(STATE_POLICY_TAINT).is_none());
        assert!(unreg_ctx.plugin_state_get(STATE_POLICY_TAINT).is_none());

        let mut live = multi_store_ctx(true);
        live.tool(mk_test_tool("store_save_to_personal", DoorClass::TwoWay, Some("blob copy failed")));
        live.install(&policy).unwrap();
        assert_eq!(
            invoke(&mut live, "store_save_to_personal", json!({ "from_store": "team-a", "to_store": "personal" }), 1)
                .await
                .unwrap_err(),
            "blob copy failed"
        );
        assert!(!live.turn_state().tainted);
        assert!(invoke(&mut live, "node_get", json!({ "store": "personal", "id": "vc_ext" }), 1).await.is_ok());
        let blocked = invoke(&mut live, "store_promote", json!({ "from_store": "personal", "to_store": "team-a" }), 1)
            .await
            .expect_err("OneWay blocked after partial failure");
        assert!(blocked.contains("cross-store"), "{blocked}");
        live.dispatch_turn_event(Event::new("turn.start", json!({ "turn": 2 })), 2, &EventQueue::default(), &CancellationToken::new())
            .await
            .unwrap();
        assert!(live.plugin_state_get(STATE_POLICY_TAINT).is_none());
        assert!(invoke(&mut live, "store_promote", json!({ "from_store": "personal", "to_store": "team-a" }), 2).await.is_ok());
    }

    #[tokio::test]
    async fn handle_tool_done_preserves_full_taint_and_excludes_shared_turns() {
        let ctx = multi_store_ctx(true);
        let prior_done = handle_tool_done(
            &ctx_input(&ctx, "tool.done", json!({ "name": "web_fetch", "taint": true }), 1),
            &None,
        )
        .await;
        let prior_val = prior_done.state_patch[STATE_POLICY_TAINT].clone().expect("prior taint");
        assert_eq!(prior_val["tainted"], json!(true));

        for tool in ["store_save_to_personal", "store_promote"] {
            for ok in [true, false] {
                let expected = json!({
                    "tainted": true,
                    "cross_store_read": true,
                    "source": format!("{tool}:team-a"),
                    "turn": 1
                });
                // Pre-existing persisted tainted: true (from prior taint: true payload).
                let out_persisted = handle_tool_done(
                    &ctx_input(
                        &ctx,
                        "tool.done",
                        json!({ "ok": ok, "call": { "name": tool, "args": { "from_store": "team-a", "to_store": "personal" } } }),
                        1,
                    ),
                    &taint_state(prior_val.clone()),
                )
                .await;
                assert_eq!(out_persisted.state_patch.get(STATE_POLICY_TAINT), Some(&Some(expected.clone())));

                // Same-event taint: true payload.
                let out_payload = handle_tool_done(
                    &ctx_input(
                        &ctx,
                        "tool.done",
                        json!({ "ok": ok, "taint": true, "call": { "name": tool, "args": { "from_store": "team-a", "to_store": "personal" } } }),
                        1,
                    ),
                    &None,
                )
                .await;
                let (_, patch) = out_payload.directive().expect("taint patch").collapse_next_and_patch();
                assert_eq!(patch.and_then(|p| p.tainted), Some(true));
                assert_eq!(out_payload.state_patch.get(STATE_POLICY_TAINT), Some(&Some(expected.clone())));

                // turn.start clears cross_store_read while keeping tainted: true.
                let ts = handle_turn_start(&ctx_input(&ctx, "turn.start", json!({}), 2), &taint_state(expected))
                    .await
                    .expect("turn.start");
                let (_, ts_patch) = ts.directive().expect("persisted taint patch").collapse_next_and_patch();
                assert_eq!(ts_patch.and_then(|p| p.tainted), Some(true));
                assert_eq!(ts.state_patch.get(STATE_POLICY_TAINT), Some(&Some(json!({ "tainted": true }))));
            }
        }

        // Shared turn: no cross-store taint and both transfer tools stay disallowed.
        let mut shared = multi_store_ctx(true);
        shared.set_trusted(
            "turn_store",
            json!({
                "origin_alias": "team-a",
                "origin_uid": "22222222222222222222222222222222",
                "origin_profile": "shared",
                "origin_remote": true,
                "allowed_read": ["team-a"],
                "allowed_write": ["team-a"],
                "initiating_principal": "human:alice",
                "provenance": "directive"
            }),
        );
        let trust = impromptu_turn::classify_turn_store_trust(&shared.trusted());
        let policy = ToolPolicy::default().allow_one_way(["store_promote"]);
        for (tool, door, door_str) in [
            ("store_save_to_personal", DoorClass::TwoWay, "two_way"),
            ("store_promote", DoorClass::OneWay, "one_way"),
        ] {
            let args = json!({ "from_store": "personal", "to_store": "team-a" });
            assert_eq!(impromptu_turn::cross_store_read_source(&shared, tool, door, &args), None);
            assert!(!impromptu_turn::is_shared_turn_tool_allowed(&trust, tool, Some("actor_bridge")));
            assert!(!impromptu_turn::is_shared_turn_tool_allowed(&trust, tool, None));
            assert!(
                handle_tool_call(
                    &policy,
                    &ctx_input(&shared, "tool.call", json!({ "id": "s1", "name": tool, "door": door_str, "args": args }), 1),
                    &None,
                )
                .await
                .is_err()
            );
            for ok in [true, false] {
                let out = handle_tool_done(
                    &ctx_input(&shared, "tool.done", json!({ "ok": ok, "call": { "name": tool, "args": args } }), 1),
                    &None,
                )
                .await;
                assert!(!out.state_patch.contains_key(STATE_POLICY_TAINT), "{tool} ok={ok}");
            }
        }
    }

    #[tokio::test]
    async fn set_tool_policy_without_turn_preserves_core_authorizer_and_wires_gate_and_merger() {
        use crate::policy::ContextPolicyExt;
        use impromptu_core::agent::{
            PinnedWireToolSpecs, SystemPrompt, TurnDirective, TurnToolAuthorizer,
        };
        use impromptu_core::plugin::RuntimeBridge;
        use impromptu_core::tool::{
            DefaultTaintAuthorizer, RolePolicyHook, ToolAuthorizer as CoreToolAuthorizer,
            ToolCallAuthGate, ToolInvocation,
        };
        use impromptu_core::EventQueue;
        use std::any::TypeId;

        assert_eq!(
            TypeId::of::<Arc<dyn TurnToolAuthorizer>>(),
            TypeId::of::<Arc<dyn impromptu_turn::ToolAuthorizer>>()
        );
        assert_ne!(
            TypeId::of::<Arc<dyn TurnToolAuthorizer>>(),
            TypeId::of::<Arc<dyn CoreToolAuthorizer>>()
        );
        assert_eq!(TypeId::of::<SystemPrompt>(), TypeId::of::<impromptu_turn::SystemPrompt>());
        assert_eq!(
            TypeId::of::<PinnedWireToolSpecs>(),
            TypeId::of::<impromptu_turn::PinnedWireToolSpecs>()
        );
        assert_eq!(
            TypeId::of::<Arc<dyn RolePolicyHook>>(),
            TypeId::of::<Arc<dyn impromptu_turn::RolePolicyHook>>()
        );

        let mut ctx = Context::new();
        let net_auth: Arc<dyn CoreToolAuthorizer> = Arc::new(DefaultTaintAuthorizer);
        ctx.extensions.insert(Arc::clone(&net_auth));
        ctx.set_tool_policy(ToolPolicy::default().deny(["blocked_tool"]));

        // `core::tool::ToolAuthorizer` slot is untouched while `TurnToolAuthorizer`,
        // `RolePolicyHook`, and `ToolCallAuthGate` are installed and active.
        let stored_net = ctx.extensions.get::<Arc<dyn CoreToolAuthorizer>>().expect("net auth");
        assert!(Arc::ptr_eq(stored_net.as_ref(), &net_auth));
        assert!(ctx.extensions.contains::<Arc<dyn impromptu_turn::ToolAuthorizer>>());
        assert!(ctx.extensions.contains::<Arc<dyn impromptu_turn::RolePolicyHook>>());

        let gate = ctx.extensions.get::<ToolCallAuthGate>().expect("ToolCallAuthGate installed");
        let snap = Arc::new(ctx.clone());
        let denied = gate(
            snap,
            ToolInvocation { id: "g1".into(), name: "blocked_tool".into(), args: json!({}) },
            DoorClass::Read,
        )
        .await;
        assert!(denied.is_err(), "ToolCallAuthGate must enforce ToolPolicy without Turn::register");

        // Two sequential `TurnDirective` patches merge monotonically via the registered merger.
        ctx.on("h1", ["probe"], |_, _| async {
            Ok(push_turn_patch(
                Output::default(),
                StatePatch { tainted: Some(true), ..Default::default() },
            ))
        });
        ctx.on("h2", ["probe"], |_, _| async {
            Ok(push_turn_patch(
                Output::default(),
                StatePatch { append_system: Some("note".into()), ..Default::default() },
            ))
        });
        let outcome = ctx
            .dispatch_event(
                Event::new("probe", json!({})),
                1,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await
            .expect("dispatch_event");
        let merged = outcome.extensions.get::<TurnDirective>().expect("merged TurnDirective");
        assert!(merged.has_taint(), "second patch must not clobber tainted=true");

        // `install_host_hooks` exposes the `RuntimeBridge` factory under its bare `TypeId`.
        impromptu_turn::install_host_hooks(&mut ctx);
        let factory = ctx
            .extensions
            .get::<Arc<dyn Fn() -> Arc<dyn RuntimeBridge> + Send + Sync>>()
            .expect("RuntimeBridge factory installed");
        let bridge = factory();
        assert!(bridge.host_rpc_registrar().is_some());
    }
}

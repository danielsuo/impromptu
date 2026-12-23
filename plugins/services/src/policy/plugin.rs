use super::{
    anti_circumvention_denial, allows_tool_patterns, any_rule_denies_access,
    extract_tool_resource_access, glob_match, ToolPolicy, STATE_ELEV_NODES_GLOB,
    STATE_POLICY_TAINT, TOOL_POLICY_EVENTS, TOOL_POLICY_NAME,
};
use impromptu_turn::{DoorClass, InputTurnExt, OutputTurnExt, StatePatch, ToolCall};
use impromptu_core::{Input, Output, StateFn};
use serde_json::{json, Value};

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

async fn read_persisted_taint(state: &Option<StateFn>) -> bool {
    let Some(ref sf) = state else {
        return false;
    };
    if let Ok(Some(v)) = sf(STATE_POLICY_TAINT.to_string()).await {
        return v.as_bool() == Some(true)
            || v.get("tainted").and_then(Value::as_bool) == Some(true);
    }
    false
}

async fn handle_turn_start(inp: &Input, state: &Option<StateFn>) -> Result<Output, String> {
    let payload_tainted =
        inp.event.payload.get("tainted").and_then(Value::as_bool).unwrap_or(false);
    let prior_tainted = read_persisted_taint(state).await;
    let mut app = inp.turn_state();
    if payload_tainted || prior_tainted || app.tainted {
        app.tainted = true;
        let mut out = Output::default().with_patch(StatePatch {
            tainted: Some(true),
            ..Default::default()
        });
        out.state_patch.insert(
            STATE_POLICY_TAINT.to_string(),
            Some(json!({"tainted": true})),
        );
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
    let Ok(Some(node_val)) = sf(key).await else {
        return Ok(false);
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
    if let Some(ref res) = extract_tool_resource_access(tc) {
        if any_rule_denies_access(&policy.deny_resources, &tc.name, res) {
            return Err(anti_circumvention_denial(&format!(
                "tool '{}' resource blocked by policy deny_resources",
                tc.name
            )));
        }
    }
    Ok(true)
}

async fn handle_tool_call(
    policy: &ToolPolicy,
    inp: &Input,
    state: &Option<StateFn>,
) -> Result<Output, String> {
    let persisted_taint = read_persisted_taint(state).await;
    let mut app = inp.turn_state();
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
    if check_tool_elevation(policy, state, inp, name, &tc, app.tainted).await? {
        return Ok(Output::default());
    }
    // Avoid double interactive confirmation or judge calls when `ToolAuthorizer` is also installed
    // on the live `Context` (`authorize_and_prepare_tool` already runs `ToolAuthorizer::check_call`).
    let mut check_policy = policy.clone();
    if inp.ctx().is_some_and(|c| {
        c.extensions
            .get::<std::sync::Arc<dyn impromptu_turn::ToolAuthorizer>>()
            .is_some()
    }) || (inp.ctx().is_some() && check_policy.confirm_one_way.is_some())
    {
        check_policy.require_one_way_confirmation = false;
        check_policy.confirm_one_way = None;
        check_policy.auto_mode.enabled = false;
        check_policy.auto_mode_judge = None;
    }
    check_policy.check_call_with_door(&app, &tc, door).await?;
    Ok(Output::default())
}

fn handle_tool_done(inp: &Input) -> Output {
    let taints = inp.event.payload.get("taint").and_then(Value::as_bool).unwrap_or(false)
        || inp.event.payload.get("untrusted").and_then(Value::as_bool).unwrap_or(false);
    if !taints {
        return Output::default();
    }
    let src = inp
        .event
        .payload
        .get("name")
        .or_else(|| inp.event.payload.get("call").and_then(|c| c.get("name")))
        .and_then(Value::as_str)
        .unwrap_or("tool");
    let mut out = Output::default().with_patch(StatePatch {
        tainted: Some(true),
        ..Default::default()
    });
    out.state_patch.insert(
        STATE_POLICY_TAINT.to_string(),
        Some(json!({"tainted": true, "source": src})),
    );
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
                            "tool.done" => Ok(handle_tool_done(&inp)),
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

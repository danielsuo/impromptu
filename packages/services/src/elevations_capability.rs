//! Agent-scope [`Elevations`] capability group (`impl impromptu_core::Plugin`) exposing
//! `elevation_request`, `elevation_drop`, `elevation_list`, and periodic trusted-clock
//! `cron.tick` expiry sweeping over [`super::Elevation`].

use super::{
    drop_elevation, list_elevations, normalize_role_name, set_self_serve_groups,
    submit_elevation_request, sweep_expired_elevations, validate_token, AodElevationRequest,
    ElevationStatus, ElevationsConfig, OneShotDelegation, PowerGroup, ELEVATIONS_NAME,
    ELEVATION_DROP_TOOL, ELEVATION_LIST_TOOL, ELEVATION_REQUEST_TOOL, EVENT_CRON_TICK,
};
use crate::policy::is_effectively_tainted;
use crate::rbac::TrustedContext;
use crate::services::{resolve_turn_store, resolve_turn_trusted_context, ResolvedTurnStore};
use impromptu_core::{Context, Func, Input, Output, Plugin};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::{annotate_contract, EntityScope, PluginContractMeta};
use impromptu_core::contracts::ContextContractExt;
use impromptu_core::agent::model::read_turn_state;
use impromptu_core::tool::{DoorClass, FuncToolExt};
use impromptu_core::state::{
    check_turn_store_access, redact_uri_passwords_in_text, Caller, StoreAccessKind, StoreBackend,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

const ELEVATIONS_SWEEP_FUNC: &str = "elevations.expiry_sweep";

/// Optional deterministic clock override for [`Elevations`] (defaults to [`Store::now_ms`]).
pub type ElevationClock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElevationRequestToolArgs {
    #[serde(default)]
    store: Option<String>,
    power_group: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
    reason: String,
    request_message_id: Option<String>,
    ttl_ms: Option<i64>,
    target_agent: Option<String>,
    target_host: Option<String>,
    action: Option<String>,
}

impl ElevationRequestToolArgs {
    fn into_request(self) -> Result<AodElevationRequest, String> {
        let one_shot = match (self.target_agent, self.target_host, self.action) {
            (None, None, None) => None,
            (Some(target_agent), Some(target_host), Some(action)) => Some(OneShotDelegation {
                target_agent,
                target_host,
                action,
            }),
            _ => {
                return Err(
                    "one-shot delegation requires target_agent, target_host, and action together"
                        .into(),
                );
            }
        };
        let power_group = self.power_group.as_deref().map(PowerGroup::parse_key).transpose()?;
        Ok(AodElevationRequest {
            power_group,
            scopes: self.scopes,
            reason: self.reason,
            request_message_id: self.request_message_id,
            ttl_ms: self.ttl_ms,
            one_shot,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElevationDropToolArgs {
    #[serde(default)]
    store: Option<String>,
    elevation_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElevationListToolArgs {
    #[serde(default)]
    store: Option<String>,
    #[serde(default)]
    status: Option<String>,
}

/// Agent-scope Access-on-Demand capability group registering `elevation_request`,
/// `elevation_drop`, `elevation_list`, and periodic `cron.tick` expiry sweeping.
#[derive(Clone)]
pub struct Elevations {
    store: Arc<dyn StoreBackend>,
    context: TrustedContext,
    actor_role: Option<String>,
    config: ElevationsConfig,
    clock: Option<ElevationClock>,
}

impl Elevations {
    pub fn new(store: impl Into<Arc<dyn StoreBackend>>, context: TrustedContext) -> Self {
        Self {
            store: store.into(),
            context,
            actor_role: None,
            config: ElevationsConfig::default(),
            clock: None,
        }
    }

    pub fn try_new(
        store: impl Into<Arc<dyn StoreBackend>>,
        context: TrustedContext,
        config: ElevationsConfig,
    ) -> Result<Self, String> {
        Ok(Self {
            store: store.into(),
            context,
            actor_role: None,
            config: config.validate()?,
            clock: None,
        })
    }

    pub fn from_config_path(
        store: impl Into<Arc<dyn StoreBackend>>,
        context: TrustedContext,
        config_path: Option<&Path>,
    ) -> Result<Self, String> {
        Self::try_new(store, context, ElevationsConfig::from_config_path(config_path)?)
    }

    pub fn with_actor_role(mut self, role: impl AsRef<str>) -> Result<Self, String> {
        self.actor_role = Some(normalize_role_name(role.as_ref())?);
        Ok(self)
    }

    pub fn with_clock(mut self, clock: ElevationClock) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn config(&self) -> &ElevationsConfig {
        &self.config
    }

    /// Replaces in-memory `self_serve_groups` and persists `policy:elevations` iff `caller` is an
    /// untainted human `Owner` directive.
    pub fn update_self_serve_groups<I, S>(
        &mut self,
        caller: &TrustedContext,
        tainted: bool,
        groups: I,
    ) -> Result<&BTreeSet<String>, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let next =
            set_self_serve_groups(self.store.as_ref(), caller, tainted, groups, self.now_ms())?;
        self.config.self_serve_groups = next;
        Ok(&self.config.self_serve_groups)
    }

    fn now_ms(&self) -> i64 {
        self.now_ms_for(self.store.as_ref())
    }

    fn now_ms_for(&self, store: &dyn StoreBackend) -> i64 {
        self.clock.as_ref().map_or_else(|| store.now_ms(), |f| f())
    }

    fn resolve_target(
        &self,
        ctx: Option<&Context>,
        store_arg: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<ResolvedTurnStore, String> {
        let fallback_caller = Caller::raw(self.context.acting_principal());
        resolve_turn_store(ctx, store_arg, Some(&self.store), &fallback_caller, access)
    }

    fn resolve_target_and_context(
        &self,
        ctx: Option<&Context>,
        store_arg: Option<&str>,
        access: StoreAccessKind,
    ) -> Result<(ResolvedTurnStore, TrustedContext), String> {
        let resolved = self.resolve_target(ctx, store_arg, access)?;
        let tctx = resolve_turn_trusted_context(&resolved, Some(&self.context)).ok_or_else(|| {
            format!("permission denied: missing trusted context for store '{}'", resolved.alias)
        })?;
        Ok((resolved, tctx))
    }
}

fn input_is_tainted(inp: &Input) -> bool {
    inp.ctx().is_some_and(|c| is_effectively_tainted(&read_turn_state(c)))
        || inp.event.meta.get("tainted").and_then(Value::as_bool) == Some(true)
}

fn build_elevation_request_tool(elev: Elevations) -> Func {
    let schema = json!({
        "name": ELEVATION_REQUEST_TOOL,
        "description": "Request a time-boxed, message-cited Access-on-Demand elevation (self-serve for configured lead groups, pending human-owner approval otherwise) or grant a single-use <=30m (target_agent, target_host, action) delegation.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["reason"],
            "properties": {
                "store": {
                    "type": ["string", "null"],
                    "description": "Optional Store attachment alias (defaults to the active turn's origin Store)."
                },
                "power_group": {
                    "type": ["string", "null"],
                    "description": "Target power group (required for standard requests; defaults to 'ops_deploy' for one-shot delegations)."
                },
                "scopes": {
                    "type": "array",
                    "items": { "type": "string" },
                    "default": [],
                    "description": "Optional tool or scope names narrowing the power group."
                },
                "reason": {
                    "type": "string",
                    "description": "Concise justification matching the cited request message."
                },
                "request_message_id": {
                    "type": ["string", "null"],
                    "description": "Store message node ID citing the request (required on standard elevations; optional on one-shot delegations)."
                },
                "ttl_ms": {
                    "type": ["integer", "null"],
                    "description": "Requested duration in ms (1..=14400000 for standard elevations; 1..=1800000 for one-shot delegations)."
                },
                "target_agent": {
                    "type": ["string", "null"],
                    "description": "Optional target agent principal receiving a single-use delegation (must be paired with target_host and action)."
                },
                "target_host": {
                    "type": ["string", "null"],
                    "description": "Target host identifier for a single-use delegation (required with target_agent)."
                },
                "action": {
                    "type": ["string", "null"],
                    "description": "Authorized single-use action name (required with target_agent)."
                }
            }
        }
    });
    Func::tool(schema, move |inp| {
        let elev = elev.clone();
        async move {
            let tainted = input_is_tainted(&inp);
            let args: ElevationRequestToolArgs = serde_json::from_value(inp.event.payload.clone())
                .map_err(|e| {
                    format!(
                        "invalid {ELEVATION_REQUEST_TOOL} args: {}",
                        redact_uri_passwords_in_text(&e.to_string())
                    )
                })?;
            let (resolved, tctx) = elev.resolve_target_and_context(
                inp.ctx(),
                args.store.as_deref(),
                StoreAccessKind::Write,
            )?;
            let actor_role = match resolved.role.as_deref() {
                Some(r) => Some(normalize_role_name(r)?),
                None if resolved.primary => elev.actor_role.clone(),
                None => None,
            };
            let rec = submit_elevation_request(
                resolved.store.as_ref(),
                &tctx,
                tainted,
                actor_role.as_deref(),
                &elev.config,
                args.into_request()?,
                elev.now_ms_for(resolved.store.as_ref()),
            )?;
            serde_json::to_string_pretty(&rec).map(Output::text).map_err(|e| e.to_string())
        }
    })
    .with_door(DoorClass::TwoWay)
}

fn build_elevation_drop_tool(elev: Elevations) -> Func {
    let schema = json!({
        "name": ELEVATION_DROP_TOOL,
        "description": "Drop an active or pending Access-on-Demand elevation early and record an audit event.",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "required": ["elevation_id"],
            "properties": {
                "store": {
                    "type": ["string", "null"],
                    "description": "Optional Store attachment alias (defaults to the active turn's origin Store)."
                },
                "elevation_id": {
                    "type": "string",
                    "description": "Elevation ID (e.g. 'el-1') to drop."
                },
                "reason": {
                    "type": ["string", "null"],
                    "description": "Optional reason for dropping the elevation early."
                }
            }
        }
    });
    Func::tool(schema, move |inp| {
        let elev = elev.clone();
        async move {
            if input_is_tainted(&inp) {
                return Err("permission denied: tainted turn cannot drop elevations".into());
            }
            let args: ElevationDropToolArgs = serde_json::from_value(inp.event.payload.clone())
                .map_err(|e| {
                    format!(
                        "invalid {ELEVATION_DROP_TOOL} args: {}",
                        redact_uri_passwords_in_text(&e.to_string())
                    )
                })?;
            let (resolved, tctx) = elev.resolve_target_and_context(
                inp.ctx(),
                args.store.as_deref(),
                StoreAccessKind::Write,
            )?;
            let id = validate_token("elevation_id", &args.elevation_id)?;
            let reason = args.reason.as_deref().unwrap_or("");
            let rec = drop_elevation(
                resolved.store.as_ref(),
                &tctx,
                id,
                reason,
                elev.now_ms_for(resolved.store.as_ref()),
            )?;
            serde_json::to_string_pretty(&rec).map(Output::text).map_err(|e| e.to_string())
        }
    })
    .with_door(DoorClass::TwoWay)
}

fn build_elevation_list_tool(elev: Elevations) -> Func {
    let schema = json!({
        "name": ELEVATION_LIST_TOOL,
        "description": "List Access-on-Demand elevations from Store, optionally filtered by status ('pending', 'active', 'dropped', 'expired').",
        "parameters": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "store": {
                    "type": ["string", "null"],
                    "description": "Optional Store attachment alias (defaults to the active turn's origin Store)."
                },
                "status": {
                    "type": ["string", "null"],
                    "description": "Optional status filter ('pending', 'active', 'dropped', 'expired')."
                }
            }
        }
    });
    Func::tool(schema, move |inp| {
        let elev = elev.clone();
        async move {
            let args: ElevationListToolArgs = serde_json::from_value(inp.event.payload.clone())
                .map_err(|e| {
                    format!(
                        "invalid {ELEVATION_LIST_TOOL} args: {}",
                        redact_uri_passwords_in_text(&e.to_string())
                    )
                })?;
            let resolved =
                elev.resolve_target(inp.ctx(), args.store.as_deref(), StoreAccessKind::Read)?;
            let filter = args.status.as_deref().map(ElevationStatus::parse).transpose()?;
            let rows = list_elevations(resolved.store.as_ref(), filter, elev.now_ms_for(resolved.store.as_ref()))?;
            let body = json!({ "count": rows.len(), "elevations": rows });
            serde_json::to_string_pretty(&body).map(Output::text).map_err(|e| e.to_string())
        }
    })
    .with_door(DoorClass::Read)
}

fn build_expiry_sweep_func(elev: Elevations) -> Func {
    // Always use trusted `elev.now_ms()` — never untrusted `cron.tick` event payload fields.
    annotate_contract(
        Func::on(ELEVATIONS_SWEEP_FUNC, [EVENT_CRON_TICK], move |inp, _| {
            let elev = elev.clone();
            async move {
                let resolved = elev.resolve_target(inp.ctx(), None, StoreAccessKind::Read)?;
                let trusted = inp.ctx().map(impromptu_core::tool::TrustedConfig::get_from);
                if resolved.read_only
                    || check_turn_store_access(
                        &resolved.alias,
                        resolved.scope.as_ref(),
                        trusted.as_deref(),
                        resolved.read_only,
                        StoreAccessKind::Write,
                    )
                    .is_err()
                {
                    return Ok(Output::default());
                }
                sweep_expired_elevations(resolved.store.as_ref(), elev.now_ms_for(resolved.store.as_ref()))?;
                Ok(Output::default())
            }
        }),
        "Expire elapsed active Access-on-Demand elevations on cron.tick.",
        &[],
        &[],
        &[],
        &["store://"],
    )
}

impl Plugin for Elevations {
    fn name(&self) -> &str {
        ELEVATIONS_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.funcs.retain(|f| {
            !matches!(
                f.name.as_str(),
                ELEVATION_REQUEST_TOOL
                    | ELEVATION_DROP_TOOL
                    | ELEVATION_LIST_TOOL
                    | ELEVATIONS_SWEEP_FUNC
            )
        });
        if !self.config.enabled {
            return Ok(());
        }
        ctx.declare_plugin_contract(
            PluginContractMeta::new(ELEVATIONS_NAME, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary("impromptu-rbac")
                .requires(&["store://"])
                .on(&[EVENT_CRON_TICK]),
        );
        ctx.func(build_elevation_request_tool(self.clone()));
        ctx.func(build_elevation_drop_tool(self.clone()));
        ctx.func(build_elevation_list_tool(self.clone()));
        ctx.func(build_expiry_sweep_func(self.clone()));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::Store;
    use crate::elevations::{
        approve_elevation, eval_rbac_runtime_allow_at, RuntimeAllowDenialKind, RuntimeAllowEval,
    };
    use crate::policy::RuntimeGrantQuery;
    use crate::rbac::StoreRoster;
    use crate::tool_access::{
        grant_tool_access, new_session_grant_cache, GrantToolAccessReq, ToolGrantEffect,
    };
    use impromptu_core::{CancellationToken, Event};
    use impromptu_core::state::NodePutReq;
    use impromptu_store::{human_caller, in_memory_store, DEFAULT_STORE_ALIAS};
    use impromptu_core::agent::{ToolCall, TurnState};
    use impromptu_turn::ContextTurnExt;

    const NOW_MS: i64 = 1_700_000_000_000;

    fn state_with_pending(tainted: bool, pending: Option<Value>) -> TurnState {
        let mut st = TurnState { tainted, ..Default::default() };
        if let Some(val) = pending {
            st.plugin_state.insert("computer.taint_pending".into(), val);
        }
        st
    }

    fn seed_msg(store: &Store, id: &str) {
        store
            .node_put(
                &Caller::new("agent:lead"),
                NodePutReq {
                    id: Some(id.into()),
                    tags: vec!["message".into()],
                    body: json!({"body": "requested elevation"}),
                    expected_version: None,
                },
            )
            .expect("seed message");
    }

    fn mk_call(name: &str) -> ToolCall {
        ToolCall { id: "c1".into(), name: name.into(), args: json!({}), signature: None }
    }

    async fn invoke_tool(ctx: &Context, name: &str, args: Value) -> Result<Value, String> {
        let func = ctx.funcs.iter().find(|f| f.name == name).expect("registered tool");
        let snap = ctx.light_snapshot(&CancellationToken::new());
        let inp = Input::new("", Event::new("tool", args), 1).with_ctx(snap);
        let out = func.invoke(inp, ctx.state_fn()).await?;
        serde_json::from_str(out.as_text().expect("text output")).map_err(|e| e.to_string())
    }

    #[test]
    fn eval_rbac_runtime_allow_blocks_non_read_on_pending_taint_but_allows_read() {
        let store = in_memory_store();
        store.seed_owner("human:owner").unwrap();
        seed_msg(&store, "msg-1");
        let tenancy = StoreRoster::solo("human:alice");
        let owner = TrustedContext::for_turn("human:alice", "human:alice", None, false, tenancy.clone());
        let lead = TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy);

        let req = submit_elevation_request(
            &store,
            &lead,
            false,
            Some("lead"),
            &ElevationsConfig::default(),
            AodElevationRequest {
                power_group: Some(PowerGroup::ShellAndFiles),
                scopes: Vec::new(),
                reason: "inspect and edit".into(),
                request_message_id: Some("msg-1".into()),
                ttl_ms: Some(60_000),
                one_shot: None,
            },
            NOW_MS,
        )
        .expect("submit elevation");
        approve_elevation(&store, &owner, &req.id, NOW_MS).expect("approve elevation");

        grant_tool_access(
            &store,
            &human_caller(),
            GrantToolAccessReq {
                principal: "agent:lead".into(),
                scope: "tool:custom_write".into(),
                effect: Some(ToolGrantEffect::Allow),
                one_shot: true,
                ..Default::default()
            },
        )
        .expect("grant one-shot");

        let read_call = mk_call("read_file");
        let edit_call = mk_call("edit_file");
        let shell_call = mk_call("run_shell_command");
        let custom_call = mk_call("custom_write");
        let cache = new_session_grant_cache();
        let eval = |app: &TurnState, call: &ToolCall, door: DoorClass, consume: bool| {
            let q = RuntimeGrantQuery { app, call, door, resource: None };
            eval_rbac_runtime_allow_at(
                Some(&store),
                Some((&cache, DEFAULT_STORE_ALIAS)),
                Some(&lead),
                "agent:lead",
                &q,
                NOW_MS,
                consume,
            )
        };

        for pending in [None, Some(json!(false)), Some(json!("true")), Some(json!(1)), Some(Value::Null)] {
            let app = state_with_pending(false, pending.clone());
            assert_eq!(eval(&app, &read_call, DoorClass::Read, false), RuntimeAllowEval::Allowed, "{pending:?}");
            assert_eq!(eval(&app, &edit_call, DoorClass::TwoWay, false), RuntimeAllowEval::Allowed, "{pending:?}");
            assert_eq!(eval(&app, &shell_call, DoorClass::OneWay, false), RuntimeAllowEval::Allowed, "{pending:?}");
        }

        let pending_app = state_with_pending(false, Some(json!(true)));
        let hard_app = state_with_pending(true, None);
        assert_eq!(eval(&pending_app, &read_call, DoorClass::Read, false), RuntimeAllowEval::Allowed);
        assert_eq!(eval(&hard_app, &read_call, DoorClass::Read, false), RuntimeAllowEval::Allowed);
        for (call, door) in [
            (&edit_call, DoorClass::TwoWay),
            (&shell_call, DoorClass::OneWay),
            (&custom_call, DoorClass::TwoWay),
        ] {
            let got = eval(&pending_app, call, door, true);
            let want = eval(&hard_app, call, door, true);
            assert_eq!(got, want, "{} ({door:?})", call.name);
            assert!(matches!(
                got,
                RuntimeAllowEval::Denied { kind: RuntimeAllowDenialKind::TaintedTurn, .. }
            ));
        }
        let untainted_app = state_with_pending(false, None);
        assert_eq!(
            eval(&untainted_app, &custom_call, DoorClass::TwoWay, true),
            RuntimeAllowEval::Allowed,
            "tainted denials must not consume one-shot grant",
        );
        let second = eval(&untainted_app, &custom_call, DoorClass::TwoWay, true);
        assert!(
            matches!(
                second,
                RuntimeAllowEval::Denied {
                    kind: RuntimeAllowDenialKind::NoActiveGrantOrElevation,
                    ..
                }
            ),
            "one-shot grant must be consumed on first untainted allow, got {second:?}",
        );
    }

    #[tokio::test]
    async fn elevation_tools_reject_request_and_drop_on_pending_taint() {
        let store = in_memory_store();
        seed_msg(&store, "msg-2");
        let tenancy = StoreRoster::solo("human:alice");
        let lead = TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy);
        let cfg = ElevationsConfig {
            self_serve_groups: BTreeSet::from(["kanban_writes".into()]),
            ..ElevationsConfig::default()
        };
        let elev = Elevations::try_new(store, lead, cfg)
            .expect("elevations")
            .with_actor_role("lead")
            .expect("lead role")
            .with_clock(Arc::new(|| NOW_MS));

        let mut ctx = Context::new();
        Plugin::register(&elev, &mut ctx).expect("register elevations");

        for pending in [None, Some(json!(false)), Some(json!("true")), Some(json!(1))] {
            ctx.update_turn_state(|s| {
                s.tainted = false;
                match pending.clone() {
                    Some(v) => drop(s.plugin_state.insert("computer.taint_pending".into(), v)),
                    None => drop(s.plugin_state.remove("computer.taint_pending")),
                }
            });
            let snap = ctx.light_snapshot(&CancellationToken::new());
            let inp = Input::new("", Event::new("tool", json!({})), 1).with_ctx(snap);
            assert!(!input_is_tainted(&inp), "expected untainted for {pending:?}");
        }

        // With taint_pending = false, request succeeds and produces an active elevation.
        ctx.update_turn_state(|s| {
            s.plugin_state.insert("computer.taint_pending".into(), json!(false));
        });
        let created = invoke_tool(
            &ctx,
            ELEVATION_REQUEST_TOOL,
            json!({"power_group": "kanban_writes", "reason": "sync", "request_message_id": "msg-2"}),
        )
        .await
        .expect("request allowed when taint_pending=false");
        let elev_id = created["id"].as_str().expect("elevation id").to_string();

        // With taint_pending = true and tainted = false, request and drop fail; read-only list works.
        ctx.update_turn_state(|s| {
            s.plugin_state.insert("computer.taint_pending".into(), json!(true));
        });
        let req_err = invoke_tool(
            &ctx,
            ELEVATION_REQUEST_TOOL,
            json!({"power_group": "kanban_writes", "reason": "blocked", "request_message_id": "msg-2"}),
        )
        .await
        .expect_err("pending taint must block elevation_request");
        assert!(req_err.contains("tainted turn cannot request"), "{req_err}");

        let drop_err = invoke_tool(&ctx, ELEVATION_DROP_TOOL, json!({"elevation_id": elev_id}))
            .await
            .expect_err("pending taint must block elevation_drop");
        assert!(drop_err.contains("tainted turn cannot drop"), "{drop_err}");

        let listed = invoke_tool(&ctx, ELEVATION_LIST_TOOL, json!({}))
            .await
            .expect("read-only elevation_list remains allowed");
        assert_eq!(listed["count"], 1);

        // With taint_pending absent, drop succeeds.
        ctx.update_turn_state(|s| {
            s.plugin_state.remove("computer.taint_pending");
        });
        let dropped = invoke_tool(&ctx, ELEVATION_DROP_TOOL, json!({"elevation_id": elev_id}))
            .await
            .expect("drop allowed when taint_pending absent");
        assert_eq!(dropped["status"], "dropped");
    }
}

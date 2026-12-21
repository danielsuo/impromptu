//! Agent-scope [`Elevations`] capability group (`impl impromptu_core::Plugin`) exposing
//! `elevation_request`, `elevation_drop`, `elevation_list`, and periodic trusted-clock
//! `cron.tick` expiry sweeping over [`super::Elevation`].

use super::{
    drop_elevation, list_elevations, normalize_role_name, set_self_serve_groups,
    submit_elevation_request, sweep_expired_elevations, validate_token, AodElevationRequest,
    ElevationStatus, ElevationsConfig, OneShotDelegation, PowerGroup, ELEVATIONS_NAME,
    ELEVATION_DROP_TOOL, ELEVATION_LIST_TOOL, ELEVATION_REQUEST_TOOL, EVENT_CRON_TICK,
};
use crate::rbac::TrustedContext;
use impromptu_core::{Context, Func, Input, Output, Plugin};
use impromptu_core::contracts::PluginGroupKind;
use impromptu_core::{annotate_contract, EntityScope, PluginContractMeta};
use impromptu_core::contracts::ContextContractExt;
use impromptu_turn::{ContextTurnExt, DoorClass, FuncToolExt};
use impromptu_store::Store;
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
    elevation_id: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ElevationListToolArgs {
    #[serde(default)]
    status: Option<String>,
}

/// Agent-scope Access-on-Demand capability group registering `elevation_request`,
/// `elevation_drop`, `elevation_list`, and periodic `cron.tick` expiry sweeping.
#[derive(Clone)]
pub struct Elevations {
    store: Store,
    context: TrustedContext,
    actor_role: Option<String>,
    config: ElevationsConfig,
    clock: Option<ElevationClock>,
}

impl Elevations {
    pub fn new(store: Store, context: TrustedContext) -> Self {
        Self {
            store,
            context,
            actor_role: None,
            config: ElevationsConfig::default(),
            clock: None,
        }
    }

    pub fn try_new(
        store: Store,
        context: TrustedContext,
        config: ElevationsConfig,
    ) -> Result<Self, String> {
        Ok(Self {
            store,
            context,
            actor_role: None,
            config: config.validate()?,
            clock: None,
        })
    }

    pub fn from_config_path(
        store: Store,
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
        let next = set_self_serve_groups(&self.store, caller, tainted, groups, self.now_ms())?;
        self.config.self_serve_groups = next;
        Ok(&self.config.self_serve_groups)
    }

    fn now_ms(&self) -> i64 {
        self.clock.as_ref().map_or_else(|| self.store.now_ms(), |f| f())
    }
}

fn input_is_tainted(inp: &Input) -> bool {
    inp.ctx().is_some_and(|c| c.turn_state().tainted)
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
            let args: ElevationRequestToolArgs = serde_json::from_value(inp.event.payload)
                .map_err(|e| format!("invalid {ELEVATION_REQUEST_TOOL} args: {e}"))?;
            let rec = submit_elevation_request(
                &elev.store,
                &elev.context,
                tainted,
                elev.actor_role.as_deref(),
                &elev.config,
                args.into_request()?,
                elev.now_ms(),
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
            let args: ElevationDropToolArgs = serde_json::from_value(inp.event.payload)
                .map_err(|e| format!("invalid {ELEVATION_DROP_TOOL} args: {e}"))?;
            let id = validate_token("elevation_id", &args.elevation_id)?;
            let reason = args.reason.as_deref().unwrap_or("");
            let rec = drop_elevation(&elev.store, &elev.context, id, reason, elev.now_ms())?;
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
            let args: ElevationListToolArgs = serde_json::from_value(inp.event.payload)
                .map_err(|e| format!("invalid {ELEVATION_LIST_TOOL} args: {e}"))?;
            let filter = args.status.as_deref().map(ElevationStatus::parse).transpose()?;
            let rows = list_elevations(&elev.store, filter, elev.now_ms())?;
            let body = json!({ "count": rows.len(), "elevations": rows });
            serde_json::to_string_pretty(&body).map(Output::text).map_err(|e| e.to_string())
        }
    })
    .with_door(DoorClass::Read)
}

fn build_expiry_sweep_func(elev: Elevations) -> Func {
    // Always use trusted `elev.now_ms()` — never untrusted `cron.tick` event payload fields.
    annotate_contract(
        Func::on(ELEVATIONS_SWEEP_FUNC, [EVENT_CRON_TICK], move |_, _| {
            let elev = elev.clone();
            async move {
                sweep_expired_elevations(&elev.store, elev.now_ms())?;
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

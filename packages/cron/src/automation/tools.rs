//! Typed `automation.*` tool catalog, `cron/automation_*` RPC registrations, and
//! [`CommandHandler`] wiring for `automation.run_now` (`specs/automations.md` §5.1).

use super::types::{
    AutomationCreateReq, AutomationDeleteReq, AutomationDeleteRes, AutomationGetReq,
    AutomationGetRes, AutomationListReq, AutomationListRes, AutomationPauseReq,
    AutomationResumeReq, AutomationRunNowReq, AutomationRunNowRes, AutomationRunsReq,
    AutomationRunsRes, AutomationUpdateReq, AutomationVersionedRes,
};
use super::{
    AutomationError, RPC_AUTOMATION_CREATE, RPC_AUTOMATION_DELETE, RPC_AUTOMATION_GET,
    RPC_AUTOMATION_LIST, RPC_AUTOMATION_PAUSE, RPC_AUTOMATION_RESUME, RPC_AUTOMATION_RUNS,
    RPC_AUTOMATION_RUN_NOW, RPC_AUTOMATION_UPDATE, TOOL_AUTOMATION_CREATE, TOOL_AUTOMATION_DELETE,
    TOOL_AUTOMATION_GET, TOOL_AUTOMATION_LIST, TOOL_AUTOMATION_PAUSE, TOOL_AUTOMATION_RESUME,
    TOOL_AUTOMATION_RUN_NOW, TOOL_AUTOMATION_UPDATE,
};
use crate::CronRuntime;
use impromptu_core::plugin::PluginBuilder;
use impromptu_core::rpc::{MethodSpec, RpcError};
use impromptu_core::state::{
    resolve_command_backend, AgentCommandResult, Caller, CommandContext, CommandHandler,
    CommandHandlerRegistry,
};
use impromptu_core::tool::{DoorClass, FuncToolExt};
use impromptu_core::{Func, Input, Output, RefFut};
use serde_json::{json, Value};
use std::sync::Arc;

async fn run_blocking_auto<T, F>(f: F) -> Result<T, AutomationError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, AutomationError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AutomationError::Internal(format!("cron worker join: {e}")))?
}

fn to_rpc_err(err: AutomationError) -> RpcError {
    err.to_rpc_error()
}

fn to_json_output<T: serde::Serialize>(val: T) -> Result<Output, String> {
    Ok(Output::text(json!(val).to_string()))
}

/// Typed `cron/automation_*` RPC [`MethodSpec`] entries served by `impromptu-cron`.
pub fn automation_rpc_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<AutomationCreateReq, AutomationVersionedRes>(RPC_AUTOMATION_CREATE),
        MethodSpec::rpc::<Option<AutomationListReq>, AutomationListRes>(RPC_AUTOMATION_LIST),
        MethodSpec::rpc::<AutomationGetReq, AutomationGetRes>(RPC_AUTOMATION_GET),
        MethodSpec::rpc::<AutomationUpdateReq, AutomationVersionedRes>(RPC_AUTOMATION_UPDATE),
        MethodSpec::rpc::<AutomationPauseReq, AutomationVersionedRes>(RPC_AUTOMATION_PAUSE),
        MethodSpec::rpc::<AutomationResumeReq, AutomationVersionedRes>(RPC_AUTOMATION_RESUME),
        MethodSpec::rpc::<AutomationDeleteReq, AutomationDeleteRes>(RPC_AUTOMATION_DELETE),
        MethodSpec::rpc::<AutomationRunNowReq, AutomationRunNowRes>(RPC_AUTOMATION_RUN_NOW),
        MethodSpec::rpc::<AutomationRunsReq, AutomationRunsRes>(RPC_AUTOMATION_RUNS),
    ]
}

/// Registers all `cron/automation_*` RPC methods on `builder`.
pub fn register_automation_rpcs(
    builder: PluginBuilder,
    rt: Arc<CronRuntime>,
) -> PluginBuilder {
    let stop = builder.slot().stop.clone();
    let rt_create = Arc::clone(&rt);
    let rt_list = Arc::clone(&rt);
    let rt_get = Arc::clone(&rt);
    let rt_update = Arc::clone(&rt);
    let rt_pause = Arc::clone(&rt);
    let rt_resume = Arc::clone(&rt);
    let rt_delete = Arc::clone(&rt);
    let rt_run = Arc::clone(&rt);
    let rt_runs = Arc::clone(&rt);

    builder
        .rpc_method(RPC_AUTOMATION_CREATE, move |req: AutomationCreateReq| {
            let rt = Arc::clone(&rt_create);
            async move {
                run_blocking_auto(move || rt.create_automation(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_LIST, move |req: Option<AutomationListReq>| {
            let rt = Arc::clone(&rt_list);
            async move {
                let req = req.unwrap_or_default();
                run_blocking_auto(move || rt.list_automations(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_GET, move |req: AutomationGetReq| {
            let rt = Arc::clone(&rt_get);
            async move {
                run_blocking_auto(move || rt.get_automation(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_UPDATE, move |req: AutomationUpdateReq| {
            let rt = Arc::clone(&rt_update);
            async move {
                run_blocking_auto(move || rt.update_automation(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_PAUSE, move |req: AutomationPauseReq| {
            let rt = Arc::clone(&rt_pause);
            async move {
                run_blocking_auto(move || rt.pause_automation(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_RESUME, move |req: AutomationResumeReq| {
            let rt = Arc::clone(&rt_resume);
            async move {
                run_blocking_auto(move || rt.resume_automation(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_DELETE, move |req: AutomationDeleteReq| {
            let rt = Arc::clone(&rt_delete);
            async move {
                run_blocking_auto(move || rt.delete_automation(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_RUN_NOW, move |req: AutomationRunNowReq| {
            let rt = Arc::clone(&rt_run);
            let cancel = stop.child_token();
            async move {
                rt.run_automation_now(req, cancel)
                    .await
                    .map_err(to_rpc_err)
            }
        })
        .rpc_method(RPC_AUTOMATION_RUNS, move |req: AutomationRunsReq| {
            let rt = Arc::clone(&rt_runs);
            async move {
                run_blocking_auto(move || rt.list_automation_runs(req))
                    .await
                    .map_err(to_rpc_err)
            }
        })
}

/// Builds the 8 typed `automation.*` Chat/agent [`Func`] tools matching `plugin.toml`.
pub fn automation_tool_funcs(rt: Arc<CronRuntime>) -> Vec<Func> {
    let rt_create = Arc::clone(&rt);
    let rt_list = Arc::clone(&rt);
    let rt_get = Arc::clone(&rt);
    let rt_update = Arc::clone(&rt);
    let rt_pause = Arc::clone(&rt);
    let rt_resume = Arc::clone(&rt);
    let rt_delete = Arc::clone(&rt);
    let rt_run = Arc::clone(&rt);

    vec![
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_CREATE,
            "Create a persistent Store-backed automation rule with a trigger source, when predicate, and do callable.",
            DoorClass::TwoWay,
            move |args: AutomationCreateReq, inp: Input| {
                let rt = Arc::clone(&rt_create);
                async move {
                    let res = run_blocking_auto(move || rt.create_automation_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_null_safe_with_door(
            TOOL_AUTOMATION_LIST,
            "List active Store-backed automation rules with optional status, source_kind, query, and cursor pagination.",
            DoorClass::Read,
            move |args: AutomationListReq, inp: Input| {
                let rt = Arc::clone(&rt_list);
                async move {
                    let res = run_blocking_auto(move || rt.list_automations_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_GET,
            "Fetch a Store-backed automation rule by ID, optionally including recent automation_run audit records.",
            DoorClass::Read,
            move |args: AutomationGetReq, inp: Input| {
                let rt = Arc::clone(&rt_get);
                async move {
                    let res = run_blocking_auto(move || rt.get_automation_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_UPDATE,
            "Apply a CAS-guarded partial patch to a Store-backed automation rule.",
            DoorClass::TwoWay,
            move |args: AutomationUpdateReq, inp: Input| {
                let rt = Arc::clone(&rt_update);
                async move {
                    let res = run_blocking_auto(move || rt.update_automation_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_PAUSE,
            "Idempotently pause a Store-backed automation rule.",
            DoorClass::TwoWay,
            move |args: AutomationPauseReq, inp: Input| {
                let rt = Arc::clone(&rt_pause);
                async move {
                    let res = run_blocking_auto(move || rt.pause_automation_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_RESUME,
            "Idempotently resume a Store-backed automation rule, clearing consecutive_failures and next_check_at_ms.",
            DoorClass::TwoWay,
            move |args: AutomationResumeReq, inp: Input| {
                let rt = Arc::clone(&rt_resume);
                async move {
                    let res = run_blocking_auto(move || rt.resume_automation_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_DELETE,
            "Tombstone a Store-backed automation rule while retaining historical automation_run audit nodes.",
            DoorClass::OneWay,
            move |args: AutomationDeleteReq, inp: Input| {
                let rt = Arc::clone(&rt_delete);
                async move {
                    let res = run_blocking_auto(move || rt.delete_automation_for_turn(args, Some(&inp)))
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
        Func::tool_typed_with_door(
            TOOL_AUTOMATION_RUN_NOW,
            "Manually evaluate and run a Store-backed automation rule once, returning its persisted AutomationRun.",
            DoorClass::TwoWay,
            move |args: AutomationRunNowReq, inp: Input| {
                let rt = Arc::clone(&rt_run);
                async move {
                    let cancel = inp
                        .ctx
                        .as_deref()
                        .map(|c| c.cancel.child_token())
                        .unwrap_or_default();
                    let res = rt
                        .run_automation_now_for_turn(args, Some(&inp), cancel)
                        .await
                        .map_err(|e| e.to_string())?;
                    to_json_output(res)
                }
            },
        ),
    ]
}

struct AutomationRunNowCommandHandler {
    runtime: Arc<CronRuntime>,
}

impl CommandHandler for AutomationRunNowCommandHandler {
    fn op(&self) -> &str {
        TOOL_AUTOMATION_RUN_NOW
    }

    fn min_door(&self) -> DoorClass {
        DoorClass::TwoWay
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let req: AutomationRunNowReq = serde_json::from_value(params).map_err(|e| {
                AutomationError::InvalidArguments(format!(
                    "invalid automation.run_now command params: {e}"
                ))
                .to_command_error()
            })?;
            let caller = if ctx.agent_principal.trim().is_empty() {
                Caller::new("cron")
            } else {
                Caller::new(ctx.agent_principal.trim())
            };
            let res = self
                .runtime
                .run_automation_now_on_store(
                    resolve_command_backend(&ctx.store),
                    caller,
                    req,
                    ctx.cancellation.child_token(),
                )
                .await
                .map_err(|e| e.to_command_error())?;
            serde_json::to_value(res).map_err(|e| {
                AutomationError::Internal(format!("encode automation.run_now result: {e}"))
                    .to_command_error()
            })
        })
    }
}

/// Registers the canonical Direct-Store `agent_command` handler for `op = "automation.run_now"`.
pub fn register_automation_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    runtime: Arc<CronRuntime>,
) -> Result<(), String> {
    registry.register(Arc::new(AutomationRunNowCommandHandler { runtime }))
}

//! `agent_command` handlers the lead runs for role pool changes that edit its config file:
//! `role_pool.model` and `role_pool.delete`.
//!
//! Each one verifies that an active human Store `Owner` committed the command. Changes that only touch
//! the Store are committed by the UI as that human instead: the lead's session may not act as them.

use crate::role_pool::{delete_role_pool, set_role_pool_model, RolePoolConfigError};
use impromptu_core::state::{
    is_human_principal, load_and_verify_command_provenance, resolve_command_backend,
    verify_active_human_owner, verify_pinned_one_way_approval, AgentCommandError,
    AgentCommandResult, CommandContext, CommandHandler, CommandHandlerRegistry, PolicyRole,
    StoreBackend, E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::RefFut;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Every op registered by [`register_swarm_command_handlers`].
pub const SWARM_COMMAND_OPS: &[&str] = &["role_pool.model", "role_pool.delete"];

fn err_status(code: &str, status: u16, msg: impl Into<String>) -> AgentCommandError {
    AgentCommandError::new(code, msg).with_details(json!({ "status": status }))
}

fn err_invalid(msg: impl Into<String>) -> AgentCommandError {
    err_status(E_INVALID_COMMAND, 400, msg)
}

fn err_failed(msg: impl Into<String>) -> AgentCommandError {
    err_status(E_HANDLER_FAILED, 500, msg)
}

fn map_pool_err(err: RolePoolConfigError) -> AgentCommandError {
    let status = match &err {
        RolePoolConfigError::Invalid(_) => 400,
        RolePoolConfigError::UnknownRole(_) | RolePoolConfigError::NotFound(_) => 404,
        RolePoolConfigError::Disabled
        | RolePoolConfigError::Standing(_)
        | RolePoolConfigError::ExternalCommandOnly(_)
        | RolePoolConfigError::ReadOnly(_) => 409,
        RolePoolConfigError::Io(_) => 500,
    };
    err_status(E_HANDLER_FAILED, status, err.to_string())
}

fn str_param<'a>(params: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn required_str<'a>(
    params: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a str, AgentCommandError> {
    str_param(params, key).ok_or_else(|| err_invalid(format!("'{key}' is required")))
}

/// Requires an active human Store `Owner` to have committed the command. Agents are never accepted.
fn verify_human_owner(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    op: &str,
    params: &Value,
) -> Result<(), AgentCommandError> {
    let cmd = load_and_verify_command_provenance(store, ctx, op, params)?;
    let owner = cmd.owner.trim();
    if !is_human_principal(owner) {
        return Err(AgentCommandError::new(
            E_APPROVAL_REQUIRED,
            format!("'{op}' requires a human Store Owner (got '{owner}')"),
        ));
    }
    verify_active_human_owner(store, owner)?;
    if ctx.door == DoorClass::OneWay || cmd.door == DoorClass::OneWay {
        verify_pinned_one_way_approval(store, ctx, &cmd, op, params, PolicyRole::Owner)?;
    }
    Ok(())
}

fn run_role_pool(
    params: &Map<String, Value>,
    config_path: Option<&Path>,
    op: &str,
) -> AgentCommandResult {
    let role = required_str(params, "role")?;
    let cfg =
        config_path.ok_or_else(|| err_invalid("this server has no config file to change"))?;
    let to_json = |v: serde_json::Result<Value>| v.map_err(|e| err_failed(e.to_string()));
    let mut out = if op == "role_pool.delete" {
        let upd = delete_role_pool(cfg, &[], role).map_err(map_pool_err)?;
        let mut out = to_json(serde_json::to_value(upd))?;
        out["deleted"] = json!(true);
        out
    } else {
        let upd = set_role_pool_model(cfg, &[], role, required_str(params, "model")?)
            .map_err(map_pool_err)?;
        let pool = json!({
            "role": upd.role,
            "lifecycle": "scoped",
            "effective_model": upd.model,
            "config_writable": true,
            "model_editable": true,
        });
        let mut out = to_json(serde_json::to_value(upd))?;
        out["pool"] = pool;
        out
    };
    out["ok"] = json!(true);
    Ok(out)
}

fn execute_sync(
    store: &dyn StoreBackend,
    ctx: &CommandContext,
    op: &str,
    params: &Value,
    config_path: Option<&Path>,
) -> AgentCommandResult {
    verify_human_owner(store, ctx, op, params)?;
    let obj = params.as_object().ok_or_else(|| err_invalid("params must be a JSON object"))?;
    run_role_pool(obj, config_path, op)
}

struct SwarmCommandHandler {
    op: &'static str,
    config_path: Option<PathBuf>,
}

impl CommandHandler for SwarmCommandHandler {
    fn op(&self) -> &str {
        self.op
    }

    fn min_door(&self) -> DoorClass {
        if self.op.ends_with(".delete") {
            DoorClass::OneWay
        } else {
            DoorClass::TwoWay
        }
    }

    fn execute<'a>(
        &'a self,
        ctx: &'a CommandContext,
        params: Value,
    ) -> RefFut<'a, AgentCommandResult> {
        Box::pin(async move {
            let store = resolve_command_backend(&ctx.store);
            let (ctx, op, config_path) = (ctx.clone(), self.op, self.config_path.clone());
            tokio::task::spawn_blocking(move || {
                execute_sync(store.as_ref(), &ctx, op, &params, config_path.as_deref())
            })
            .await
            .map_err(|e| err_failed(format!("{} worker failed: {e}", self.op)))?
        })
    }
}

/// Registers every [`SWARM_COMMAND_OPS`] handler. `config_path` is the config file that
/// `role_pool.model` and `role_pool.delete` edit.
pub fn register_swarm_command_handlers(
    registry: &mut dyn CommandHandlerRegistry,
    config_path: Option<PathBuf>,
) -> Result<(), String> {
    for &op in SWARM_COMMAND_OPS {
        registry.register(Arc::new(SwarmCommandHandler {
            op,
            config_path: config_path.clone(),
        }))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_core::state::{AgentCommandSpec, Caller, StoreBackendExt};
    use impromptu_store::{in_memory_store, CommitMeta, CommitOp, Handle, Store};
    use tokio_util::sync::CancellationToken;

    async fn run(
        store: &Store,
        cfg: &Path,
        owner: &str,
        cmd_id: &str,
        params: Value,
    ) -> AgentCommandResult {
        let op = "role_pool.model";
        let mut spec =
            AgentCommandSpec::new(cmd_id, Handle::Agent("lead".into()), op, DoorClass::TwoWay);
        spec.params = params.clone();
        store
            .backend()
            .commit_with_meta(
                owner,
                &[],
                &spec.to_commit_ops(owner).unwrap(),
                &CommitMeta::default(),
            )
            .unwrap();
        let ctx = CommandContext {
            store_id: "primary".into(),
            store: Arc::clone(store.backend()),
            agent_id: None,
            agent_name: "lead".into(),
            agent_principal: "agent:lead".into(),
            role: None,
            boot_id: "boot-test".into(),
            command_id: cmd_id.into(),
            op: op.into(),
            door: DoorClass::TwoWay,
            fencing_token: 1,
            client_op_id: None,
            cancellation: CancellationToken::new(),
            now_ms: 1_700_000_000_000,
        };
        SwarmCommandHandler { op, config_path: Some(cfg.to_path_buf()) }.execute(&ctx, params).await
    }

    #[tokio::test]
    async fn role_pool_model_edits_config_only_for_a_human_owner() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        let original = "[swarm.task_dispatch]\nenabled = true\n\n[swarm.pools.worker]\nlifecycle = \"scoped\"\nmodel = \"a/old\"\n";
        std::fs::write(&cfg, original).unwrap();
        let store = in_memory_store();
        store
            .backend()
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["actor".into(), "role:owner".into()],
                    owner: impromptu_store::STORE_PRINCIPAL.into(),
                    body: json!({ "name": "alice" }),
                }],
            )
            .unwrap();
        let params = json!({ "role": "worker", "model": "a/new" });

        let err = run(&store, &cfg, "agent:mallory", "cmd:agent", params.clone()).await.unwrap_err();
        assert_eq!(err.code, E_APPROVAL_REQUIRED);
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), original);

        let out = run(&store, &cfg, "human:alice", "cmd:human", params).await.unwrap();
        assert_eq!(out["pool"]["effective_model"], "a/new");
        assert!(std::fs::read_to_string(&cfg).unwrap().contains("a/new"));

        let err = run(&store, &cfg, "human:alice", "cmd:unknown", json!({ "role": "nope", "model": "a/b" }))
            .await
            .unwrap_err();
        assert_eq!(err.details.unwrap()["status"], 404);
    }
}

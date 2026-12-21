//! Supervisor tool registration and `agent_spawn`/`agent_start`/`agent_stop` argument handlers.

use super::inproc::{caller_principal_from_ctx, ForkedInproc};
use super::launch::clean_opt_list;
use super::types::{
    AgentListArgs, AgentReloadArgs, AgentSendArgs, AgentSpawnArgs, AgentStartArgs, AgentStopArgs,
    ChildSpec,
};
use super::uri::{parse_emit_scheme, parse_target_uri, validate_endpoint_uri, ParsedTargetUri};
use super::{
    SpawnHandle, AGENT_SCHEME, EVENT_AGENT_MESSAGE, EVENT_SPAWN_BEFORE, EVENT_SPAWN_EXITED,
    EVENT_SPAWN_RELOADED, EVENT_SPAWN_STARTED, PROC_SCHEME, STDIO_SCHEME,
};
use crate::process::{opt_trimmed, validate_child_id};
use impromptu_core::{Context, Event, Func, Output};
use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt};
use serde_json::{json, Value};
use std::path::PathBuf;

fn sync_if_parent(h: &SpawnHandle, ctx: Option<&Context>) {
    if let Some(c) = ctx {
        if c.extensions.get::<ForkedInproc>().is_none() {
            h.sync_context(c);
        }
    }
}

pub(super) fn register_spawn_tools(h: &SpawnHandle, ctx: &mut Context) {
    let h1 = h.clone();
    ctx.tool(impromptu_core::annotate_contract(
        Func::tool_typed_with_door::<AgentSpawnArgs, _, _>(
            "agent_spawn",
            "Spawn or register an actor whose topology is inferred from its target URI (inproc://, proc://, stdio://, unix://, http(s)://, ui://, or registered remote scheme).",
            DoorClass::OneWay,
            move |args, inp| {
                let h = h1.clone();
                async move {
                    sync_if_parent(&h, inp.ctx.as_deref());
                    Ok(Output::text(
                        h.tool_spawn_with_ctx(args, inp.ctx.as_deref()).await?.to_string(),
                    ))
                }
            },
        ),
        "",
        &[EVENT_SPAWN_BEFORE, EVENT_SPAWN_STARTED, EVENT_SPAWN_EXITED],
        &[],
        &[],
        &[],
    ));

    let h2 = h.clone();
    ctx.tool(impromptu_core::annotate_contract(
        Func::tool_typed_with_door::<AgentStartArgs, _, _>(
            "agent_start",
            "Start or restart an existing child agent from its saved specification.",
            DoorClass::OneWay,
            move |args, inp| {
                let h = h2.clone();
                async move {
                    sync_if_parent(&h, inp.ctx.as_deref());
                    Ok(Output::text(
                        h.tool_start_with_ctx(args, inp.ctx.as_deref()).await?.to_string(),
                    ))
                }
            },
        ),
        "",
        &[EVENT_SPAWN_BEFORE, EVENT_SPAWN_STARTED],
        &[],
        &[],
        &[],
    ));

    let h3 = h.clone();
    ctx.tool(impromptu_core::annotate_contract(
        Func::tool_typed_with_door::<AgentStopArgs, _, _>(
            "agent_stop",
            "Stop a running child agent gracefully (SIGTERM -> SIGKILL) and optionally delete it.",
            DoorClass::OneWay,
            move |args, _| {
                let h = h3.clone();
                async move { Ok(Output::text(h.tool_stop(args).await?.to_string())) }
            },
        ),
        "",
        &[EVENT_SPAWN_EXITED],
        &[],
        &[],
        &[],
    ));

    let h4 = h.clone();
    ctx.tool(impromptu_core::annotate_contract(
        Func::tool_typed_with_door::<AgentReloadArgs, _, _>(
            "agent_reload",
            "Perform a rolling graceful drain and restart of supervised child agents, preserving specs.",
            DoorClass::OneWay,
            move |args, inp| {
                let h = h4.clone();
                async move {
                    if let Some(ref c) = inp.ctx {
                        h.sync_context(c);
                    }
                    let rep = h.reload(args).await?;
                    let val = serde_json::to_value(rep).map_err(|e| e.to_string())?;
                    Ok(Output::text(val.to_string()))
                }
            },
        ),
        "",
        &[EVENT_SPAWN_RELOADED],
        &[],
        &[],
        &[],
    ));

    register_send_and_list_tools(h, ctx);
}

fn register_send_and_list_tools(h: &SpawnHandle, ctx: &mut Context) {
    let h5 = h.clone();
    ctx.tool(Func::tool_typed::<AgentSendArgs, _, _>(
        "agent_send",
        "Send an event or message to an actor via agent://<principal> or a direct endpoint URI (inproc://, proc://, stdio://, unix://, http(s)://, ui://, ...).",
        move |args, inp| {
            let h = h5.clone();
            async move {
                let raw = args.principal.trim();
                let kind = opt_trimmed(args.kind.as_deref())
                    .unwrap_or_else(|| EVENT_AGENT_MESSAGE.into());
                let sender = caller_principal_from_ctx(inp.ctx.as_deref())
                    .unwrap_or_else(|| h.config().self_principal);
                let target_uri = if raw.contains("://") {
                    validate_endpoint_uri(raw)?
                } else {
                    format!("{AGENT_SCHEME}://{}", validate_child_id(raw)?)
                };
                let ev = Event::new(
                    kind,
                    json!({
                        "from": sender,
                        "to": target_uri,
                        "text": args.text,
                        "data": args.data.unwrap_or(Value::Null),
                        "turn": true,
                    }),
                );
                h.deliver_uri_event_with_ctx(inp.ctx.as_deref(), &target_uri, ev).await?;
                Ok(Output::text(
                    json!({ "ok": true, "target": target_uri, "from": sender }).to_string(),
                ))
            }
        },
    ));

    if !ctx.funcs.iter().any(|f| f.name == "agent_list") {
        let h6 = h.clone();
        ctx.tool(Func::tool_typed::<AgentListArgs, _, _>(
            "agent_list",
            "List child and registered external actors tracked by this Spawn instance.",
            move |args, _| {
                let h = h6.clone();
                async move {
                    let items = h.list(
                        args.scheme.as_deref(),
                        args.include_stopped.unwrap_or(false),
                    );
                    Ok(Output::text(
                        json!({ "agents": items, "count": items.len() }).to_string(),
                    ))
                }
            },
        ));
    }
}

impl SpawnHandle {
    pub async fn tool_spawn(&self, args: AgentSpawnArgs) -> Result<Value, String> {
        self.tool_spawn_with_ctx(args, None).await
    }

    pub async fn tool_spawn_with_ctx(
        &self,
        args: AgentSpawnArgs,
        caller_ctx: Option<&Context>,
    ) -> Result<Value, String> {
        let cfg = self.config();
        let parsed_target = match opt_trimmed(args.target.as_deref()) {
            Some(raw) => Some(parse_target_uri(&raw)?),
            None => None,
        };
        let scheme = match parsed_target.as_ref() {
            Some(pt) => pt.scheme().to_string(),
            None => super::uri::validate_default_scheme(&cfg.default_scheme)?,
        };
        let custom_cmd =
            args.cmd.as_ref().is_some_and(|c| !c.is_empty()) || scheme == STDIO_SCHEME;
        let is_proc = scheme == PROC_SCHEME;
        let role = opt_trimmed(args.role.as_deref()).or_else(|| {
            if !custom_cmd && is_proc {
                Some("worker".into())
            } else {
                None
            }
        });
        if let (Some(ref r), Some(ref ext)) = (&role, &cfg.extension) {
            if !custom_cmd {
                ext.validate_role(r)?;
            }
        }
        let explicit_principal = match opt_trimmed(args.principal.as_deref()) {
            Some(p) => Some(validate_child_id(&p)?),
            None => None,
        };
        let principal = match (&parsed_target, explicit_principal) {
            (
                Some(
                    ParsedTargetUri::Inproc { principal: up, .. }
                    | ParsedTargetUri::Proc { principal: up, .. }
                    | ParsedTargetUri::Agent { principal: up, .. },
                ),
                Some(ep),
            ) => {
                if &ep != up {
                    return Err(format!(
                        "principal '{ep}' conflicts with target URI '{}'",
                        parsed_target.as_ref().expect("Some").as_str()
                    ));
                }
                ep
            }
            (_, Some(ep)) => ep,
            (Some(pt), None) => match pt.inferred_principal() {
                Some(p) => p,
                None => self.next_auto_principal(role.as_deref().unwrap_or("worker"))?,
            },
            (None, None) => self.next_auto_principal(role.as_deref().unwrap_or("worker"))?,
        };
        let target = match parsed_target {
            Some(pt) => pt.as_str().to_string(),
            None => format!("{scheme}://{principal}"),
        };
        let spec = ChildSpec {
            target,
            principal,
            inproc: args.inproc,
            role,
            model: opt_trimmed(args.model.as_deref()),
            system_prompt: opt_trimmed(args.system_prompt.as_deref()),
            skills: clean_opt_list(args.skills),
            tools: clean_opt_list(args.tools),
            prompt: opt_trimmed(args.prompt.as_deref()),
            cmd: clean_opt_list(args.cmd),
            cwd: opt_trimmed(args.cwd.as_deref()).map(PathBuf::from),
            workspace: args.workspace,
            env: args.env.unwrap_or_default(),
            extra_args: Vec::new(),
            keep_alive: args.keep_alive,
            channel: opt_trimmed(args.channel.as_deref()),
            tags: clean_opt_list(args.tags).unwrap_or_default(),
            meta: args.meta.unwrap_or(Value::Null),
            reset_circuit: false,
            detach_on_shutdown: false,
        };
        self.spawn_spec_with_ctx(spec, false, caller_ctx).await
    }

    pub async fn tool_start(&self, args: AgentStartArgs) -> Result<Value, String> {
        self.tool_start_with_ctx(args, None).await
    }

    pub async fn tool_start_with_ctx(
        &self,
        args: AgentStartArgs,
        caller_ctx: Option<&Context>,
    ) -> Result<Value, String> {
        let (principal, uri_from_principal) = if args.principal.trim().contains("://") {
            let parsed = parse_target_uri(&args.principal)?;
            let p = parsed.inferred_principal().ok_or_else(|| {
                format!("cannot infer principal from URI '{}'", parsed.as_str())
            })?;
            (p, Some(parsed.as_str().to_string()))
        } else {
            (validate_child_id(&args.principal)?, None)
        };
        let explicit_target = match opt_trimmed(args.target.as_deref()).or(uri_from_principal) {
            Some(t) => Some(validate_endpoint_uri(&t)?),
            None => None,
        };
        let cfg = self.config();
        let mut base = self.saved_spec(&principal);
        if base.is_none() {
            if let Some(ref ext) = cfg.extension {
                base = ext.load_saved_spec(&principal)?;
            }
        }
        let mut spec = match base {
            Some(s) => s,
            None => {
                let has_boot = opt_trimmed(args.role.as_deref()).is_some()
                    || args.cmd.as_ref().is_some_and(|c| !c.is_empty())
                    || explicit_target
                        .as_deref()
                        .is_some_and(|t| parse_emit_scheme(t).as_deref() == Some(STDIO_SCHEME));
                if !cfg.persistent || !has_boot {
                    return Err(format!(
                        "agent '{principal}' not found (use agent_spawn first)"
                    ));
                }
                let def_scheme = super::uri::validate_default_scheme(&cfg.default_scheme)?;
                ChildSpec {
                    target: explicit_target
                        .clone()
                        .unwrap_or_else(|| format!("{def_scheme}://{principal}")),
                    principal: principal.clone(),
                    ..Default::default()
                }
            }
        };
        apply_start_overrides(&cfg, &principal, &mut spec, args, explicit_target)?;
        self.spawn_spec_with_ctx(spec, false, caller_ctx).await
    }

    pub async fn tool_stop(&self, args: AgentStopArgs) -> Result<Value, String> {
        let principal = if args.principal.trim().contains("://") {
            let pt = parse_target_uri(&args.principal)?;
            pt.inferred_principal()
                .ok_or_else(|| format!("cannot infer principal from URI '{}'", pt.as_str()))?
        } else {
            validate_child_id(&args.principal)?
        };
        let delete = args.delete.unwrap_or(false);
        let reason = opt_trimmed(args.reason.as_deref()).unwrap_or_else(|| "agent_stop".into());
        let res = self.stop_internal(&principal, delete, &reason, false).await;
        if res.is_ok()
            && (delete || !matches!(reason.as_str(), "parent_shutdown" | "idle_page_out"))
        {
            let state_dir = self.config().state_dir;
            crate::checkpoint::remove_checkpoint_for_principal(state_dir.as_deref(), &principal);
        }
        res
    }
}

fn apply_start_overrides(
    cfg: &super::types::SpawnConfig,
    principal: &str,
    spec: &mut ChildSpec,
    args: AgentStartArgs,
    explicit_target: Option<String>,
) -> Result<(), String> {
    if let Some(t) = explicit_target {
        spec.target = t;
    }
    if let Some(ip) = args.inproc {
        spec.inproc = Some(ip);
    }
    if let Some(r) = opt_trimmed(args.role.as_deref()) {
        if let Some(ref ext) = cfg.extension {
            if !spec.is_custom_cmd() && args.cmd.as_ref().is_none_or(Vec::is_empty) {
                ext.validate_role(&r)?;
            }
        }
        spec.role = Some(r);
    }
    if let Some(m) = opt_trimmed(args.model.as_deref()) {
        spec.model = Some(m);
    }
    if let Some(sp) = opt_trimmed(args.system_prompt.as_deref()) {
        spec.system_prompt = Some(sp);
    }
    if let Some(sk) = clean_opt_list(args.skills) {
        spec.skills = Some(sk);
    }
    if let Some(tl) = clean_opt_list(args.tools) {
        spec.tools = Some(tl);
    }
    if let Some(pr) = opt_trimmed(args.prompt.as_deref()) {
        spec.prompt = Some(pr);
    }
    if let Some(c) = clean_opt_list(args.cmd) {
        spec.cmd = Some(c);
    }
    let explicit_cwd = opt_trimmed(args.cwd.as_deref()).map(PathBuf::from);
    if explicit_cwd.is_some() && args.workspace.is_some() {
        return Err(
            "cannot specify both 'cwd' and 'workspace'; pass either an existing directory or an explicit workspace request"
                .into(),
        );
    }
    if let Some(cwd) = explicit_cwd {
        spec.cwd = Some(cwd);
        spec.workspace = None;
    } else if let Some(ws) = args.workspace {
        spec.cwd = None;
        spec.workspace = Some(ws);
    }
    if let Some(env) = args.env {
        for (k, v) in env {
            spec.env.insert(k, v);
        }
    }
    if let Some(ka) = args.keep_alive {
        spec.keep_alive = Some(ka);
    }
    if let Some(ch) = opt_trimmed(args.channel.as_deref()) {
        spec.channel = Some(ch);
    }
    let eff_scheme = spec.scheme().unwrap_or_else(|| cfg.default_scheme.clone());
    if !spec.is_custom_cmd() && eff_scheme == PROC_SCHEME && spec.role.is_none() {
        return Err(format!("cannot start agent '{principal}': missing role in spec"));
    }
    spec.reset_circuit = args.reset_circuit.unwrap_or(false);
    Ok(())
}

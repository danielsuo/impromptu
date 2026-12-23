//! Topology resolution, workspace provisioning, and remote/inproc launch orchestration for `Spawn`.

use super::inproc::{
    caller_principal_from_ctx_ref, ctx_spawn_depth, enforce_parent_jail_containment, InprocLaunch,
};
use super::proc_launch::ProcessOverrides;
use super::types::{
    clamp_opt_effort, intersect_opt_peers, normalize_opt_allowed_peers, read_trusted_allowed_peers,
    read_trusted_effort, ChildSpec, ProvisionedWorkspace, RemoteHandle, RemoteTransport,
    SpawnConfig, SpawnWorkspace,
};
use super::uri::{
    parse_emit_scheme, parse_target_uri, validate_default_scheme, validate_endpoint_uri,
    InprocOptions, InprocWorkspaceMode, ParsedTargetUri, PartialInprocOptions,
};
use super::{
    ActiveRuntime, ExternalEntry, ManagedEntry, SpawnHandle, AGENT_SCHEME, EVENT_SPAWN_BEFORE,
    EVENT_SPAWN_STARTED, INPROC_SCHEME, PROC_SCHEME, STDIO_SCHEME, TOOL_WORKSPACE_CREATE,
    UNIX_SCHEME,
};
use crate::process::{now_epoch_ms, opt_trimmed, validate_child_id};
use impromptu_core::{lock_or_recover, Context, Event, EventQueue};
use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, ToolCall};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) enum ResolvedTopology {
    Inproc(InprocOptions),
    Proc,
    Stdio { program: String, args: Vec<String> },
    Remote(Arc<dyn RemoteTransport>),
    External,
}

struct BeforeStageCtx<'a> {
    cfg: &'a SpawnConfig,
    spec: &'a mut ChildSpec,
    parsed: &'a mut ParsedTargetUri,
    topology: &'a mut ResolvedTopology,
    parent_depth: u32,
    child_depth: u32,
    is_reload: bool,
    target_explicit: bool,
    inproc_explicit: bool,
    trusted_custom_cmd: Option<&'a (String, Option<Vec<String>>)>,
    caller_ctx: Option<&'a Context>,
}

struct LaunchTopologyArgs<'a> {
    cfg: &'a SpawnConfig,
    spec: &'a ChildSpec,
    parsed: &'a ParsedTargetUri,
    topology: ResolvedTopology,
    child_depth: u32,
    hook_env: BTreeMap<String, String>,
    hook_cwd: Option<PathBuf>,
    ext_env: BTreeMap<String, String>,
    ext_args: Vec<String>,
    host_configured: bool,
    trusted_plugins: Vec<String>,
    provisioned_workspace: Option<&'a ProvisionedWorkspace>,
    caller_ctx: Option<&'a Context>,
}

struct FinalizeSpawnArgs<'a> {
    cfg: &'a SpawnConfig,
    spec: &'a ChildSpec,
    scheme: &'a str,
    inproc_opts: Option<InprocOptions>,
    pid: Option<u32>,
    endpoint: &'a str,
    child_depth: u32,
    is_reload: bool,
    provisioned_workspace: Option<&'a ProvisionedWorkspace>,
}

impl SpawnHandle {
    pub async fn spawn(&self, spec: ChildSpec) -> Result<Value, String> {
        self.spawn_spec_with_ctx(spec, false, None).await
    }

    /// Host-only entry point for operator-configured `[swarm.pools.<role>]` specs. Allows the
    /// exact pre-hook `cmd` / `stdio://` target declared in host config without enabling
    /// `[spawn].allow_custom_cmd` for LLM-callable `agent_spawn` tools; rejects any hook rewrite
    /// that introduces or alters a custom command when `allow_custom_cmd` is `false`.
    #[cfg(feature = "store")]
    pub(crate) async fn spawn_configured(&self, spec: ChildSpec) -> Result<Value, String> {
        self.spawn_spec_inner(spec, false, None, true).await
    }

    /// Spawns `spec`, forking directly from `caller_ctx` when launching an `inproc://` actor so
    /// live mid-turn conversation history, warm provider state, and CoW plugins are inherited.
    pub async fn spawn_with_ctx(
        &self,
        spec: ChildSpec,
        caller_ctx: &Context,
    ) -> Result<Value, String> {
        self.spawn_spec_with_ctx(spec, false, Some(caller_ctx)).await
    }

    pub(super) fn resolve_spec_target_and_topology(
        &self,
        cfg: &SpawnConfig,
        spec: &mut ChildSpec,
        caller_ctx: Option<&Context>,
    ) -> Result<(ParsedTargetUri, ResolvedTopology), String> {
        let parsed = if spec.target.trim().is_empty() {
            let principal = validate_child_id(&spec.principal)?;
            let def_scheme = validate_default_scheme(&cfg.default_scheme)?;
            spec.principal = principal.clone();
            spec.target = format!("{def_scheme}://{principal}");
            parse_target_uri(&spec.target)?
        } else {
            let pt = parse_target_uri(&spec.target)?;
            if spec.principal.trim().is_empty() {
                spec.principal = match pt.inferred_principal() {
                    Some(p) => p,
                    None => self.next_auto_principal(spec.role.as_deref().unwrap_or("worker"))?,
                };
            } else {
                let p = validate_child_id(&spec.principal)?;
                if let ParsedTargetUri::Inproc { principal: ref up, .. }
                | ParsedTargetUri::Proc { principal: ref up, .. }
                | ParsedTargetUri::Agent { principal: ref up, .. } = pt
                {
                    if &p != up {
                        return Err(format!(
                            "principal '{p}' conflicts with target URI '{}'",
                            pt.as_str()
                        ));
                    }
                }
                spec.principal = p;
            }
            spec.target = pt.as_str().to_string();
            pt
        };

        if spec.inproc.is_some() && parsed.scheme() != INPROC_SCHEME {
            return Err(format!(
                "'inproc' options are only valid for inproc:// targets (got '{}')",
                parsed.as_str()
            ));
        }

        let topology = match &parsed {
            ParsedTargetUri::Inproc { uri, .. } => {
                let query = uri.split_once('?').map(|(_, q)| q);
                let opts = match query {
                    Some(q) => PartialInprocOptions::parse(q)?
                        .apply_with_override(cfg.inproc, spec.inproc)?,
                    None => spec.inproc.unwrap_or(cfg.inproc),
                };
                spec.inproc = Some(opts);
                ResolvedTopology::Inproc(opts)
            }
            ParsedTargetUri::Proc { .. } => ResolvedTopology::Proc,
            ParsedTargetUri::Stdio { program, args, .. } => {
                ResolvedTopology::Stdio { program: program.clone(), args: args.clone() }
            }
            ParsedTargetUri::Agent { .. } => {
                return Err(format!(
                    "target URI '{}' is a logical actor handle, not a transport URI; specify inproc://<name>, proc://<name>, stdio://<cmd>, unix:///path.sock, http(s)://..., ui://<id>, or a registered remote scheme",
                    parsed.as_str()
                ));
            }
            ParsedTargetUri::Unix { uri, .. } => {
                if !self.is_external_scheme_routable(UNIX_SCHEME, caller_ctx) {
                    return Err(format!(
                        "unsupported target URI scheme '{UNIX_SCHEME}' in '{uri}' (no '{UNIX_SCHEME}://' emit handler registered)"
                    ));
                }
                ResolvedTopology::External
            }
            ParsedTargetUri::Other { scheme, uri, .. } => {
                if let Some(transport) = self.remote_for_scheme(scheme) {
                    ResolvedTopology::Remote(transport)
                } else if scheme != "human"
                    && scheme != "store"
                    && self.is_external_scheme_routable(scheme, caller_ctx)
                {
                    ResolvedTopology::External
                } else {
                    return Err(format!(
                        "unsupported target URI scheme '{scheme}' in '{uri}' (no registered spawn handler, RemoteTransport, or external emit route)"
                    ));
                }
            }
        };
        Ok((parsed, topology))
    }

    fn is_external_scheme_routable(&self, scheme: &str, caller_ctx: Option<&Context>) -> bool {
        if matches!(scheme, INPROC_SCHEME | PROC_SCHEME | STDIO_SCHEME | AGENT_SCHEME) {
            return false;
        }
        if let Some(c) = caller_ctx {
            if c.emit_router().has_scheme(scheme) {
                return true;
            }
        }
        self.shared
            .base_ctx
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|c| c.emit_router().has_scheme(scheme))
    }

    pub(super) async fn spawn_spec_with_ctx(
        &self,
        spec: ChildSpec,
        is_reload: bool,
        caller_ctx: Option<&Context>,
    ) -> Result<Value, String> {
        self.spawn_spec_inner(spec, is_reload, caller_ctx, false).await
    }

    async fn spawn_spec_inner(
        &self,
        mut spec: ChildSpec,
        is_reload: bool,
        caller_ctx: Option<&Context>,
        allow_configured_cmd: bool,
    ) -> Result<Value, String> {
        let _gate = self.shared.spawn_gate.lock().await;
        let cfg = self.config();
        let target_explicit = !spec.target.trim().is_empty();
        let inproc_explicit = spec.inproc.is_some();
        let (mut parsed, mut topology) =
            self.resolve_spec_target_and_topology(&cfg, &mut spec, caller_ctx)?;
        if spec.principal == cfg.self_principal {
            return Err(format!("cannot spawn self principal '{}'", cfg.self_principal));
        }
        if cfg.shutdown.is_cancelled() {
            return Err("supervisor is shutting down".into());
        }
        let trusted_custom_cmd = if allow_configured_cmd && spec.is_custom_cmd() {
            Some((spec.target.clone(), spec.cmd.clone()))
        } else {
            None
        };
        // Pin operator-configured `[swarm.pools.<role>].plugins` pre-hook so neither untrusted
        // `agent_spawn` calls nor `before_spawn` hooks can enable arbitrary plugins via `meta`.
        let trusted_plugins: Vec<String> = if allow_configured_cmd {
            spec.meta
                .get("plugins")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            Vec::new()
        };
        if spec.is_custom_cmd() && !cfg.allow_custom_cmd && trusted_custom_cmd.is_none() {
            return Err(
                "custom 'cmd' / stdio:// spawning is disabled (set [spawn].allow_custom_cmd = true)"
                    .into(),
            );
        }
        if is_reload {
            clear_reload_workspace(&mut spec, &mut topology);
        }
        validate_cwd_and_workspace(
            spec.cwd.as_deref(),
            spec.workspace.as_ref(),
            inproc_ws_mode(&topology),
        )?;
        let jail_ref_ctx: Option<Context> = caller_ctx
            .cloned()
            .or_else(|| self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone());
        apply_economy_and_peer_bounds(&cfg, &mut spec, jail_ref_ctx.as_ref())?;
        if let Some(ref cwd) = spec.cwd {
            enforce_parent_jail_containment(jail_ref_ctx.as_ref(), "child cwd", cwd)?;
        }
        if self.is_running(&spec.principal) {
            return Err(format!("agent '{}' is already running", spec.principal));
        }
        if matches!(topology, ResolvedTopology::External) {
            return self.register_external_actor(&cfg, &spec, &parsed, is_reload, caller_ctx).await;
        }

        let parent_depth =
            caller_ctx.and_then(ctx_spawn_depth).map(|d| d.max(cfg.depth)).unwrap_or(cfg.depth);
        let child_depth = parent_depth.saturating_add(1);
        let (hook_env, hook_cwd, ext_env, ext_args) = self
            .run_before_spawn_stage(BeforeStageCtx {
                cfg: &cfg,
                spec: &mut spec,
                parsed: &mut parsed,
                topology: &mut topology,
                parent_depth,
                child_depth,
                is_reload,
                target_explicit,
                inproc_explicit,
                trusted_custom_cmd: trusted_custom_cmd.as_ref(),
                caller_ctx,
            })
            .await?;
        #[cfg(feature = "store")]
        self.clear_last_exit(&spec.principal);

        let inproc_opts = match topology {
            ResolvedTopology::Inproc(opts) => Some(opts),
            _ => None,
        };
        let is_local = matches!(
            topology,
            ResolvedTopology::Inproc(_) | ResolvedTopology::Proc | ResolvedTopology::Stdio { .. }
        );
        let provisioned_workspace = match self
            .maybe_provision_workspace(
                &cfg,
                &mut spec,
                inproc_opts.map(|o| o.workspace).unwrap_or_default(),
                is_local,
                hook_cwd.as_deref(),
                caller_ctx,
            )
            .await
        {
            Ok(ws) => ws,
            Err(err) => {
                if let Some(ref ext) = cfg.extension {
                    ext.rollback_failed_spawn(&cfg.self_principal, &spec, &err).await;
                }
                return Err(err);
            }
        };

        let launched = self
            .launch_topology(LaunchTopologyArgs {
                cfg: &cfg,
                spec: &spec,
                parsed: &parsed,
                topology,
                child_depth,
                hook_env,
                hook_cwd,
                ext_env,
                ext_args,
                host_configured: allow_configured_cmd,
                trusted_plugins,
                provisioned_workspace: provisioned_workspace.as_ref(),
                caller_ctx,
            })
            .await;
        let (pid, endpoint) = match launched {
            Ok(v) => v,
            Err(err) => {
                if let Some(ref ext) = cfg.extension {
                    ext.rollback_failed_spawn(&cfg.self_principal, &spec, &err).await;
                }
                return Err(match provisioned_workspace {
                    Some(ws) => format!(
                        "{err} (workspace '{}' remains at '{}'; reuse via cwd or remove via workspace_gc)",
                        ws.id,
                        ws.path.display()
                    ),
                    None => err,
                });
            }
        };

        self.finalize_started_spawn(FinalizeSpawnArgs {
            cfg: &cfg,
            spec: &spec,
            scheme: parsed.scheme(),
            inproc_opts,
            pid,
            endpoint: &endpoint,
            child_depth,
            is_reload,
            provisioned_workspace: provisioned_workspace.as_ref(),
        })
        .await
    }

    async fn register_external_actor(
        &self,
        cfg: &SpawnConfig,
        spec: &ChildSpec,
        parsed: &ParsedTargetUri,
        is_reload: bool,
        caller_ctx: Option<&Context>,
    ) -> Result<Value, String> {
        let principal = spec.principal.clone();
        let scheme = parsed.scheme().to_string();
        let endpoint = parsed.canonical_endpoint();
        if principal == cfg.self_principal {
            return Err(format!(
                "cannot overwrite supervisor principal '{principal}' with external endpoint '{endpoint}'"
            ));
        }
        if !is_reload {
            if let Some(prev) = lock_or_recover(&self.shared.externals).get(&principal).cloned() {
                if prev.endpoint != endpoint {
                    return Err(format!(
                        "external actor '{principal}' is already registered at '{}'; stop/remove it before rebinding to '{endpoint}'",
                        prev.endpoint
                    ));
                }
            }
        }
        let parent_depth =
            caller_ctx.and_then(ctx_spawn_depth).map(|d| d.max(cfg.depth)).unwrap_or(cfg.depth);
        let before_ev = Event::new(
            EVENT_SPAWN_BEFORE,
            json!({
                "parent": cfg.self_principal,
                "principal": principal,
                "child_id": principal,
                "scheme": scheme,
                "target": spec.target,
                "endpoint": endpoint,
                "supervised": false,
                "role": spec.role,
                "model": spec.model,
                "channel": spec.channel,
                "tags": spec.tags,
                "parent_depth": parent_depth,
                "depth": parent_depth,
                "child_depth": 0,
                "active_children": self.active_count(),
                "is_reload": is_reload,
                "now_ms": now_epoch_ms(),
            }),
        );
        let before_res = self.dispatch_lifecycle(before_ev).await;
        self.clear_hook_overrides(&principal);
        before_res?;
        if let Some(ref ext) = cfg.extension {
            ext.before_external_register(&cfg.self_principal, spec, &endpoint, is_reload).await?;
            ext.after_started(&cfg.self_principal, spec, None, &endpoint, 0, is_reload).await?;
        }
        lock_or_recover(&self.shared.externals).insert(
            principal.clone(),
            ExternalEntry {
                scheme: scheme.clone(),
                endpoint: endpoint.clone(),
                spec: spec.clone(),
            },
        );
        Ok(json!({
            "ok": true,
            "principal": principal,
            "scheme": scheme,
            "target": spec.target,
            "endpoint": endpoint,
            "address": format!("{AGENT_SCHEME}://{principal}"),
            "supervised": false,
            "pid": Value::Null,
            "role": spec.role,
            "model": spec.model,
            "parent": cfg.self_principal,
            "depth": 0,
        }))
    }

    async fn run_before_spawn_stage(
        &self,
        mut s: BeforeStageCtx<'_>,
    ) -> Result<
        (BTreeMap<String, String>, Option<PathBuf>, BTreeMap<String, String>, Vec<String>),
        String,
    > {
        let effective_parent = s
            .caller_ctx
            .and_then(caller_principal_from_ctx_ref)
            .unwrap_or_else(|| s.cfg.self_principal.clone());
        let before_ev = Event::new(
            EVENT_SPAWN_BEFORE,
            json!({
                "parent": effective_parent,
                "principal": s.spec.principal,
                "child_id": s.spec.principal,
                "scheme": s.parsed.scheme(),
                "target": s.spec.target,
                "target_explicit": s.target_explicit,
                "inproc_explicit": s.inproc_explicit,
                "supervised": true,
                "inproc": s.spec.inproc,
                "role": s.spec.role,
                "model": s.spec.model,
                "effort": s.spec.effort,
                "token_job": s.spec.token_job,
                "allowed_peers": s.spec.allowed_peers,
                "channel": s.spec.channel,
                "cwd": s.spec.cwd,
                "workspace": s.spec.workspace,
                "tags": s.spec.tags,
                "parent_depth": s.parent_depth,
                "depth": s.parent_depth,
                "child_depth": s.child_depth,
                "active_children": self.active_count(),
                "is_reload": s.is_reload,
                "reset_circuit": s.spec.reset_circuit,
                "now_ms": now_epoch_ms(),
            }),
        );
        if let Err(err) = self.dispatch_lifecycle(before_ev).await {
            self.clear_hook_overrides(&s.spec.principal);
            return Err(err);
        }
        let (hook_env, hook_cwd) = self.take_hook_env_and_cwd(&s.spec.principal);
        if let Some(new_target) = self.take_hook_target(&s.spec.principal)? {
            if new_target != s.spec.target {
                let orig_principal = s.spec.principal.clone();
                s.spec.target = new_target;
                self.re_resolve_supervised_spec(&mut s, &orig_principal)?;
            }
        }

        let mut ext_env = BTreeMap::new();
        let mut ext_args = Vec::new();
        if let Some(ref ext) = s.cfg.extension {
            let patch =
                ext.before_spawn(&s.cfg.self_principal, s.spec, s.child_depth, s.is_reload).await?;
            if let Some(resolved) = patch.resolved_spec {
                let orig_principal = s.spec.principal.clone();
                *s.spec = resolved;
                if let Err(err) = self.re_resolve_supervised_spec(&mut s, &orig_principal) {
                    ext.rollback_failed_spawn(&s.cfg.self_principal, s.spec, &err).await;
                    return Err(err);
                }
            }
            ext_env = patch.env;
            ext_args = patch.extra_args;
        }
        Ok((hook_env, hook_cwd, ext_env, ext_args))
    }

    fn re_resolve_supervised_spec(
        &self,
        s: &mut BeforeStageCtx<'_>,
        orig_principal: &str,
    ) -> Result<(), String> {
        if !s.inproc_explicit && parse_emit_scheme(&s.spec.target).as_deref() != Some(INPROC_SCHEME)
        {
            s.spec.inproc = None;
        }
        (*s.parsed, *s.topology) =
            self.resolve_spec_target_and_topology(s.cfg, s.spec, s.caller_ctx)?;
        if s.spec.principal != orig_principal {
            if s.spec.principal == s.cfg.self_principal {
                return Err(format!("cannot spawn self principal '{}'", s.cfg.self_principal));
            }
            if self.is_running(&s.spec.principal) {
                return Err(format!("agent '{}' is already running", s.spec.principal));
            }
        }
        if matches!(s.topology, ResolvedTopology::External) {
            return Err(format!(
                "cannot rewrite supervised spawn '{}' to unsupervised external target '{}'",
                s.spec.principal, s.spec.target
            ));
        }
        let matches_trusted_cmd = s
            .trusted_custom_cmd
            .is_some_and(|(orig_t, orig_c)| &s.spec.target == orig_t && &s.spec.cmd == orig_c);
        if s.spec.is_custom_cmd() && !s.cfg.allow_custom_cmd && !matches_trusted_cmd {
            return Err(
                "custom 'cmd' / stdio:// spawning is disabled (set [spawn].allow_custom_cmd = true)"
                    .into(),
            );
        }
        if s.is_reload {
            clear_reload_workspace(s.spec, s.topology);
        }
        validate_cwd_and_workspace(
            s.spec.cwd.as_deref(),
            s.spec.workspace.as_ref(),
            inproc_ws_mode(s.topology),
        )?;
        let parent_ref_ctx: Option<Context> = s
            .caller_ctx
            .cloned()
            .or_else(|| self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone());
        apply_economy_and_peer_bounds(s.cfg, s.spec, parent_ref_ctx.as_ref())
    }

    async fn launch_topology(
        &self,
        a: LaunchTopologyArgs<'_>,
    ) -> Result<(Option<u32>, String), String> {
        match a.topology {
            ResolvedTopology::Inproc(opts) => {
                self.launch_inproc(
                    a.cfg,
                    a.spec,
                    InprocLaunch {
                        options: opts,
                        child_depth: a.child_depth,
                        hook_env: a.hook_env,
                        hook_cwd: a.hook_cwd,
                        ext_env: a.ext_env,
                        provisioned_workspace: a.provisioned_workspace,
                        caller_ctx: a.caller_ctx,
                    },
                )
                .await
            }
            ResolvedTopology::Proc => {
                let endpoint = format!("{PROC_SCHEME}://{}", a.spec.principal);
                self.launch_process(
                    a.cfg,
                    a.spec,
                    a.child_depth,
                    ProcessOverrides {
                        scheme: PROC_SCHEME,
                        endpoint,
                        stdio_cmd: None,
                        hook_env: a.hook_env,
                        hook_cwd: a.hook_cwd,
                        ext_env: a.ext_env,
                        ext_args: a.ext_args,
                        host_configured: a.host_configured,
                        trusted_plugins: a.trusted_plugins,
                    },
                )
                .await
            }
            ResolvedTopology::Stdio { program, args } => {
                let endpoint = a.parsed.canonical_endpoint();
                self.launch_process(
                    a.cfg,
                    a.spec,
                    a.child_depth,
                    ProcessOverrides {
                        scheme: STDIO_SCHEME,
                        endpoint,
                        stdio_cmd: Some((PathBuf::from(program), args)),
                        hook_env: a.hook_env,
                        hook_cwd: a.hook_cwd,
                        ext_env: a.ext_env,
                        ext_args: a.ext_args,
                        host_configured: a.host_configured,
                        trusted_plugins: a.trusted_plugins,
                    },
                )
                .await
            }
            ResolvedTopology::Remote(transport) => {
                self.launch_remote(a.cfg, a.spec, a.parsed.scheme(), transport, a.child_depth).await
            }
            ResolvedTopology::External => unreachable!("handled before supervision path"),
        }
    }

    async fn finalize_started_spawn(&self, f: FinalizeSpawnArgs<'_>) -> Result<Value, String> {
        let principal = f.spec.principal.clone();
        let mut persisted_spec = f.spec.clone();
        persisted_spec.reset_circuit = false;
        persisted_spec.workspace = None;
        if let Some(ref mut ip) = persisted_spec.inproc {
            ip.workspace = InprocWorkspaceMode::Inherit;
        }
        if f.scheme == INPROC_SCHEME {
            persisted_spec.target = format!("{INPROC_SCHEME}://{principal}");
        }
        lock_or_recover(&self.shared.saved_specs).insert(principal.clone(), persisted_spec);

        if let Some(ref ext) = f.cfg.extension {
            if let Err(e) = ext
                .after_started(
                    &f.cfg.self_principal,
                    f.spec,
                    f.pid,
                    f.endpoint,
                    f.child_depth,
                    f.is_reload,
                )
                .await
            {
                let _ = self.stop_internal(&principal, false, "after_started_failed", true).await;
                return Err(e);
            }
        }
        let mut started_payload = json!({
            "parent": f.cfg.self_principal,
            "principal": principal,
            "child_id": principal,
            "scheme": f.scheme,
            "target": f.spec.target,
            "pid": f.pid,
            "endpoint": f.endpoint,
            "supervised": true,
            "role": f.spec.role,
            "model": f.spec.model,
            "channel": f.spec.channel,
            "depth": f.child_depth,
            "is_reload": f.is_reload,
            "reset_circuit": f.spec.reset_circuit,
            "now_ms": now_epoch_ms(),
        });
        if let Some(opts) = f.inproc_opts {
            started_payload["inproc"] = json!(opts);
        }
        if let Some(ef) = f.spec.effort {
            started_payload["effort"] = json!(ef);
        }
        if let Some(tj) = f.spec.token_job {
            started_payload["token_job"] = json!(tj);
        }
        if let Some(ref ap) = f.spec.allowed_peers {
            started_payload["allowed_peers"] = json!(ap);
        }
        if let Some(ref cwd) = f.spec.cwd {
            started_payload["cwd"] = json!(cwd);
        }
        if let Some(ws) = f.provisioned_workspace {
            stamp_workspace_fields(&mut started_payload, ws);
        }
        let _ = self.dispatch_lifecycle(Event::new(EVENT_SPAWN_STARTED, started_payload)).await;

        let mut reply = json!({
            "ok": true,
            "principal": principal,
            "scheme": f.scheme,
            "target": f.spec.target,
            "pid": f.pid,
            "endpoint": f.endpoint,
            "address": format!("{AGENT_SCHEME}://{principal}"),
            "supervised": true,
            "role": f.spec.role,
            "model": f.spec.model,
            "parent": f.cfg.self_principal,
            "depth": f.child_depth,
        });
        if let Some(opts) = f.inproc_opts {
            reply["inproc"] = json!(opts);
        }
        if let Some(ef) = f.spec.effort {
            reply["effort"] = json!(ef);
        }
        if let Some(tj) = f.spec.token_job {
            reply["token_job"] = json!(tj);
        }
        if let Some(ref ap) = f.spec.allowed_peers {
            reply["allowed_peers"] = json!(ap);
        }
        if let Some(ref cwd) = f.spec.cwd {
            reply["cwd"] = json!(cwd);
        }
        if let Some(ws) = f.provisioned_workspace {
            stamp_workspace_fields(&mut reply, ws);
        }
        Ok(reply)
    }

    async fn maybe_provision_workspace(
        &self,
        cfg: &SpawnConfig,
        spec: &mut ChildSpec,
        inproc_ws: InprocWorkspaceMode,
        require_local_dir: bool,
        hook_cwd: Option<&Path>,
        caller_ctx: Option<&Context>,
    ) -> Result<Option<ProvisionedWorkspace>, String> {
        validate_cwd_and_workspace(spec.cwd.as_deref(), spec.workspace.as_ref(), inproc_ws)?;
        let synthesized = match (&spec.workspace, inproc_ws) {
            (Some(explicit), _) => Some(explicit.clone()),
            (None, InprocWorkspaceMode::Inherit) => None,
            (None, InprocWorkspaceMode::Worktree) => Some(SpawnWorkspace {
                backend: Some("git_worktree".into()),
                fork: false,
                ..Default::default()
            }),
            (None, InprocWorkspaceMode::Clone) => Some(SpawnWorkspace {
                backend: Some("tempdir".into()),
                fork: true,
                ..Default::default()
            }),
        };
        let Some(req) = synthesized else {
            return Ok(None);
        };
        let requested_backend = opt_trimmed(req.backend.as_deref());
        let base_opt = caller_ctx
            .cloned()
            .or_else(|| self.shared.base_ctx.read().unwrap_or_else(|e| e.into_inner()).clone());
        let has_tool = base_opt.as_ref().is_some_and(|c| {
            c.funcs.iter().any(|f| f.is_tool() && f.name == TOOL_WORKSPACE_CREATE)
        });
        if !has_tool {
            return Err(match requested_backend {
                Some(backend) => format!(
                    "workspace backend '{backend}' unavailable: tool '{TOOL_WORKSPACE_CREATE}' is not registered"
                ),
                None => format!(
                    "workspace provisioning unavailable: tool '{TOOL_WORKSPACE_CREATE}' is not registered"
                ),
            });
        }
        let mut ws_ctx = base_opt.expect("checked above");
        let ws_trusted = ws_ctx.trusted();
        let inherited_cwd = ws_trusted
            .get("spawn_cwd")
            .or_else(|| ws_trusted.get("workspace_cwd"))
            .or_else(|| ws_trusted.get("cwd"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let source_cwd = req
            .source_cwd
            .or(inherited_cwd)
            .or_else(|| hook_cwd.map(Path::to_path_buf))
            .unwrap_or_else(|| cfg.cwd.clone());
        validate_non_flag_path("workspace.source_cwd", &source_cwd)?;
        enforce_parent_jail_containment(Some(&ws_ctx), "workspace.source_cwd", &source_cwd)?;

        let mut args = serde_json::Map::new();
        if let Some(b) = requested_backend {
            args.insert("backend".into(), json!(b));
        }
        if let Some(n) = opt_trimmed(req.name.as_deref()) {
            args.insert("name".into(), json!(n));
        }
        args.insert("source_cwd".into(), json!(source_cwd));
        if let Some(rev) = opt_trimmed(req.base_rev.as_deref()) {
            args.insert("base_rev".into(), json!(rev));
        }
        if let Some(br) = opt_trimmed(req.branch.as_deref()) {
            args.insert("branch".into(), json!(br));
        }
        if req.fork {
            args.insert("fork".into(), json!(true));
        }

        let ws_queue = EventQueue::default();
        let call = ToolCall {
            id: format!("spawn-ws-{}", spec.principal),
            name: TOOL_WORKSPACE_CREATE.into(),
            args: Value::Object(args),
            signature: None,
        };
        let tool_res =
            ws_ctx.invoke_tool_checked(call, 0, 0, &ws_queue, &cfg.shutdown).await.map_err(
                |_| "workspace provisioning cancelled: supervisor is shutting down".to_string(),
            )?;
        let raw = tool_res.output?;
        let prov: ProvisionedWorkspace = serde_json::from_str(&raw)
            .map_err(|e| format!("invalid '{TOOL_WORKSPACE_CREATE}' response payload: {e}"))?;
        validate_non_flag_path("workspace.path", &prov.path)?;
        if require_local_dir && !prov.path.is_dir() {
            return Err(format!(
                "provisioned workspace '{}' path '{}' is not an existing directory",
                prov.id,
                prov.path.display()
            ));
        }

        spec.cwd = Some(prov.path.clone());
        spec.workspace = None;
        spec.env.insert("IMP_WORKSPACE_ID".into(), prov.id.clone());
        spec.env.insert("IMP_WORKSPACE_PATH".into(), prov.path.to_string_lossy().into_owned());
        if spec.meta.is_null() {
            spec.meta = json!({});
        }
        if let Some(obj) = spec.meta.as_object_mut() {
            obj.insert("workspace_id".into(), json!(prov.id));
            obj.insert("workspace_uri".into(), json!(prov.uri));
            obj.insert("workspace_backend".into(), json!(prov.backend));
        }
        Ok(Some(prov))
    }

    async fn launch_remote(
        &self,
        cfg: &SpawnConfig,
        spec: &ChildSpec,
        scheme: &str,
        transport: Arc<dyn RemoteTransport>,
        child_depth: u32,
    ) -> Result<(Option<u32>, String), String> {
        let rh = transport.spawn(&cfg.self_principal, spec).await?;
        let endpoint = validate_endpoint_uri(&rh.endpoint)?;
        let rh = RemoteHandle { endpoint: endpoint.clone(), metadata: rh.metadata };
        lock_or_recover(&self.shared.active).insert(
            spec.principal.clone(),
            ManagedEntry {
                spec: spec.clone(),
                depth: child_depth,
                runtime: ActiveRuntime::Remote {
                    scheme: scheme.to_string(),
                    transport,
                    handle: rh,
                    started_at: std::time::Instant::now(),
                },
            },
        );
        Ok((None, endpoint))
    }
}

fn clear_reload_workspace(spec: &mut ChildSpec, topology: &mut ResolvedTopology) {
    spec.workspace = None;
    if let Some(ref mut ip) = spec.inproc {
        ip.workspace = InprocWorkspaceMode::Inherit;
    }
    if let ResolvedTopology::Inproc(ref mut opts) = topology {
        opts.workspace = InprocWorkspaceMode::Inherit;
    }
}

fn inproc_ws_mode(topology: &ResolvedTopology) -> InprocWorkspaceMode {
    match topology {
        ResolvedTopology::Inproc(opts) => opts.workspace,
        _ => InprocWorkspaceMode::Inherit,
    }
}

pub(super) fn validate_non_flag_path(label: &str, path: &Path) -> Result<(), String> {
    let s = path.to_string_lossy();
    if s.is_empty() {
        return Err(format!("{label} must not be empty"));
    }
    if s.starts_with('-') {
        return Err(format!("invalid {label} '{s}': leading '-' forbidden"));
    }
    Ok(())
}

fn validate_cwd_and_workspace(
    cwd: Option<&Path>,
    workspace: Option<&SpawnWorkspace>,
    inproc_ws: InprocWorkspaceMode,
) -> Result<(), String> {
    let wants_provision = workspace.is_some() || !matches!(inproc_ws, InprocWorkspaceMode::Inherit);
    if cwd.is_some() && wants_provision {
        return Err(
            "cannot specify both 'cwd' and 'workspace'; pass either an existing directory or an explicit workspace mode"
                .into(),
        );
    }
    if workspace.is_some() && !matches!(inproc_ws, InprocWorkspaceMode::Inherit) {
        return Err(
            "cannot specify both 'workspace' struct and non-inherit inproc 'workspace' mode".into(),
        );
    }
    if let Some(p) = cwd {
        validate_non_flag_path("child cwd", p)?;
    }
    Ok(())
}

fn stamp_workspace_fields(target: &mut Value, ws: &ProvisionedWorkspace) {
    target["workspace"] = json!(ws);
    target["workspace_id"] = json!(ws.id);
    target["workspace_uri"] = json!(ws.uri);
    target["workspace_backend"] = json!(ws.backend);
}

pub(super) fn clean_opt_list(list: Option<Vec<String>>) -> Option<Vec<String>> {
    list.map(|items| {
        items.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
    })
}

fn apply_economy_and_peer_bounds(
    cfg: &SpawnConfig,
    spec: &mut ChildSpec,
    parent_ctx: Option<&Context>,
) -> Result<(), String> {
    spec.allowed_peers = normalize_opt_allowed_peers(spec.allowed_peers.take(), "allowed_peers")?;
    let role_bounds = if let Some(cp) = cfg.config_path.as_deref().filter(|p| p.is_file()) {
        let root = impromptu_core::config::load_config_json(cp)?;
        crate::agent_types::resolve_role_spawn_bounds(&root, cp, spec.role.as_deref())?
    } else {
        crate::agent_types::RoleSpawnBounds::default()
    };
    let (parent_effort, parent_peers) = match parent_ctx {
        Some(c) => {
            let t = c.trusted();
            (read_trusted_effort(&t)?, read_trusted_allowed_peers(&t)?)
        }
        None => (None, None),
    };
    let ceil_effort = clamp_opt_effort(role_bounds.effort, parent_effort);
    spec.effort = clamp_opt_effort(spec.effort, ceil_effort);
    spec.token_job = spec.token_job.or(role_bounds.token_job);
    let ceil_peers =
        intersect_opt_peers(parent_peers.as_deref(), role_bounds.allowed_peers.as_deref());
    spec.allowed_peers = intersect_opt_peers(ceil_peers.as_deref(), spec.allowed_peers.as_deref());
    Ok(())
}

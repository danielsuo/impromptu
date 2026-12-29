//! `SpawnExtension` implementation for `ActorBridge` and `inproc://` Store re-binding.

use super::store_wiring::register_agent_tools;
use super::{
    ctx_primary_is_read_only, trusted_primary_store, trusted_stores_map, ActorBridge,
    ChildStoreBinding, StoreQuotaMeta, TAG_STATUS_STARTING, TRUSTED_STORES_KEY,
};
use crate::actors::{
    actor_active_node_ids, actor_delete, actor_get, actor_has_fresh_review_verdict,
    actor_patch_meta, actor_upsert_host_spawn, agent_list, canonical_actor_id, is_ephemeral_actor,
    is_peer_runtime_actor, is_standing_lifecycle_tag, mark_actor_offline, mark_actor_retired_as,
    next_agent_principal, strip_agent_prefix, Actor, ActorUpsertReq, AgentTypeId,
    META_MANUALLY_STOPPED, TAG_ACTOR, TAG_AGENT, TAG_OFFLINE,
};
use crate::agent_types::{PoolBinding, RoleLifecycle, StoreAccessMode};
use crate::process::{
    non_primary_scrubbed_store_env, opt_trimmed, validate_child_id, ENV_ORIGIN_STORE_ALIAS,
    ENV_ORIGIN_STORE_UID, ENV_PARENT_AGENT_ID,
};
use crate::spawn::{
    validate_endpoint_uri, AfterExitReport, BeforeSpawnPatch, ChildExitInfo, ChildSpec,
    InprocOptions, InprocStateMode, SpawnExtension,
};
use crate::tools::register_swarm_domain_tools;
use async_trait::async_trait;
use impromptu_core::{Context, Event, Func, StateFn, StatePutFn};
use crate::store_host::{
    backend_emit_func, ctx_swarm_store_host, resolve_backend_profile,
    resolve_ctx_attached_backend, resolve_ctx_turn_resolver, scoped_backend_state_fn,
    scoped_backend_state_put_fn, BindInprocChildStoreReq,
    SwarmBackendRouter, SwarmBackendSlot, SwarmStoreHost,
};
use impromptu_core::state::{
    actor_has_fork_marker, caller_for_store_ctx, effective_controller_backend,
    is_effective_multi_user_backend, is_memory_target, is_remote_backend_origin,
    is_remote_store_target, redact_store_uri, resolve_client_only, trusted_store_is_read_only,
    turn_store_scope_from_trusted, AttachedBackend, Caller, StoreAccessKind,     StoreBackend, StoreBackendExt, StoreProfile, TurnStoreResolver, TurnStoreScope,
    DEFAULT_STORE_ALIAS, STORE_AUTH_TOKEN_ENV, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_ENV,
    TRUSTED_TURN_STORE,
};
use impromptu_core::agent::model::read_turn_state;
use impromptu_core::agent::SystemPrompt;
use impromptu_core::tool::ContextToolExt;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[async_trait]
impl SpawnExtension for ActorBridge {
    fn next_principal(&self, role: &str) -> Result<Option<String>, String> {
        let self_p = self.cfg.spawn.config().self_principal;
        let self_owner = canonical_actor_id(&self_p)
            .ok()
            .filter(|id| id.starts_with("agent:"))
            .map(|id| effective_controller_backend(self.cfg.store.as_ref(), &id))
            .transpose()?
            .flatten()
            .and_then(|ctrl| ctrl.strip_prefix("human:").map(str::to_string));
        if let Some(owner) = self_owner {
            let existing = agent_list(self.cfg.store.as_ref(), None, None)?;
            let mut taken: HashSet<String> =
                existing.into_iter().map(|a| a.short_id().to_string()).collect();
            for live in self.cfg.spawn.list(None, false) {
                taken.insert(strip_agent_prefix(&live.principal).to_string());
            }
            taken.insert(strip_agent_prefix(&self_p).to_string());
            let raw_prefix = AgentTypeId::parse(role)
                .map(|t| t.principal_prefix())
                .unwrap_or_else(|_| role.replace('/', "-"));
            for i in 1..10_000u32 {
                let cand = crate::edges::format_owned_child_candidate(&owner, &raw_prefix, i);
                if !taken.contains(&cand) && !self.cfg.spawn.is_running(&cand) {
                    return Ok(Some(cand));
                }
            }
            return Ok(None);
        }
        let human_ids: Vec<String> =
            if is_effective_multi_user_backend(self.cfg.store.as_ref())? {
                crate::actors::human_list(self.cfg.store.as_ref(), None)?
                    .into_iter()
                    .map(|h| h.short_id().to_string())
                    .collect()
            } else {
                Vec::new()
            };
        if let Ok(agent_type) = AgentTypeId::parse(role) {
            let live = self.cfg.spawn.list(None, false);
            let mut extra: Vec<&str> = live.iter().map(|s| s.principal.as_str()).collect();
            extra.push(self_p.as_str());
            extra.extend(human_ids.iter().map(String::as_str));
            return next_agent_principal(self.cfg.store.as_ref(), &agent_type, extra)
                .map(|id| Some(strip_agent_prefix(&id).to_string()));
        }
        let existing = agent_list(self.cfg.store.as_ref(), None, None)?;
        let mut taken: HashSet<String> =
            existing.into_iter().map(|a| a.short_id().to_string()).collect();
        taken.extend(human_ids);
        let prefix = role.replace('/', "-");
        for i in 1..10_000u32 {
            let cand = format!("{prefix}{i}");
            if cand != self_p && !taken.contains(&cand) && !self.cfg.spawn.is_running(&cand) {
                return Ok(Some(cand));
            }
        }
        Ok(None)
    }

    fn load_saved_spec(&self, principal: &str) -> Result<Option<ChildSpec>, String> {
        if self.child_store_binding(principal).is_some_and(|b| !b.is_primary) {
            return Ok(None);
        }
        let Some(actor) = actor_get(self.cfg.store.as_ref(), principal)? else {
            return Ok(None);
        };
        if is_peer_runtime_actor(&actor) {
            return Ok(None);
        }
        let role = actor
            .handles_list()
            .into_iter()
            .find_map(|h| h.strip_prefix("role:").map(str::to_string))
            .or_else(|| opt_trimmed(actor.spec.get("role").and_then(Value::as_str)));
        let model = opt_trimmed(actor.spec.get("model").and_then(Value::as_str))
            .or_else(|| opt_trimmed(actor.meta.get("model").and_then(Value::as_str)));
        let system_prompt = opt_trimmed(actor.spec.get("system_prompt").and_then(Value::as_str));
        let prompt = opt_trimmed(actor.spec.get("prompt").and_then(Value::as_str));
        let keep_alive = actor.spec.get("keep_alive").and_then(Value::as_bool);
        let skills = actor
            .spec
            .get("skills")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
        let tools = actor
            .spec
            .get("tools")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok());
        let channel = opt_trimmed(actor.meta.get("channel").and_then(Value::as_str));
        let tags: Vec<String> = actor
            .tags
            .iter()
            .filter(|t| {
                !matches!(
                    t.as_str(),
                    TAG_ACTOR
                        | TAG_AGENT
                        | TAG_OFFLINE
                        | TAG_STATUS_STARTING
                        | super::watchdog::TAG_PAGED_OUT
                ) && !t.starts_with("role:")
            })
            .cloned()
            .collect();
        let saved_target = actor
            .endpoints
            .iter()
            .find(|ep| !ep.trim().is_empty())
            .cloned()
            .or_else(|| opt_trimmed(actor.spec.get("target").and_then(Value::as_str)))
            .unwrap_or_else(|| {
                format!("{}://{}", self.cfg.spawn.config().default_scheme, actor.short_id())
            });
        let saved_inproc = actor
            .spec
            .get("inproc")
            .and_then(|v| serde_json::from_value::<InprocOptions>(v.clone()).ok());
        let effort = actor.spec.get("effort").and_then(|v| {
            serde_json::from_value::<impromptu_core::agent::ReasoningEffort>(v.clone()).ok()
        });
        let token_job = actor
            .spec
            .get("token_job")
            .and_then(|v| serde_json::from_value::<impromptu_core::agent::TokenJob>(v.clone()).ok());
        let allowed_peers = actor
            .spec
            .get("allowed_peers")
            .and_then(|v| serde_json::from_value::<Vec<String>>(v.clone()).ok())
            .and_then(|l| {
                crate::spawn::normalize_opt_allowed_peers(Some(l), "actor.spec.allowed_peers").ok()
            })
            .flatten();
        Ok(Some(ChildSpec {
            target: saved_target,
            principal: validate_child_id(actor.short_id())?,
            inproc: saved_inproc,
            role,
            model,
            effort,
            token_job,
            allowed_peers,
            system_prompt,
            skills,
            tools,
            prompt,
            cwd: opt_trimmed(actor.spec.get("cwd").and_then(Value::as_str)).map(PathBuf::from),
            keep_alive,
            channel,
            tags,
            ..Default::default()
        }))
    }

    fn validate_role(&self, role: &str) -> Result<(), String> {
        self.resolve_role_in_scope(None, role).map(|_| ())
    }

    fn resolve_role_in_scope(
        &self,
        caller_role: Option<&str>,
        role: &str,
    ) -> Result<String, String> {
        let agent_type = AgentTypeId::parse(role)?;
        let r = agent_type.as_str();
        if let Some(cp) = self.cfg.config_path.as_ref().filter(|p| p.exists()) {
            let catalog = crate::agent_types::AgentCatalog::from_config_path(cp)?;
            if !catalog.agents.is_empty() {
                match catalog.resolve_id_in_scope(caller_role, r) {
                    Ok(resolved) => return Ok(resolved.as_str().to_string()),
                    Err(crate::agent_types::ScopeResolveError::NotFound(msg)) => {
                        let caller_id = caller_role
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|cr| AgentTypeId::parse(&cr.to_ascii_lowercase()))
                            .transpose()?;
                        let allowed_enclosing =
                            catalog.caller_allows_enclosing_type(caller_id.as_ref(), &agent_type);
                        if !allowed_enclosing {
                            let cid = caller_id.as_ref().map(AgentTypeId::as_str).unwrap_or("");
                            return Err(format!(
                                "agent type '{cid}' is not permitted to resolve enclosing-scope type '{r}' (set allow_parent_types to opt in)"
                            ));
                        }
                        let declared_pool = cp.exists()
                            && crate::local_io::load_config_json(cp)
                                .and_then(|root| {
                                    crate::role_pool::parse_role_pools_from_root(&root, cp)
                                })
                                .map(|pools| {
                                    impromptu_core::pkg::runtime::match_role_iter(
                                        pools.iter(),
                                        Some(r),
                                    )
                                    .is_some()
                                })
                                .unwrap_or(false);
                        if !agent_type.is_builtin()
                            && !declared_pool
                            && self.role_fork.config().policy_for_role(Some(r)).is_none()
                        {
                            return Err(msg);
                        }
                    }
                    Err(e) => return Err(e.into_message()),
                }
            }
        }
        Ok(r.to_string())
    }

    async fn before_spawn(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
    ) -> Result<BeforeSpawnPatch, String> {
        self.before_spawn_with_ctx(parent, spec, child_depth, is_reload, None).await
    }

    async fn before_spawn_with_ctx(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
        caller_ctx: Option<&Context>,
    ) -> Result<BeforeSpawnPatch, String> {
        let pin = if is_reload { PinnedLookup::Reload } else { PinnedLookup::Fresh };
        self.before_spawn_inner(parent, spec, child_depth, is_reload, caller_ctx, pin).await
    }

    async fn before_restart(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
        binding_token: Option<u64>,
    ) -> Result<BeforeSpawnPatch, String> {
        let pin = binding_token.map_or(PinnedLookup::Fresh, PinnedLookup::Exact);
        self.before_spawn_inner(parent, spec, child_depth, is_reload, None, pin).await
    }

    fn pinned_child_token(&self, principal: &str) -> Option<u64> {
        self.child_store_binding(principal)
            .filter(|b| !b.is_primary)
            .map(|b| b.token)
    }

    fn release_child_binding(&self, principal: &str, token: Option<u64>) {
        self.release_child_store_binding(principal, token);
    }

    async fn attach_inproc_child(
        &self,
        parent: &str,
        spec: &ChildSpec,
        options: &InprocOptions,
        child_ctx: &mut Context,
        _child_cancel: &CancellationToken,
    ) -> Result<(), String> {
        let canonical = canonical_actor_id(strip_agent_prefix(&spec.principal))?;
        let binding = match self.child_store_binding(&spec.principal) {
            Some(b) => b,
            None => self.resolve_spawn_store_binding(
                parent,
                &spec.principal,
                Some(child_ctx),
                StoreAccessKind::Read,
                PinnedLookup::Fresh,
            )?,
        };
        let child_store = match options.state_mode {
            InprocStateMode::SharedInproc => {
                let c = Caller::raw(canonical);
                match self.effective_store_host(Some(child_ctx)) {
                    Some(h) => h.rebind_store_caller(&binding.store, c),
                    None => Arc::clone(&binding.store),
                }
            }
            InprocStateMode::Rpc => {
                let this = self.clone();
                let p = spec.principal.clone();
                let target_st = binding.store.clone();
                let is_pri = binding.is_primary;
                let ro = binding.mode.is_read_only();
                tokio::task::spawn_blocking(move || {
                    this.open_inproc_rpc_store(&target_st, is_pri, ro, &p)
                })
                .await
                .map_err(|e| format!("actor_bridge inproc rpc join: {e}"))??
            }
        };
        // On primary personal warm forks, snapshot inherited read/skill state from the parent's
        // `StateFn` before rebinding `state_io` to `agent:<child>`. Skip on non-primary or shared
        // forks so personal `fs.read_set` and `skills.*` never leak into a shared-Store child.
        let mut warm_state_seed: HashMap<String, Value> = HashMap::new();
        if options.fork_mode == crate::spawn::InprocForkMode::Warm
            && binding.is_primary
            && binding.profile.is_personal()
        {
            let parent_turn_state = read_turn_state(child_ctx);
            if let Some(parent_state) = child_ctx.state_fn() {
                for key in [
                    "fs.read_set",
                    "skills",
                    "skills.sync",
                    "skills.loaded",
                    "skills.guard",
                    "skills.bundled",
                    "skills.paths",
                    "skills.role_bindings",
                    "skills.channel_prompts",
                    "skills.selection",
                    "skills.decisions",
                ] {
                    let val = match parent_state(key.to_string()).await {
                        Ok(Some(v)) if !v.is_null() => Some(v),
                        _ => parent_turn_state
                            .plugin_state
                            .get(key)
                            .filter(|v| !v.is_null())
                            .cloned(),
                    };
                    if let Some(v) = val {
                        warm_state_seed.insert(key.to_string(), v);
                    }
                }
            } else {
                for (key, val) in &parent_turn_state.plugin_state {
                    if !val.is_null()
                        && (key == "fs.read_set"
                            || key == "skills"
                            || (key.starts_with("skills.") && key != "skills.config"))
                    {
                        warm_state_seed.insert(key.clone(), val.clone());
                    }
                }
            }
        }
        if ctx_swarm_store_host(child_ctx).is_none() {
            if let Some(host) = self.effective_store_host(Some(child_ctx)) {
                child_ctx.extensions.insert(host);
            }
        }
        rebind_inproc_child_store(
            child_ctx,
            child_store,
            &binding,
            &spec.principal,
            spec.role.as_deref(),
            warm_state_seed,
        )?;
        let mut sp = child_ctx
            .extensions
            .get::<SystemPrompt>()
            .map(|s| s.0.clone())
            .unwrap_or_default();
        if !sp.trim().is_empty() && !sp.contains(super::REPLY_BOUNDARY_PROMPT) {
            impromptu_core::pkg::runtime::append_system_prompt(&mut sp, super::REPLY_BOUNDARY_PROMPT);
            crate::spawn::apply_inproc_system_prompt(child_ctx, sp);
        }
        Ok(())
    }

    async fn after_started(
        &self,
        parent: &str,
        spec: &ChildSpec,
        pid: Option<u32>,
        endpoint: &str,
        child_depth: u32,
        _is_reload: bool,
    ) -> Result<(), String> {
        let started_tok = self.child_store_binding(&spec.principal).map(|b| b.token);
        let (st_owned, _, pinned_parent, ro) = self.child_store_and_extras(&spec.principal);
        if ro {
            if let Some(tok) = started_tok {
                self.finish_child_store_starting(&spec.principal, tok);
            }
            return Err("permission denied: target store is mounted read-only (mode=ro)".into());
        }
        let this = self.clone();
        let parent_s = pinned_parent.unwrap_or_else(|| parent.to_string());
        let spec_c = spec.clone();
        let actor_ep = match validate_endpoint_uri(endpoint) {
            Ok(ep) => ep,
            Err(e) => {
                if let Some(tok) = started_tok {
                    self.finish_child_store_starting(&spec.principal, tok);
                }
                return Err(e);
            }
        };
        let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let st = &st_owned;
            let existing = actor_get(st.as_ref(), &spec_c.principal)?;
            let (tags, handles, spec_json, mut meta, _) = this.build_actor_tags_and_body(
                st.as_ref(),
                &parent_s,
                &spec_c,
                child_depth,
                existing.as_ref(),
                false,
            );
            let is_fork = actor_has_fork_marker(&tags, Some(&meta));
            crate::edges::validate_spawn_child_ownership(st.as_ref(), &parent_s, &spec_c.principal, is_fork)?;
            if let Some(p) = pid {
                meta["pid"] = json!(p);
            }
            let mut delegated_tags: Vec<String> =
                handles.iter().filter(|h| h.starts_with("role:")).cloned().collect();
            if delegated_tags.is_empty() {
                delegated_tags.push("actor".into());
            }
            actor_upsert_host_spawn(
                st.as_ref(),
                &Caller::new(&spec_c.principal),
                ActorUpsertReq {
                    id: Some(spec_c.principal.clone()),
                    tags,
                    handles,
                    endpoints: Some(vec![actor_ep]),
                    spec: Some(spec_json),
                    meta: Some(meta),
                    ..Default::default()
                },
                &delegated_tags,
            )?;
            let cid = canonical_actor_id(&spec_c.principal)?;
            let caller = Caller::new(&spec_c.principal);
            if let Err(err) = super::watchdog::remove_actor_tags_host(
                st.as_ref(),
                &caller,
                &cid,
                vec![TAG_STATUS_STARTING.into(), super::watchdog::TAG_PAGED_OUT.into()],
            ) {
                eprintln!("[swarm] failed clearing startup/paged_out tags on '{cid}': {err}");
            }
            this.reset_page_in_retry_backoff(&cid);
            this.take_fresh_spawn_principal(&spec_c.principal);
            Ok(())
        })
        .await
        .map_err(|e| format!("actor_bridge after_started join: {e}"))
        .and_then(|r| r);
        if let Some(tok) = started_tok {
            self.finish_child_store_starting(&spec.principal, tok);
        }
        res
    }

    async fn rollback_failed_spawn(&self, _parent: &str, spec: &ChildSpec, _error: &str) {
        let (st, extras, _, ro) = self.child_store_and_extras(&spec.principal);
        let p = spec.principal.clone();
        let was_fresh = self.take_fresh_spawn_principal(&p);
        self.remove_child_store_binding(&p);
        if ro {
            return;
        }
        let ephemeral = is_ephemeral_spec(spec);
        let ws_patch: Vec<(String, Option<Value>)> =
            ["workspace_id", "workspace_uri", "workspace_backend"]
                .into_iter()
                .filter_map(|k| {
                    opt_trimmed(spec.meta.get(k).and_then(Value::as_str))
                        .map(|v| (k.to_string(), Some(json!(v))))
                })
                .collect();
        let spec_has_ws = ws_patch.iter().any(|(k, _)| k == "workspace_id");
        let _ = tokio::task::spawn_blocking(move || {
            let existing = actor_get(st.as_ref(), &p).ok().flatten();
            let existing_paged_out =
                existing.as_ref().is_some_and(super::watchdog::is_paged_out_actor);
            let existing_has_ws = existing.as_ref().is_some_and(|a| {
                opt_trimmed(a.meta.get("workspace_id").and_then(Value::as_str)).is_some()
            });
            if ephemeral && was_fresh && !spec_has_ws && !existing_paged_out && !existing_has_ws {
                let caller = Caller::new(&p);
                let _ = actor_delete(st.as_ref(), &caller, &p);
                for ex in &extras {
                    let _ = actor_delete(ex.as_ref(), &caller, &p);
                }
                return;
            }
            if !ws_patch.is_empty() {
                let caller = Caller::new(&p);
                let _ = actor_patch_meta(st.as_ref(), &caller, &p, ws_patch.clone(), None);
                for ex in &extras {
                    let _ = actor_patch_meta(ex.as_ref(), &caller, &p, ws_patch.clone(), None);
                }
            }
            if let Ok(cid) = canonical_actor_id(&p) {
                let caller = Caller::new(&p);
                let _ = super::watchdog::remove_actor_tags_host(
                    st.as_ref(),
                    &caller,
                    &cid,
                    vec![TAG_STATUS_STARTING.into()],
                );
            }
            mark_actor_offline(st.as_ref(), &p);
            for ex in &extras {
                mark_actor_offline(ex.as_ref(), &p);
            }
        })
        .await;
    }

    async fn after_exit(&self, parent: &str, info: &ChildExitInfo) -> AfterExitReport {
        let this = self.clone();
        let principal = info.principal.clone();
        let exit_binding = self.child_store_binding(&principal);
        let exit_token = exit_binding.as_ref().map(|b| b.token);
        let is_primary_child = exit_binding.as_ref().is_none_or(|b| b.is_primary);
        let (st, extras, pinned_parent, ro) = match exit_binding {
            Some(b) => {
                let extras = if b.is_primary { self.mirrored_extra_stores() } else { Vec::new() };
                let ro = b.mode.is_read_only() || (b.is_primary && self.is_primary_read_only());
                (b.store, extras, Some(b.parent_principal), ro)
            }
            None => (
                self.cfg.store.clone(),
                self.mirrored_extra_stores(),
                None,
                self.is_primary_read_only(),
            ),
        };
        let parent_owned = pinned_parent.unwrap_or_else(|| parent.to_string());
        let delete = info.delete_actor;
        let is_page_out = !delete
            && info.stopped_by_parent
            && info.stop_reason.as_deref() == Some(super::watchdog::REASON_IDLE_PAGE_OUT);
        let is_manual_stop = !delete
            && info.stopped_by_parent
            && info.stop_reason.as_deref().is_some_and(|r| {
                r != super::watchdog::REASON_IDLE_PAGE_OUT && r != "parent_shutdown"
            });
        let stop_reason = info.stop_reason.clone();
        let info_c = info.clone();
        let (report, fork_plan, terminal_actor) = tokio::task::spawn_blocking(move || {
            let mut active_work = actor_active_node_ids(st.as_ref(), &principal);
            let bare = strip_agent_prefix(&principal);
            let cid = canonical_actor_id(bare).unwrap_or_else(|_| format!("agent:{bare}"));
            let existing_actor = actor_get(st.as_ref(), bare).ok().flatten();
            let is_fork = this.role_fork.is_tracked_fork(bare)
                || crate::role_fork::is_fork_spec(&info_c.spec)
                || existing_actor.as_ref().is_some_and(crate::role_fork::is_fork_actor);
            let pool_binding = meta_str(existing_actor.as_ref(), &info_c.spec, "pool_binding");
            let pool_lifecycle = meta_str(existing_actor.as_ref(), &info_c.spec, "pool_lifecycle");
            let has_pool_role =
                meta_str(existing_actor.as_ref(), &info_c.spec, "pool_role").is_some();
            let bound_task_id = meta_str(existing_actor.as_ref(), &info_c.spec, "task_id")
                .or_else(|| meta_str(existing_actor.as_ref(), &info_c.spec, "scope_id"));
            // Evaluate completed `task_review`/`task_claim` steps before actor deletion/retirement
            // clears `review_by` or `working_on` edges so `spawn.exited` reports `clean: true` and
            // avoids spurious `agent.exit` wakes on `lead`.
            let completed_pool_step = !is_fork
                && info_c.clean
                && pool_lifecycle != Some(RoleLifecycle::Standing.as_str())
                && pool_binding.zip(bound_task_id).is_some_and(|(binding, tid)| {
                    is_completed_pool_task_step(st.as_ref(), &cid, binding, tid)
                });
            if completed_pool_step {
                if let Some(tid) = bound_task_id {
                    active_work.retain(|id| id != tid);
                }
            }
            let mut retired_ephemeral = false;
            if ro {
                if delete || is_manual_stop {
                    this.cancel_page_in_retry(&cid);
                }
            } else if delete {
                this.cancel_page_in_retry(&cid);
                let del_caller = Caller::new(bare);
                let _ = actor_delete(st.as_ref(), &del_caller, bare);
                for ex in &extras {
                    let _ = actor_delete(ex.as_ref(), &del_caller, bare);
                }
            } else {
                let exit_caller = Caller::new(bare);
                let _ = super::watchdog::remove_actor_tags_host(
                    st.as_ref(),
                    &exit_caller,
                    &cid,
                    vec![TAG_STATUS_STARTING.into()],
                );
                if is_manual_stop {
                    this.cancel_page_in_retry(&cid);
                    let stop_caller = Caller::new(bare);
                    let _ = actor_patch_meta(
                        st.as_ref(),
                        &stop_caller,
                        bare,
                        [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
                        None,
                    );
                    if let Err(err) = super::watchdog::clear_paged_out_meta(st.as_ref(), bare) {
                        eprintln!("[swarm] failed clearing paged_out on '{bare}': {err}");
                    }
                    for ex in &extras {
                        let _ = actor_patch_meta(
                            ex.as_ref(),
                            &stop_caller,
                            bare,
                            [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
                            None,
                        );
                        let _ = super::watchdog::clear_paged_out_meta(ex.as_ref(), bare);
                    }
                }
                if is_fork {
                    let retire_caller = Caller::new(bare);
                    let reason = stop_reason.as_deref().or(Some("fork_exited"));
                    if let Err(err) =
                        crate::role_fork::retire_fork_actor(st.as_ref(), Some(&retire_caller), bare, reason)
                    {
                        eprintln!("[role_fork] failed retiring fork '{bare}': {err}");
                    }
                    for ex in &extras {
                        let _ = crate::role_fork::retire_fork_actor(
                            ex.as_ref(),
                            Some(&retire_caller),
                            bare,
                            reason,
                        );
                    }
                } else {
                    let is_resumable_stop = !delete
                        && info_c.stopped_by_parent
                        && stop_reason.as_deref()
                            == Some(crate::spawn::STOP_REASON_SUPERVISOR_CONTROL);
                    let retire_ephemeral = !is_page_out
                        && !is_resumable_stop
                        && actor_get(st.as_ref(), bare).ok().flatten().is_some_and(|a| {
                            is_ephemeral_actor(&a) && !super::watchdog::is_paged_out_actor(&a)
                        });
                    if retire_ephemeral {
                        retired_ephemeral = true;
                        let retire_caller = Caller::new(bare);
                        let reason = stop_reason.as_deref().or(Some("exited"));
                        let _ = mark_actor_retired_as(st.as_ref(), Some(&retire_caller), bare, reason);
                        for ex in &extras {
                            let _ = mark_actor_retired_as(ex.as_ref(), Some(&retire_caller), bare, reason);
                        }
                    } else {
                        mark_actor_offline(st.as_ref(), &principal);
                        for ex in &extras {
                            mark_actor_offline(ex.as_ref(), &principal);
                        }
                    }
                }
            }
            let plan = if is_fork {
                this.role_fork.finalize_fork_exit(&info_c, existing_actor.as_ref())
            } else {
                None
            };
            // Keep `lead`'s direct `parent_sink` quiet when a pool child (worker/reviewer) bound
            // to an active `pm-<id>`-shepherded task exits; `TaskDispatcher` and `worker.error`
            // route any failures/handoffs directly to `agent:pm-<id>`. Never suppresses exits of
            // the `pm-<id>` shepherd itself.
            let pm_hint = active_work.first().map(String::as_str).or(bound_task_id);
            let suppress_for_pm = !is_fork
                && has_pool_role
                && pool_binding != Some(PoolBinding::GoalShepherd.as_str())
                && crate::task_shepherd::is_lead_target_sync(st.as_ref(), &parent_owned)
                && crate::task_shepherd::resolve_active_pm_for_actor_sync(
                    st.as_ref(),
                    bare,
                    existing_actor.as_ref(),
                    pm_hint,
                )
                .is_some();
            let suppress_completed_pool = completed_pool_step && active_work.is_empty();
            let suppress_wake = plan
                .as_ref()
                .is_some_and(|p| p.recovery_wake.is_some() || !p.queued_followups.is_empty())
                || suppress_for_pm
                || suppress_completed_pool;
            let terminal_actor = is_fork || retired_ephemeral || ro;
            let suppress_respawn = !is_primary_child && terminal_actor;
            (AfterExitReport { active_work, suppress_wake, suppress_respawn }, plan, terminal_actor)
        })
        .await
        .unwrap_or_else(|_| {
            (
                AfterExitReport { suppress_respawn: !is_primary_child, ..Default::default() },
                None,
                true,
            )
        });
        if let Some(plan) = fork_plan {
            self.deliver_fork_exit_plan(&info.spec.principal, plan).await;
        }
        let respawnable_scheme =
            matches!(info.scheme.as_str(), crate::spawn::PROC_SCHEME | crate::spawn::STDIO_SCHEME);
        if delete
            || is_primary_child
            || terminal_actor
            || info.clean
            || info.stopped_by_parent
            || !respawnable_scheme
        {
            if let Some(tok) = exit_token {
                self.release_child_store_binding(&info.principal, Some(tok));
            }
        }
        report
    }

    async fn request_graceful_stop(
        &self,
        parent: &str,
        principal: &str,
        reason: &str,
    ) -> Result<bool, String> {
        // Do not append a durable Store `shutdown` event on idle page-out: a re-paged-in `proc://`
        // worker with an unconsumed earlier event (or `prev == 0` / large cursor gap) would replay
        // that stale `shutdown` and terminate itself. `inproc://` cancels cooperatively, and
        // `stdio://`/`proc://` drain via stdin EOF + OS SIGTERM -> stop_grace -> SIGKILL.
        if reason == super::watchdog::REASON_IDLE_PAGE_OUT {
            return Ok(false);
        }
        let (st, _, pinned_parent, ro) = self.child_store_and_extras(principal);
        if ro {
            return Ok(false);
        }
        let par = pinned_parent.unwrap_or_else(|| parent.to_string());
        let p = strip_agent_prefix(principal).to_string();
        let r = reason.to_string();
        tokio::task::spawn_blocking(move || {
            let Some(actor) = actor_get(st.as_ref(), &p)? else {
                return Ok(false);
            };
            if actor.offline {
                return Ok(false);
            }
            st.emit_event(
                &Caller::new(&par),
                "shutdown",
                &p,
                Some(json!({ "reason": "agent_reload", "detail": r, "by": par })),
            )?;
            Ok(true)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    async fn terminate_detached_child(
        &self,
        parent: &str,
        principal: &str,
        grace: std::time::Duration,
    ) -> Result<Option<u32>, String> {
        let (st, _, pinned_parent, _) = self.child_store_and_extras(principal);
        let par_bare = strip_agent_prefix(pinned_parent.as_deref().unwrap_or(parent)).to_string();
        let bare = strip_agent_prefix(principal).to_string();
        if bare.is_empty() || bare == par_bare {
            return Ok(None);
        }
        tokio::task::spawn_blocking(move || {
            let Some(actor) = actor_get(st.as_ref(), &bare)? else {
                return Ok(None);
            };
            let owned = actor
                .parent_actor_id()
                .as_deref()
                .map(strip_agent_prefix)
                .is_some_and(|p| p == par_bare);
            if !owned {
                return Ok(None);
            }
            let Some(pid) =
                actor.meta.get("pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok())
            else {
                return Ok(None);
            };
            if crate::role_fork::is_fork_actor(&actor) {
                return Ok(None);
            }
            let trace_id = actor
                .meta
                .get("pool_trace_id")
                .or_else(|| actor.meta.get("trace_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(tid) = trace_id {
                if crate::role_pool::terminate_pool_child_pid(pid, tid, grace) {
                    return Ok(Some(pid));
                }
            }
            Ok(None)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    async fn before_external_register(
        &self,
        parent: &str,
        spec: &ChildSpec,
        endpoint: &str,
        is_reload: bool,
    ) -> Result<(), String> {
        self.before_external_register_with_ctx(parent, spec, endpoint, is_reload, None).await
    }

    async fn before_external_register_with_ctx(
        &self,
        parent: &str,
        spec: &ChildSpec,
        endpoint: &str,
        is_reload: bool,
        caller_ctx: Option<&Context>,
    ) -> Result<(), String> {
        let pin = if is_reload { PinnedLookup::Reload } else { PinnedLookup::Fresh };
        let binding = self.resolve_spawn_store_binding(
            parent,
            &spec.principal,
            caller_ctx,
            StoreAccessKind::Write,
            pin,
        )?;
        let primary_guard = (!binding.is_primary).then(|| self.cfg.store.clone());
        if is_reload {
            if let Some(pri_st) = primary_guard {
                let p = spec.principal.clone();
                let alias = binding.alias.clone();
                tokio::task::spawn_blocking(move || {
                    reject_primary_actor_collision(pri_st.as_ref(), &alias, &p)
                })
                .await
                .map_err(|e| format!("actor_bridge external check join: {e}"))??;
            }
            self.set_child_store_binding(&spec.principal, binding, false);
            return Ok(());
        }
        let st = binding.store.clone();
        let alias = binding.alias.clone();
        let principal = spec.principal.clone();
        let parent_canonical = canonical_actor_id(strip_agent_prefix(&binding.parent_principal))?;
        let ep = validate_endpoint_uri(endpoint)?;
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            if let Some(ref pri_st) = primary_guard {
                reject_primary_actor_collision(pri_st.as_ref(), &alias, &principal)?;
            }
            let Some(existing) = actor_get(st.as_ref(), &principal)? else {
                return Ok(());
            };
            let existing_parent = existing.parent_actor_id().map(|p| {
                canonical_actor_id(strip_agent_prefix(&p)).unwrap_or(p)
            });
            let same_endpoint =
                existing.endpoints.len() == 1 && existing.endpoints[0] == ep;
            if let Some(ref ep_parent) = existing_parent {
                if ep_parent != &parent_canonical {
                    return Err(format!(
                        "cannot overwrite actor '{principal}' owned by '{ep_parent}' with external endpoint '{ep}'"
                    ));
                }
            } else if !existing.offline || (!existing.endpoints.is_empty() && !same_endpoint) {
                return Err(format!(
                    "cannot overwrite existing actor '{principal}' with external endpoint '{ep}'"
                ));
            }
            if !existing.offline && !same_endpoint {
                return Err(format!(
                    "actor '{principal}' is already active at {:?}; stop it before registering '{ep}'",
                    existing.endpoints
                ));
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("actor_bridge external check join: {e}"))??;
        self.set_child_store_binding(&spec.principal, binding, false);
        Ok(())
    }

    async fn send_fallback(
        &self,
        sender: &str,
        target_principal: &str,
        event: Event,
        caller_ctx: Option<&Context>,
    ) -> Result<bool, String> {
        let bare = strip_agent_prefix(target_principal);
        let canonical = canonical_actor_id(bare)?;
        let ctx_peers = match caller_ctx {
            Some(c) => crate::spawn::read_trusted_allowed_peers(&c.trusted())?,
            None => None,
        };
        let (st, caller) = self.resolve_sender_store_and_caller(caller_ctx, sender);
        self.ensure_sender_store_writable(caller_ctx, st.as_ref())?;
        let sender_bare = strip_agent_prefix(sender).to_string();
        let tgt = bare.to_string();
        let (target_roles, external_ok) = {
            let st_check = st.clone();
            let tgt_check = tgt.clone();
            let sender_check = sender_bare.clone();
            tokio::task::spawn_blocking(
                move || -> Result<(Vec<String>, Option<Vec<String>>), String> {
                    let sender_spec_peers = actor_get(st_check.as_ref(), &sender_check)?
                        .and_then(|a| a.spec.get("allowed_peers").cloned())
                        .map(|v| {
                            serde_json::from_value::<Vec<String>>(v).map_err(|e| e.to_string())
                        })
                        .transpose()?
                        .map(|l| {
                            crate::spawn::normalize_allowed_peers_list(
                                &l,
                                "actor.spec.allowed_peers",
                            )
                        })
                        .transpose()?;
                    let eff_peers = crate::spawn::intersect_opt_peers(
                        sender_spec_peers.as_deref(),
                        ctx_peers.as_deref(),
                    );
                    let target_roles = actor_get(st_check.as_ref(), &tgt_check)?
                        .map(|a| a.roles_list())
                        .unwrap_or_default();
                    Ok((target_roles, eff_peers))
                },
            )
            .await
            .map_err(|e| e.to_string())??
        };
        if let Some(ref peers) = external_ok {
            if !crate::spawn::is_peer_allowed_roles(peers, bare, &target_roles) {
                return Err(format!(
                    "peer ACL denied: '{sender_bare}' is not allowed to message '{canonical}' (allowed_peers={peers:?})"
                ));
            }
        }
        if self.relay_to_external_endpoints_in(&st, &canonical, event.clone()).await? {
            return Ok(true);
        }
        tokio::task::spawn_blocking(move || {
            let Some(actor) = actor_get(st.as_ref(), &tgt)? else {
                return Ok(false);
            };
            if actor.offline {
                return Ok(false);
            }
            st.emit_event(&caller, &event.kind, &canonical, Some(event.payload))?;
            Ok(true)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    fn lookup_actor_role(&self, principal: &str) -> Option<String> {
        self.lookup_actor_roles(principal).into_iter().next()
    }

    fn lookup_actor_roles(&self, principal: &str) -> Vec<String> {
        let bare = strip_agent_prefix(principal);
        let (st, _, _, _) = self.child_store_and_extras(bare);
        actor_get(st.as_ref(), bare).ok().flatten().map(|a| a.roles_list()).unwrap_or_default()
    }

    fn reload_candidates(
        &self,
        parent: &str,
    ) -> Result<Vec<(String, Option<String>, bool)>, String> {
        let rows = agent_list(self.cfg.store.as_ref(), None, None)?;
        Ok(rows
            .into_iter()
            .filter(|a| a.short_id() != parent)
            .map(|a| {
                let role = a
                    .handles_list()
                    .into_iter()
                    .find_map(|h| h.strip_prefix("role:").map(str::to_string));
                (a.short_id().to_string(), role, a.offline)
            })
            .collect())
    }
}

fn check_scope_access(
    scope: Option<&TurnStoreScope>,
    alias: &str,
    access: StoreAccessKind,
) -> Result<(), String> {
    let Some(sc) = scope else {
        return Ok(());
    };
    if sc.origin_alias != alias {
        return Err(format!(
            "permission denied: no StoreRouter attached to spawn child in non-primary store '{}'",
            sc.origin_alias
        ));
    }
    let (allowed, label) = match access {
        StoreAccessKind::Read => (&sc.allowed_read, "allowed_read"),
        StoreAccessKind::Write => (&sc.allowed_write, "allowed_write"),
    };
    if !allowed.iter().any(|a| a == alias) {
        return Err(format!(
            "permission denied: store '{alias}' is outside turn_store.{label} (origin='{}')",
            sc.origin_alias
        ));
    }
    Ok(())
}

fn build_child_store_binding(
    alias: String,
    store: Arc<dyn StoreBackend>,
    parent_principal: String,
    is_primary: bool,
    mode: StoreAccessMode,
    entry: Option<&Value>,
    scope: Option<&TurnStoreScope>,
) -> ChildStoreBinding {
    let remote = entry
        .and_then(|e| e.get("remote"))
        .and_then(Value::as_bool)
        .unwrap_or_else(|| is_remote_backend_origin(store.as_ref()))
        || scope.is_some_and(|s| s.origin_remote);
    let path = entry
        .and_then(|e| opt_trimmed(e.get("path").and_then(Value::as_str)))
        .or_else(|| store.path().map(|p| p.to_string_lossy().into_owned()));
    let scope_forces_shared =
        scope.is_some_and(|s| s.origin_profile.trim() != StoreProfile::Personal.as_str());
    let profile = if !is_primary || scope_forces_shared {
        StoreProfile::Shared
    } else {
        match entry.and_then(|e| e.get("profile")) {
            Some(Value::String(p)) => StoreProfile::parse(p).unwrap_or(StoreProfile::Shared),
            None | Some(Value::Null) => {
                resolve_backend_profile(store.as_ref(), true, remote, path.as_deref(), None)
            }
            Some(_) => StoreProfile::Shared,
        }
    };
    let store_uid = entry
        .and_then(|e| opt_trimmed(e.get("store_uid").and_then(Value::as_str)))
        .or_else(|| scope.and_then(|s| opt_trimmed(Some(&s.origin_uid))))
        .or_else(|| {
            (is_primary && !remote)
                .then(|| store.sync_meta().ok().map(|m| m.store_uid))
                .flatten()
        })
        .unwrap_or_default();
    let entry_client_only = match entry.and_then(|e| e.get("client_only")) {
        None | Some(Value::Null) => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => Some(true),
    };
    let client_only = resolve_client_only(is_primary, mode, profile, entry_client_only);
    let shared_execution =
        entry.and_then(|e| e.get("shared_execution")).and_then(Value::as_bool) == Some(true);
    let quota = StoreQuotaMeta::from_trusted_entry(entry, is_primary && profile.is_personal());
    ChildStoreBinding {
        alias,
        store,
        parent_principal,
        is_primary,
        mode,
        profile,
        client_only,
        remote,
        store_uid,
        path,
        shared_execution,
        quota,
        token: 0,
        starting: false,
        release_pending: false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PinnedLookup {
    Fresh,
    Reload,
    Exact(u64),
}

fn reject_primary_actor_collision(
    primary: &dyn StoreBackend,
    alias: &str,
    principal: &str,
) -> Result<(), String> {
    if actor_get(primary, principal)?.is_some() {
        return Err(format!(
            "permission denied: cannot spawn '{principal}' in non-primary store '{alias}' because an actor with that principal exists in the primary store"
        ));
    }
    Ok(())
}

impl ActorBridge {
    async fn before_spawn_inner(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
        caller_ctx: Option<&Context>,
        pin: PinnedLookup,
    ) -> Result<BeforeSpawnPatch, String> {
        let binding = self.resolve_spawn_store_binding(
            parent,
            &spec.principal,
            caller_ctx,
            StoreAccessKind::Write,
            pin,
        )?;
        let st = binding.store.clone();
        let primary_guard = (!binding.is_primary).then(|| self.cfg.store.clone());
        let alias_c = binding.alias.clone();
        let extras = if binding.is_primary {
            self.mirrored_extra_stores()
        } else {
            Vec::new()
        };
        let this = self.clone();
        let parent_s = binding.parent_principal.clone();
        let mut resolved = spec.clone();
        let spec_c = spec.clone();

        // Synchronous Store Actor pre-commit (`tags: ["actor", "agent", "status:starting", ...]`)
        // so Store-scope `PoolCaps`, `ModelPoolCaps`, and `DefaultStorePolicy` can veto BEFORE launch.
        let model_out = tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
            if let Some(ref pri_st) = primary_guard {
                reject_primary_actor_collision(pri_st.as_ref(), &alias_c, &spec_c.principal)?;
            }
            let existing = actor_get(st.as_ref(), &spec_c.principal)?;
            if existing.as_ref().is_some_and(is_peer_runtime_actor) {
                return Err(format!(
                    "actor '{}' is managed by packages/agents peer runtime and cannot be spawned natively",
                    spec_c.principal
                ));
            }
            let (tags, handles, spec_json, mut meta, model) = this.build_actor_tags_and_body(
                st.as_ref(),
                &parent_s,
                &spec_c,
                child_depth,
                existing.as_ref(),
                true,
            );
            let is_fork = actor_has_fork_marker(&tags, Some(&meta));
            crate::edges::validate_spawn_child_ownership(st.as_ref(), &parent_s, &spec_c.principal, is_fork)?;
            let is_fresh = !is_reload && existing.is_none();
            let initial_head_seq = is_fresh.then(|| st.head_seq().unwrap_or(0));
            if let Some(seq) = initial_head_seq {
                meta["last_seq"] = json!(seq);
            }
            let mut delegated_tags: Vec<String> =
                handles.iter().filter(|h| h.starts_with("role:")).cloned().collect();
            if delegated_tags.is_empty() {
                delegated_tags.push("actor".into());
            }
            actor_upsert_host_spawn(
                st.as_ref(),
                &Caller::new(&spec_c.principal),
                ActorUpsertReq {
                    id: Some(spec_c.principal.clone()),
                    tags,
                    handles: handles.clone(),
                    endpoints: Some(Vec::new()),
                    spec: Some(spec_json.clone()),
                    meta: Some(meta.clone()),
                    ..Default::default()
                },
                &delegated_tags,
            )?;
            this.set_fresh_spawn_principal(&spec_c.principal, is_fresh);
            if let Some(seq) = initial_head_seq {
                let _ = crate::edges::watcher_cursor_set(st.as_ref(), &spec_c.principal, seq);
            }
            for ex in &extras {
                let mut ex_meta = meta.clone();
                let ex_head_seq = (!is_reload).then(|| ex.head_seq().unwrap_or(0));
                if let Some(seq) = ex_head_seq {
                    ex_meta["last_seq"] = json!(seq);
                }
                let _ = actor_upsert_host_spawn(
                    ex.as_ref(),
                    &Caller::new(&spec_c.principal),
                    ActorUpsertReq {
                        id: Some(spec_c.principal.clone()),
                        handles: handles.clone(),
                        spec: Some(spec_json.clone()),
                        meta: Some(ex_meta),
                        ..Default::default()
                    },
                    &delegated_tags,
                );
                if let Some(seq) = ex_head_seq {
                    let _ = crate::edges::watcher_cursor_set(ex.as_ref(), &spec_c.principal, seq);
                }
            }
            Ok(model)
        })
        .await
        .map_err(|e| format!("actor_bridge pre-commit join: {e}"))??;

        if resolved.model.is_none() {
            resolved.model = model_out;
        }
        self.set_child_store_binding(&resolved.principal, binding.clone(), true);

        // Mint primary child-scoped HMAC auth token strictly in env (never in `argv`), and never
        // hand the primary Store's socket or token to a child bound to a non-primary Store.
        let mut env = BTreeMap::new();
        let mut extra_args = Vec::new();
        if let Some(pending) = self.role_fork.take_pending_launch(&resolved.principal) {
            let scrubbed = (!binding.is_primary).then(non_primary_scrubbed_store_env);
            for (k, v) in pending.env {
                let blocked = k == STORE_AUTH_TOKEN_ENV
                    || k == crate::process::ENV_STORE_ADMIN_TOKEN
                    || scrubbed.as_ref().is_some_and(|s| s.contains(&k));
                if !blocked {
                    env.insert(k, v);
                }
            }
            extra_args = pending.extra_args;
        }
        if binding.is_primary {
            if let Some(ref sock) = self.cfg.store_socket {
                env.insert(STORE_SOCKET_ENV.into(), sock.to_string_lossy().into_owned());
            }
            if let Some(tok) = self.mint_child_token(&resolved.principal) {
                env.insert(STORE_AUTH_TOKEN_ENV.into(), tok);
            }
        } else {
            env.insert(ENV_ORIGIN_STORE_ALIAS.into(), binding.alias.clone());
            let bare_parent = strip_agent_prefix(&binding.parent_principal).trim();
            if !bare_parent.is_empty() {
                env.insert(ENV_PARENT_AGENT_ID.into(), bare_parent.to_string());
            }
            if !binding.store_uid.is_empty() {
                env.insert(ENV_ORIGIN_STORE_UID.into(), binding.store_uid.clone());
            }
            if caller_ctx.is_none() {
                if let Some(ref p) = binding.path {
                    if redact_store_uri(p) != *p {
                        env.insert(STORE_BACKEND_ENV_TARGET.into(), p.clone());
                    } else {
                        extra_args.extend(["--store".into(), p.clone()]);
                    }
                }
            }
        }

        Ok(BeforeSpawnPatch { env, extra_args, resolved_spec: Some(resolved) })
    }

    fn resolve_spawn_store_binding(
        &self,
        parent: &str,
        principal: &str,
        caller_ctx: Option<&Context>,
        access: StoreAccessKind,
        pin: PinnedLookup,
    ) -> Result<ChildStoreBinding, String> {
        let Some(c) = caller_ctx else {
            let pinned = self.child_store_binding(principal);
            match pin {
                PinnedLookup::Exact(tok) => {
                    let Some(p) = pinned.filter(|b| !b.is_primary && b.token == tok) else {
                        return Err(format!(
                            "permission denied: pinned store binding for '{principal}' is no longer active"
                        ));
                    };
                    if access == StoreAccessKind::Write && p.mode.is_read_only() {
                        return Err(format!(
                            "permission denied: store '{}' is mounted read-only (mode=ro)",
                            p.alias
                        ));
                    }
                    return Ok(p);
                }
                PinnedLookup::Reload => {
                    if let Some(mut p) = pinned {
                        if p.is_primary && self.is_primary_read_only() {
                            p.mode = StoreAccessMode::Ro;
                            p.client_only = true;
                        }
                        if access == StoreAccessKind::Write && p.mode.is_read_only() {
                            return Err(format!(
                                "permission denied: store '{}' is mounted read-only (mode=ro)",
                                p.alias
                            ));
                        }
                        return Ok(p);
                    }
                }
                PinnedLookup::Fresh => {
                    if let Some(p) = pinned.filter(|b| !b.is_primary) {
                        return Err(format!(
                            "permission denied: principal '{principal}' is still bound to non-primary store '{}' (active or pending restart)",
                            p.alias
                        ));
                    }
                }
            }
            // Background spawns never inherit `base_ctx.trusted()["turn_store"]`; read only
            // primary attachment metadata from `base_ctx` so they stay pinned to primary.
            let base = self.cfg.spawn.base_context();
            let base_trusted = base.as_ref().map(ContextToolExt::trusted);
            let base_stores = base_trusted.as_deref().map(trusted_stores_map).transpose()?.flatten();
            let base_pri = base_trusted.as_deref().map(trusted_primary_store).transpose()?.flatten();
            let base_router = base.as_ref().and_then(|b| {
                resolve_ctx_turn_resolver(b, self.effective_store_host(Some(b)).as_deref())
            });
            let alias = base_pri
                .as_ref()
                .map(|p| p.alias.clone())
                .or_else(|| self.registered_primary().map(|p| p.alias))
                .or_else(|| {
                    base_router.as_ref().and_then(|r| {
                        r.resolve_turn_store(None, None, StoreAccessKind::Read)
                            .ok()
                            .map(|s| s.alias)
                    })
                })
                .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
            let is_ro =
                self.is_primary_read_only() || base.as_ref().is_some_and(ctx_primary_is_read_only);
            if access == StoreAccessKind::Write && is_ro {
                return Err(format!(
                    "permission denied: store '{alias}' is mounted read-only (mode=ro)"
                ));
            }
            let mode = if is_ro { StoreAccessMode::Ro } else { StoreAccessMode::Rw };
            let entry = base_stores.and_then(|m| m.get(&alias));
            return Ok(build_child_store_binding(
                alias,
                self.cfg.store.clone(),
                parent.to_string(),
                true,
                mode,
                entry,
                None,
            ));
        };

        let trusted = c.trusted();
        let scope = turn_store_scope_from_trusted(&trusted)?;
        let stores_map = trusted_stores_map(&trusted)?;
        let pri = trusted_primary_store(&trusted)?;
        let reg_pri = self.registered_primary();
        let caller_sid = opt_trimmed(trusted.get("spawn_id").and_then(Value::as_str));
        let anchor_primary = |alias: &str, mut is_pri: bool| -> bool {
            if reg_pri.as_ref().is_some_and(|rp| rp.alias != alias) {
                is_pri = false;
            }
            if caller_sid
                .as_deref()
                .and_then(|sid| self.child_store_binding(sid))
                .is_some_and(|b| !b.is_primary)
            {
                is_pri = false;
            }
            is_pri
        };

        let host = self.effective_store_host(Some(c));
        let (alias, store, parent_principal, is_primary, is_ro) =
            if let Some(router) = resolve_ctx_turn_resolver(c, host.as_deref()) {
                let slot = router.resolve_turn_store(None, Some(&trusted), access)?;
                let is_pri = anchor_primary(&slot.alias, slot.primary);
                let ro = router
                    .resolve_turn_store(Some(&slot.alias), None, StoreAccessKind::Write)
                    .is_err()
                    || trusted_store_is_read_only(&trusted, &slot.alias)?
                    || (is_pri && self.is_primary_read_only());
                let st = if is_pri {
                    self.cfg.store.clone()
                } else {
                    caller_sid
                        .as_deref()
                        .and_then(|sid| self.child_store_binding(sid))
                        .filter(|b| b.alias == slot.alias)
                        .map_or_else(|| Arc::clone(&slot.backend), |b| b.store)
                };
                let par = if is_pri {
                    parent.to_string()
                } else {
                    caller_for_store_ctx(&trusted, Some(&slot.alias), None, &slot.default_caller)
                        .principal
                };
                (slot.alias.clone(), st, par, is_pri, ro)
            } else if let Some(att) = resolve_ctx_attached_backend(c, host.as_deref()) {
                check_scope_access(scope.as_ref(), &att.alias, access)?;
                let is_pri = anchor_primary(&att.alias, att.primary);
                let ro = trusted_store_is_read_only(&trusted, &att.alias)?
                    || (is_pri && self.is_primary_read_only());
                let par = if is_pri {
                    parent.to_string()
                } else {
                    let def = Caller::new(att.principal.as_deref().unwrap_or(parent));
                    caller_for_store_ctx(&trusted, Some(&att.alias), None, &def).principal
                };
                (att.alias.clone(), Arc::clone(&att.backend), par, is_pri, ro)
            } else {
                let alias = pri
                    .as_ref()
                    .map(|p| p.alias.clone())
                    .or_else(|| reg_pri.as_ref().map(|p| p.alias.clone()))
                    .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
                check_scope_access(scope.as_ref(), &alias, access)?;
                let is_pri = anchor_primary(&alias, true);
                if !is_pri {
                    return Err(format!(
                        "permission denied: no StoreRouter attached to spawn child in non-primary store '{alias}'"
                    ));
                }
                let ro = trusted_store_is_read_only(&trusted, &alias)?
                    || pri.as_ref().is_some_and(|p| p.read_only)
                    || self.is_primary_read_only();
                (alias, self.cfg.store.clone(), parent.to_string(), true, ro)
            };

        if access == StoreAccessKind::Write && is_ro {
            return Err(format!(
                "permission denied: store '{alias}' is mounted read-only (mode=ro)"
            ));
        }
        if access == StoreAccessKind::Write {
            if let Some(pinned) = self.child_store_binding(principal) {
                if pinned.alias != alias || pinned.is_primary != is_primary {
                    return Err(format!(
                        "permission denied: principal '{principal}' is still bound to store '{}' (active or pending restart)",
                        pinned.alias
                    ));
                }
            }
        }
        let mode = if is_ro { StoreAccessMode::Ro } else { StoreAccessMode::Rw };
        let entry = stores_map.and_then(|m| m.get(&alias));
        Ok(build_child_store_binding(
            alias,
            store,
            parent_principal,
            is_primary,
            mode,
            entry,
            scope.as_ref(),
        ))
    }
}

fn narrow_child_turn_store(
    binding: &ChildStoreBinding,
    prior: Option<&TurnStoreScope>,
) -> Option<TurnStoreScope> {
    let same = prior.filter(|sc| sc.origin_alias == binding.alias);
    if same.is_none() && binding.is_primary && binding.profile.is_personal() {
        return None;
    }
    let allowed_read = match same {
        Some(sc) if !sc.allowed_read.iter().any(|a| a == &binding.alias) => Vec::new(),
        _ => vec![binding.alias.clone()],
    };
    let allowed_write = if binding.mode.is_read_only() {
        Vec::new()
    } else {
        match same {
            Some(sc) if !sc.allowed_write.iter().any(|a| a == &binding.alias) => Vec::new(),
            _ => vec![binding.alias.clone()],
        }
    };
    let raw_prov = match same {
        None => "request",
        Some(sc) => match sc.provenance.trim() {
            "directive" => "directive",
            "" | "request" => "request",
            _ => "untrusted_data",
        },
    };
    let provenance = if !binding.profile.is_personal() && raw_prov == "directive" {
        "request"
    } else {
        raw_prov
    };
    Some(TurnStoreScope {
        origin_alias: binding.alias.clone(),
        origin_uid: binding.store_uid.clone(),
        origin_profile: binding.profile.as_str().to_string(),
        origin_remote: binding.remote,
        acl_hash: same.map(|s| s.acl_hash.clone()).unwrap_or_default(),
        allowed_read,
        allowed_write,
        initiating_principal: same.map(|s| s.initiating_principal.clone()).unwrap_or_default(),
        provenance: provenance.to_string(),
        partition_key: same.and_then(|s| s.partition_key.clone()),
    })
}

/// Re-binds an `inproc://` child `Context` onto `child_store` (already scoped to `agent:<principal>`
/// either via `SharedInproc` or child-HMAC-authenticated `Rpc`), refreshing `AttachedStore`,
/// `StoreHandle`, `StoreRouter`, `trusted["stores"]`, `trusted["turn_store"]`, `store://` emission,
/// and every Store/Swarm tool already present on `child_ctx` so zero tool calls inherit the
/// parent's `Caller`, sibling Stores, or widen the parent's tool surface.
fn rebind_inproc_child_store(
    child_ctx: &mut Context,
    child_store: Arc<dyn StoreBackend>,
    binding: &ChildStoreBinding,
    principal: &str,
    role: Option<&str>,
    warm_state_seed: HashMap<String, Value>,
) -> Result<(), String> {
    use impromptu_core::tool::FuncToolExt as _;

    let bare = strip_agent_prefix(principal);
    let canonical = canonical_actor_id(bare)?;
    let child_caller = Caller::raw(canonical.clone());
    let parent_trusted = child_ctx.trusted();
    let prior_scope = turn_store_scope_from_trusted(&parent_trusted)?;
    child_ctx.set_trusted("principal", json!(&canonical));
    if !binding.is_primary {
        let bare_parent = strip_agent_prefix(&binding.parent_principal);
        child_ctx.set_trusted("parent_agent_id", json!(bare_parent));
        if let Some(mut se) = parent_trusted.get("spawn_env").and_then(Value::as_object).cloned() {
            se.remove(STORE_AUTH_TOKEN_ENV);
            se.remove(crate::process::ENV_STORE_ADMIN_TOKEN);
            for key in non_primary_scrubbed_store_env() {
                se.remove(&key);
            }
            if !bare_parent.trim().is_empty() {
                se.insert(ENV_PARENT_AGENT_ID.into(), json!(bare_parent.trim()));
            }
            child_ctx.set_trusted("spawn_env", Value::Object(se));
        }
    }
    let child_get = scoped_backend_state_fn(Arc::clone(&child_store), &canonical);
    let child_put: StatePutFn = if binding.mode.is_read_only() {
        let ro_alias = binding.alias.clone();
        Arc::new(move |_| {
            let msg = format!("permission denied: store '{ro_alias}' is mounted read-only (mode=ro)");
            Box::pin(async move { Err(msg) })
        })
    } else {
        scoped_backend_state_put_fn(Arc::clone(&child_store), &canonical)
    };
    if warm_state_seed.is_empty() {
        child_ctx.set_state_io(child_get, child_put);
    } else {
        let seed = Arc::new(warm_state_seed);
        let cow_get: StateFn = Arc::new(move |key: String| {
            let child_get = Arc::clone(&child_get);
            let fallback = seed.get(&key).cloned();
            Box::pin(async move {
                match child_get(key).await? {
                    Some(v) => Ok(Some(v)),
                    None => Ok(fallback),
                }
            })
        });
        child_ctx.set_state_io(cow_get, child_put);
    }
    let primary_target = binding
        .path
        .clone()
        .or_else(|| child_store.path().map(|p| p.to_string_lossy().into_owned()));
    let path_pb = primary_target
        .as_deref()
        .filter(|t| !is_remote_store_target(t) && !is_memory_target(t))
        .map(PathBuf::from);
    child_ctx.extensions.insert(AttachedBackend {
        alias: binding.alias.clone(),
        backend: Arc::clone(&child_store),
        principal: Some(bare.to_string()),
        role: role.map(str::to_string),
        primary: true,
        watcher: None,
    });
    let mut store_entry = json!({
        "principal": &canonical,
        "role": role,
        "path": binding.path,
        "primary": true,
        "mode": binding.mode.as_str(),
        "profile": binding.profile.as_str(),
        "client_only": binding.client_only,
        "remote": binding.remote,
        "store_uid": binding.store_uid,
    });
    if binding.shared_execution {
        store_entry["shared_execution"] = json!(true);
    }
    let is_personal = binding.is_primary && binding.profile.is_personal();
    binding.quota.apply_to(&mut store_entry, is_personal, false);
    let mut child_stores_map = Map::new();
    child_stores_map.insert(binding.alias.clone(), store_entry);
    child_ctx.set_trusted(TRUSTED_STORES_KEY, Value::Object(child_stores_map));
    match narrow_child_turn_store(binding, prior_scope.as_ref()) {
        Some(sc) => {
            let mut val = serde_json::to_value(&sc).map_err(|e| e.to_string())?;
            binding.quota.apply_to(&mut val, is_personal, true);
            child_ctx.set_trusted(TRUSTED_TURN_STORE, val);
        }
        None => {
            child_ctx.remove_trusted(TRUSTED_TURN_STORE);
        }
    }
    let mut fresh_ctx = Context::default();
    let child_host: Option<Arc<dyn SwarmStoreHost>> = ctx_swarm_store_host(child_ctx);
    let child_tools: Arc<dyn TurnStoreResolver> = if let Some(ref h) = child_host {
        let resolver = h.bind_inproc_child_store(
            child_ctx,
            &mut fresh_ctx,
            BindInprocChildStoreReq {
                alias: binding.alias.clone(),
                child_store: Arc::clone(&child_store),
                child_caller: child_caller.clone(),
                bare_principal: bare.to_string(),
                canonical_principal: canonical.clone(),
                role: role.map(str::to_string),
                mode: binding.mode,
                primary_target,
                primary_path: path_pb,
            },
        )?;
        child_ctx.extensions.insert(Arc::clone(&resolver));
        resolver
    } else {
        if binding.mode.is_read_only() {
            let ro_alias = binding.alias.clone();
            child_ctx.emit_handler(
                "store",
                Func::on("store.emit_ro", std::iter::empty::<&str>(), move |_, _| {
                    let msg = format!(
                        "permission denied: store '{ro_alias}' is mounted read-only (mode=ro)"
                    );
                    async move { Err(msg) }
                }),
            );
        } else {
            child_ctx.emit_handler(
                "store",
                backend_emit_func(Arc::clone(&child_store), child_caller.clone()),
            );
        }
        let slots = vec![SwarmBackendSlot {
            alias: binding.alias.clone(),
            backend: child_store,
            default_caller: child_caller,
            primary: true,
        }];
        let modes = BTreeMap::from([(binding.alias.clone(), binding.mode)]);
        let router: Arc<dyn TurnStoreResolver> =
            Arc::new(SwarmBackendRouter::from_slots(slots)?.with_modes(modes));
        child_ctx.extensions.insert(Arc::clone(&router));
        router
    };
    let shared_tools = crate::store_host::SharedTurnStoreResolver(Arc::clone(&child_tools));
    register_agent_tools(&mut fresh_ctx, &shared_tools);
    register_swarm_domain_tools(&mut fresh_ctx, &shared_tools);
    let should_rebind = |f: &Func| f.is_tool() || f.name == crate::PULSE_COLLECT_WAITING;
    let fresh_map: HashMap<String, Func> = fresh_ctx
        .funcs
        .into_iter()
        .filter(should_rebind)
        .map(|f| (f.name.clone(), f))
        .collect();
    for func in &mut child_ctx.funcs {
        if should_rebind(func) {
            if let Some(replacement) = fresh_map.get(&func.name) {
                *func = replacement.clone();
            }
        }
    }
    Ok(())
}

fn meta_str<'a>(actor: Option<&'a Actor>, spec: &'a ChildSpec, key: &str) -> Option<&'a str> {
    let pick =
        |v: &'a Value| v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    actor.and_then(|a| pick(&a.meta)).or_else(|| pick(&spec.meta))
}

fn is_completed_pool_task_step(
    store: &dyn StoreBackend,
    actor_id: &str,
    pool_binding: &str,
    task_id: &str,
) -> bool {
    let is_review = pool_binding == PoolBinding::TaskReview.as_str();
    let is_claim = pool_binding == PoolBinding::TaskClaim.as_str();
    if !is_review && !is_claim {
        return false;
    }
    let Some(task) = store.node_get(task_id).ok().flatten().filter(|n| !n.deleted) else {
        return false;
    };
    if crate::waiting::is_inactive_work_node(&task) {
        return true;
    }
    let status = crate::store_util::status_of(&task.tags, &task.body);
    if is_review {
        status.as_deref() == Some(crate::review_gate::STATUS_APPROVED_NAME)
            || actor_has_fresh_review_verdict(store, actor_id, &task, None)
    } else {
        matches!(
            status.as_deref(),
            Some(
                crate::review_gate::STATUS_IN_REVIEW_NAME
                    | crate::review_gate::STATUS_APPROVED_NAME
            )
        )
    }
}

fn is_ephemeral_spec(spec: &ChildSpec) -> bool {
    let is_protected = spec.tags.iter().any(|t| is_standing_lifecycle_tag(t));
    if is_protected {
        return false;
    }
    spec.keep_alive == Some(false)
        || spec.meta.get("ephemeral").and_then(Value::as_bool) == Some(true)
        || spec.tags.iter().any(|t| {
            let low = t.trim().to_ascii_lowercase();
            low == "ephemeral" || low.starts_with("ephemeral_for:")
        })
}

#[cfg(test)]
mod tests {
    use impromptu_store::Store;
    use super::*;
    use crate::actor_bridge::ActorBridgeConfig;
    use crate::actors::set_working_on;
    use crate::agent_types::PoolBinding;
    use crate::edges::{
        EDGE_KIND_ABOUT, EDGE_KIND_APPROVES, EDGE_KIND_ASSIGNED_TO, EDGE_KIND_CITES,
        EDGE_KIND_CLAIMS, EDGE_KIND_MENTIONS, EDGE_KIND_REPLIES_TO, EDGE_KIND_REQUESTS_CHANGES,
        EDGE_KIND_REVIEW_BY, EDGE_KIND_SUBTASK_OF,
    };
    use crate::spawn::{Spawn, SpawnConfig};
    use impromptu_core::state::{CommitOp, Handle};
    use impromptu_store::in_memory_store;

    fn make_bridge(store: &Store) -> ActorBridge {
        let spawn = Spawn::new(SpawnConfig {
            self_principal: "lead".into(),
            is_lead: true,
            persistent: false,
            ..SpawnConfig::default()
        });
        ActorBridge::new(ActorBridgeConfig::new(store.clone(), spawn.handle()))
    }

    fn seed_actor(store: &Store, bare: &str, tags: Vec<String>, meta: Value) {
        let mut all_tags = vec!["actor".to_string(), "agent".to_string()];
        let mut delegated: Vec<String> =
            tags.iter().filter(|t| t.starts_with("role:")).cloned().collect();
        if delegated.is_empty() {
            delegated.push("actor".into());
        }
        all_tags.extend(tags);
        actor_upsert_host_spawn(
            store,
            &Caller::new(bare),
            ActorUpsertReq {
                id: Some(bare.into()),
                tags: all_tags,
                meta: Some(meta),
                ..Default::default()
            },
            &delegated,
        )
        .unwrap();
    }

    fn seed_task_node(store: &Store, id: &str, status: &str, extra_tags: &[&str], mut body: Value) {
        let mut tags = vec!["task".to_string(), format!("status:{status}")];
        for t in extra_tags {
            tags.push((*t).to_string());
        }
        if let Some(obj) = body.as_object_mut() {
            obj.entry("title").or_insert_with(|| json!(format!("Title {id}")));
            obj.entry("status").or_insert_with(|| json!(status));
        }
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags,
                    owner: "agent:lead".into(),
                    body,
                }],
            )
            .unwrap();
    }

    fn put_edge(store: &Store, actor: &str, src: &str, dst: Handle, kind: &str) -> i64 {
        let res = store
            .commit_as(
                &Caller::new(actor),
                &[],
                &[CommitOp::PutEdge {
                    actor: canonical_actor_id(actor).unwrap_or_else(|_| actor.into()),
                    src: src.into(),
                    dst,
                    kind: Some(kind.into()),
                }],
            )
            .unwrap();
        res.edges[0].created_at
    }

    fn exit_info(principal: &str, clean: bool, delete_actor: bool, meta: Value) -> ChildExitInfo {
        ChildExitInfo {
            principal: principal.into(),
            scheme: "proc".into(),
            endpoint: format!("proc://{principal}"),
            pid: Some(42),
            exit_code: Some(if clean { 0 } else { 1 }),
            summary: if clean { "exit_code=0".into() } else { "exit_code=1".into() },
            clean,
            stopped_by_parent: false,
            stop_reason: None,
            delete_actor,
            uptime_ms: 200,
            log_tail: None,
            spec: ChildSpec {
                principal: principal.into(),
                keep_alive: Some(false),
                meta,
                ..ChildSpec::default()
            },
        }
    }

    fn wait_next_ms(after_ms: i64) {
        while impromptu_core::state::epoch_now_ms() <= after_ms {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[test]
    fn actor_active_node_ids_ignores_non_work_edges_messages_inactive_and_completed_reviews() {
        let store = in_memory_store();
        seed_actor(&store, "rev-a", vec!["role:reviewer".into()], json!({}));
        let rev_handle = Handle::Agent("rev-a".into());

        // Active in_progress task linked only via non-work edges must never pollute active_work.
        seed_task_node(&store, "t-non-work", "in_progress", &[], json!({}));
        for kind in [EDGE_KIND_ABOUT, EDGE_KIND_MENTIONS, EDGE_KIND_CITES, EDGE_KIND_REPLIES_TO] {
            put_edge(&store, "lead", "t-non-work", rev_handle.clone(), kind);
        }

        // Message and post nodes linked via assigned_to/mentions must be ignored.
        for (mid, tag) in [("msg-1", "message"), ("post-1", "post")] {
            store
                .commit_as(
                    &Caller::new("lead"),
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(mid.into()),
                        tags: vec![tag.into()],
                        owner: "agent:lead".into(),
                        body: json!({ "body": "hello" }),
                    }],
                )
                .unwrap();
            put_edge(&store, "lead", mid, rev_handle.clone(), EDGE_KIND_ASSIGNED_TO);
            put_edge(&store, "lead", mid, rev_handle.clone(), EDGE_KIND_MENTIONS);
        }

        // Terminal / inactive / deleted nodes linked via assigned_to must be ignored.
        seed_task_node(&store, "t-done", "done", &[], json!({}));
        seed_task_node(&store, "t-archived", "archived", &[], json!({}));
        seed_task_node(&store, "t-superseded", "in_progress", &["superseded"], json!({}));
        seed_task_node(&store, "t-resolved", "in_progress", &[], json!({ "resolved": true }));
        seed_task_node(&store, "t-deleted", "in_progress", &[], json!({}));
        for tid in ["t-done", "t-archived", "t-superseded", "t-resolved", "t-deleted"] {
            put_edge(&store, "lead", tid, rev_handle.clone(), EDGE_KIND_ASSIGNED_TO);
        }
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::DeleteNode { id: "t-deleted".into(), actor: "agent:lead".into() }],
            )
            .unwrap();

        // review_by-only tasks that left in_review (approved / done / in_progress) are excluded.
        seed_task_node(&store, "t-rev-approved", "approved", &[], json!({}));
        seed_task_node(&store, "t-rev-done", "done", &[], json!({}));
        seed_task_node(&store, "t-rev-ip", "in_progress", &[], json!({}));
        for tid in ["t-rev-approved", "t-rev-done", "t-rev-ip"] {
            put_edge(&store, "lead", tid, rev_handle.clone(), EDGE_KIND_REVIEW_BY);
        }

        // review_by-only in_review task with a fresh current-round approves edge (2/2 quorum).
        seed_task_node(&store, "t-rev-quorum", "in_review", &[], json!({ "required_approvals": 2 }));
        put_edge(&store, "lead", "t-rev-quorum", rev_handle.clone(), EDGE_KIND_REVIEW_BY);
        put_edge(
            &store,
            "rev-a",
            "agent:rev-a",
            Handle::Node("t-rev-quorum".into()),
            EDGE_KIND_APPROVES,
        );

        // review_by-only in_review task with NO verdict stays active.
        seed_task_node(&store, "t-rev-open", "in_review", &[], json!({}));
        put_edge(&store, "lead", "t-rev-open", rev_handle.clone(), EDGE_KIND_REVIEW_BY);

        // review_by-only in_review task with a STALE prior-round requests_changes edge stays active.
        seed_task_node(&store, "t-rev-stale", "in_review", &[], json!({}));
        let stale_ts = put_edge(
            &store,
            "rev-a",
            "agent:rev-a",
            Handle::Node("t-rev-stale".into()),
            EDGE_KIND_REQUESTS_CHANGES,
        );
        wait_next_ms(stale_ts);
        let rb_ts =
            put_edge(&store, "lead", "t-rev-stale", rev_handle.clone(), EDGE_KIND_REVIEW_BY);
        assert!(stale_ts < rb_ts);

        // Active in_progress task linked via assigned_to and claims stays active.
        seed_task_node(&store, "t-assigned", "in_progress", &[], json!({}));
        put_edge(&store, "lead", "t-assigned", rev_handle.clone(), EDGE_KIND_ASSIGNED_TO);
        seed_task_node(&store, "t-claimed", "in_progress", &[], json!({}));
        put_edge(&store, "lead", "t-claimed", rev_handle, EDGE_KIND_CLAIMS);

        assert_eq!(
            actor_active_node_ids(&store, "rev-a"),
            vec![
                "t-assigned".to_string(),
                "t-claimed".to_string(),
                "t-rev-open".to_string(),
                "t-rev-stale".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn after_exit_task_review_completed_and_incomplete_cases() {
        let store = in_memory_store();
        let bridge = make_bridge(&store);

        // 1. Clean exit on approved task (even with review_by + working_on still attached).
        let meta_app = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "pool_lifecycle": "scoped",
            "task_id": "t-app",
        });
        seed_actor(&store, "rev-app", vec!["ephemeral".into()], meta_app.clone());
        seed_task_node(&store, "t-app", "approved", &[], json!({}));
        put_edge(&store, "lead", "t-app", Handle::Agent("rev-app".into()), EDGE_KIND_REVIEW_BY);
        set_working_on(&store, &Caller::new("rev-app"), Some("t-app")).unwrap();
        let rep = bridge.after_exit("lead", &exit_info("rev-app", true, false, meta_app)).await;
        assert!(rep.active_work.is_empty(), "{rep:?}");
        assert!(rep.suppress_wake, "{rep:?}");

        // 2. Clean exit on 2/2 quorum task still in_review with fresh same-ms approves edge.
        let meta_q2 = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-q2",
        });
        seed_actor(&store, "rev-q2", vec!["ephemeral".into()], meta_q2.clone());
        let now = impromptu_core::state::epoch_now_ms();
        seed_task_node(
            &store,
            "t-q2",
            "in_review",
            &[],
            json!({ "required_approvals": 2, "stage_entered_ms": now }),
        );
        put_edge(&store, "lead", "t-q2", Handle::Agent("rev-q2".into()), EDGE_KIND_REVIEW_BY);
        put_edge(
            &store,
            "rev-q2",
            "agent:rev-q2",
            Handle::Node("t-q2".into()),
            EDGE_KIND_APPROVES,
        );
        let rep = bridge.after_exit("lead", &exit_info("rev-q2", true, false, meta_q2)).await;
        assert!(rep.active_work.is_empty(), "{rep:?}");
        assert!(rep.suppress_wake, "{rep:?}");

        // 3. Clean exit after fresh requests_changes moved task to in_progress, even if
        //    stage_entered_ms was bumped after the verdict edge.
        let meta_chg = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-chg",
        });
        seed_actor(&store, "rev-chg", vec!["ephemeral".into()], meta_chg.clone());
        seed_task_node(&store, "t-chg", "in_review", &[], json!({}));
        put_edge(&store, "lead", "t-chg", Handle::Agent("rev-chg".into()), EDGE_KIND_REVIEW_BY);
        let chg_ts = put_edge(
            &store,
            "rev-chg",
            "agent:rev-chg",
            Handle::Node("t-chg".into()),
            EDGE_KIND_REQUESTS_CHANGES,
        );
        seed_task_node(
            &store,
            "t-chg",
            "in_progress",
            &[],
            json!({ "stage_entered_ms": chg_ts + 50 }),
        );
        let rep = bridge.after_exit("lead", &exit_info("rev-chg", true, false, meta_chg)).await;
        assert!(rep.active_work.is_empty(), "{rep:?}");
        assert!(rep.suppress_wake, "{rep:?}");

        // 4. Resumed reviewer exiting cleanly on re-entered in_review task with STALE prior-round
        //    requests_changes edge (both older than review_by and older than stage_entered_ms).
        let meta_stale = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-stale",
        });
        seed_actor(&store, "rev-stale", vec!["ephemeral".into()], meta_stale.clone());
        seed_task_node(&store, "t-stale", "in_review", &[], json!({}));
        let old_ts = put_edge(
            &store,
            "rev-stale",
            "agent:rev-stale",
            Handle::Node("t-stale".into()),
            EDGE_KIND_REQUESTS_CHANGES,
        );
        wait_next_ms(old_ts);
        let new_rb_ts = put_edge(
            &store,
            "lead",
            "t-stale",
            Handle::Agent("rev-stale".into()),
            EDGE_KIND_REVIEW_BY,
        );
        assert!(old_ts < new_rb_ts);
        let rep =
            bridge.after_exit("lead", &exit_info("rev-stale", true, false, meta_stale)).await;
        assert_eq!(rep.active_work, vec!["t-stale".to_string()], "{rep:?}");
        assert!(!rep.suppress_wake, "{rep:?}");

        // 5. Stale verdict rejected via stage_entered_ms even without review_by refresh.
        let meta_stage = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-stage-stale",
        });
        seed_actor(&store, "rev-stage", vec!["ephemeral".into()], meta_stage.clone());
        seed_task_node(&store, "t-stage-stale", "in_review", &[], json!({}));
        put_edge(
            &store,
            "lead",
            "t-stage-stale",
            Handle::Agent("rev-stage".into()),
            EDGE_KIND_REVIEW_BY,
        );
        let prev_chg_ts = put_edge(
            &store,
            "rev-stage",
            "agent:rev-stage",
            Handle::Node("t-stage-stale".into()),
            EDGE_KIND_REQUESTS_CHANGES,
        );
        seed_task_node(
            &store,
            "t-stage-stale",
            "in_review",
            &[],
            json!({ "stage_entered_ms": prev_chg_ts + 10 }),
        );
        let rep =
            bridge.after_exit("lead", &exit_info("rev-stage", true, false, meta_stage)).await;
        assert_eq!(rep.active_work, vec!["t-stage-stale".to_string()], "{rep:?}");
        assert!(!rep.suppress_wake, "{rep:?}");

        // 6. Non-clean exit stays loud even when task is already approved/done.
        let meta_crash = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-app",
        });
        seed_actor(&store, "rev-crash", vec!["ephemeral".into()], meta_crash.clone());
        let rep =
            bridge.after_exit("lead", &exit_info("rev-crash", false, false, meta_crash)).await;
        assert!(!rep.suppress_wake, "{rep:?}");

        // 7. Remaining unrelated active_work stays loud while completed bound task is dropped.
        let meta_extra = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-app",
        });
        seed_actor(&store, "rev-extra", vec!["ephemeral".into()], meta_extra.clone());
        seed_task_node(&store, "t-other", "in_progress", &[], json!({}));
        put_edge(&store, "lead", "t-other", Handle::Agent("rev-extra".into()), EDGE_KIND_ASSIGNED_TO);
        set_working_on(&store, &Caller::new("rev-extra"), Some("t-app")).unwrap();
        let rep =
            bridge.after_exit("lead", &exit_info("rev-extra", true, false, meta_extra)).await;
        assert_eq!(rep.active_work, vec!["t-other".to_string()], "{rep:?}");
        assert!(!rep.suppress_wake, "{rep:?}");

        // 8. Missing or deleted bound task (or missing task_id/scope_id) stays loud.
        for (name, meta) in [
            (
                "rev-missing",
                json!({
                    "pool_binding": PoolBinding::TaskReview.as_str(),
                    "pool_role": "reviewer",
                    "task_id": "t-does-not-exist",
                }),
            ),
            (
                "rev-no-id",
                json!({
                    "pool_binding": PoolBinding::TaskReview.as_str(),
                    "pool_role": "reviewer",
                }),
            ),
        ] {
            seed_actor(&store, name, vec!["ephemeral".into()], meta.clone());
            let rep = bridge.after_exit("lead", &exit_info(name, true, false, meta)).await;
            assert!(!rep.suppress_wake, "{name}: {rep:?}");
        }
        seed_task_node(&store, "t-del-bound", "approved", &[], json!({}));
        store
            .commit_as(
                &Caller::new("lead"),
                &[],
                &[CommitOp::DeleteNode { id: "t-del-bound".into(), actor: "agent:lead".into() }],
            )
            .unwrap();
        let meta_del = json!({
            "pool_binding": PoolBinding::TaskReview.as_str(),
            "pool_role": "reviewer",
            "task_id": "t-del-bound",
        });
        seed_actor(&store, "rev-del", vec!["ephemeral".into()], meta_del.clone());
        let rep = bridge.after_exit("lead", &exit_info("rev-del", true, false, meta_del)).await;
        assert!(!rep.suppress_wake, "{rep:?}");
    }

    #[tokio::test]
    async fn after_exit_task_claim_and_deleted_actor_fallback_cases() {
        let store = in_memory_store();
        let bridge = make_bridge(&store);

        // Completed statuses (in_review, approved, done) drop bound task and suppress wake.
        for (idx, status) in ["in_review", "approved", "done"].iter().enumerate() {
            let tid = format!("t-claim-ok-{idx}");
            let wid = format!("w-claim-ok-{idx}");
            let meta = json!({
                "pool_binding": PoolBinding::TaskClaim.as_str(),
                "pool_role": "worker",
                "task_id": tid,
            });
            seed_actor(&store, &wid, vec!["ephemeral".into()], meta.clone());
            seed_task_node(&store, &tid, status, &[], json!({}));
            put_edge(&store, "lead", &tid, Handle::Agent(wid.clone()), EDGE_KIND_ASSIGNED_TO);
            set_working_on(&store, &Caller::new(&wid), Some(&tid)).unwrap();
            let rep = bridge.after_exit("lead", &exit_info(&wid, true, false, meta)).await;
            assert!(rep.active_work.is_empty(), "{status}: {rep:?}");
            assert!(rep.suppress_wake, "{status}: {rep:?}");
        }

        // Incomplete statuses stay loud with active_work preserved.
        for (idx, status) in ["todo", "in_progress", "blocked", "needs_decision"].iter().enumerate()
        {
            let tid = format!("t-claim-open-{idx}");
            let wid = format!("w-claim-open-{idx}");
            let meta = json!({
                "pool_binding": PoolBinding::TaskClaim.as_str(),
                "pool_role": "worker",
                "task_id": tid,
            });
            seed_actor(&store, &wid, vec!["ephemeral".into()], meta.clone());
            seed_task_node(&store, &tid, status, &[], json!({}));
            put_edge(&store, "lead", &tid, Handle::Agent(wid.clone()), EDGE_KIND_ASSIGNED_TO);
            let rep = bridge.after_exit("lead", &exit_info(&wid, true, false, meta)).await;
            assert_eq!(rep.active_work, vec![tid], "{status}: {rep:?}");
            assert!(!rep.suppress_wake, "{status}: {rep:?}");
        }

        // Already-deleted actor (existing_actor == None) falls back to info.spec.meta.
        seed_task_node(&store, "t-gone-actor", "in_review", &[], json!({}));
        let meta_gone = json!({
            "pool_binding": PoolBinding::TaskClaim.as_str(),
            "pool_role": "worker",
            "scope_id": "t-gone-actor",
        });
        let rep =
            bridge.after_exit("lead", &exit_info("w-already-deleted", true, true, meta_gone)).await;
        assert!(rep.active_work.is_empty(), "{rep:?}");
        assert!(rep.suppress_wake, "{rep:?}");

        // Non-clean task_claim exit stays loud even on in_review task.
        let meta_crash = json!({
            "pool_binding": PoolBinding::TaskClaim.as_str(),
            "pool_role": "worker",
            "task_id": "t-gone-actor",
        });
        let rep = bridge
            .after_exit("lead", &exit_info("w-crashed-claim", false, false, meta_crash))
            .await;
        assert!(!rep.suppress_wake, "{rep:?}");
    }

    #[tokio::test]
    async fn after_exit_keeps_non_pool_shepherd_and_role_pool_loud_and_preserves_pm_suppression() {
        let store = in_memory_store();
        let bridge = make_bridge(&store);

        // Non-pool oneshot, GoalShepherd, and PoolBinding::Role must NOT suppress wake.
        for (name, meta) in [
            ("oneshot-direct", json!({})),
            (
                "pm-goal-1",
                json!({
                    "pool_binding": PoolBinding::GoalShepherd.as_str(),
                    "pool_role": "pm",
                    "scope_id": "t-parent",
                }),
            ),
            (
                "role-child-1",
                json!({
                    "pool_binding": PoolBinding::Role.as_str(),
                    "pool_role": "ops",
                    "task_id": "t-done-role",
                }),
            ),
        ] {
            seed_task_node(&store, "t-done-role", "done", &[], json!({}));
            seed_actor(&store, name, vec!["ephemeral".into()], meta.clone());
            let rep = bridge.after_exit("lead", &exit_info(name, true, false, meta)).await;
            assert!(!rep.suppress_wake, "{name}: {rep:?}");
        }

        // PM-shepherded multi-child parent task: even when existing_actor is already None and
        // active_work is empty (and even on non-clean exit), suppress_for_pm still resolves the
        // active PM via info.spec.meta (pool_role + task_id fallback hint).
        seed_actor(
            &store,
            "pm-parent-1",
            vec!["ephemeral".into(), "role:pm".into()],
            json!({
                "pool_binding": PoolBinding::GoalShepherd.as_str(),
                "pool_role": "pm",
                "scope_id": "t-parent-1",
            }),
        );
        seed_task_node(
            &store,
            "t-parent-1",
            "in_progress",
            &[],
            json!({ "owner": "agent:pm-parent-1" }),
        );
        for child in ["t-child-1", "t-child-2"] {
            seed_task_node(&store, child, "in_progress", &[], json!({}));
            put_edge(
                &store,
                "lead",
                child,
                Handle::Node("t-parent-1".into()),
                EDGE_KIND_SUBTASK_OF,
            );
        }
        let meta_pm_worker = json!({
            "pool_binding": PoolBinding::TaskClaim.as_str(),
            "pool_role": "worker",
            "task_id": "t-child-1",
        });
        let rep = bridge
            .after_exit("lead", &exit_info("w-deleted-pm-child", false, true, meta_pm_worker))
            .await;
        assert!(rep.active_work.is_empty(), "{rep:?}");
        assert!(
            rep.suppress_wake,
            "deleted pool child on active PM-shepherded task must still suppress lead wake: {rep:?}"
        );
    }

    #[test]
    fn m2_2a22_ec4_next_principal_store_members_only_multi_user_and_parity() {
        let (base, store, state) = super::super::tests::probed_store();
        for human_id in ["human:worker1", "human:helper1", "human:Helper1"] {
            base.commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(human_id.into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: impromptu_core::state::STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        }
        assert!(base.node_get(impromptu_store::policy::STORE_META_NODE_ID).unwrap().is_none());

        let bridge = make_bridge(&store);

        // SingleUser with absent store_members keeps existing behavior.
        assert_eq!(bridge.next_principal("worker").unwrap().as_deref(), Some("worker1"));
        assert_eq!(bridge.next_principal("helper").unwrap().as_deref(), Some("helper1"));
        assert_eq!(bridge.next_principal("Helper").unwrap().as_deref(), Some("Helper1"));

        // SingleUser with empty store_members keeps existing behavior.
        super::super::tests::seed_store_members(&base, &[]);
        assert_eq!(bridge.next_principal("worker").unwrap().as_deref(), Some("worker1"));
        assert_eq!(bridge.next_principal("helper").unwrap().as_deref(), Some("helper1"));
        assert_eq!(bridge.next_principal("Helper").unwrap().as_deref(), Some("Helper1"));

        // store_members-only MultiUser (store:meta still absent) skips colliding human short IDs.
        super::super::tests::seed_store_members(&base, &[("human:alice", "owner", "active")]);
        assert!(base.node_get(impromptu_store::policy::STORE_META_NODE_ID).unwrap().is_none());
        for (role, expected) in [
            ("worker", "worker2"),
            ("helper", "helper2"),
            ("Helper", "Helper2"),
        ] {
            state.lock().unwrap().reset_counts();
            assert_eq!(bridge.next_principal(role).unwrap().as_deref(), Some(expected), "{role}");
            let st = state.lock().unwrap();
            assert_eq!(st.table_query_limits, vec![Some(1)], "{role}");
            assert!(st.table_gets.is_empty(), "{role}");
            assert_eq!(st.ddl_calls, 0, "{role}");
        }

        // store_members probe errors propagate fail-closed.
        state.lock().unwrap().fail_table_query =
            Some("permission denied: store_members probe failed".into());
        let err = bridge.next_principal("worker").unwrap_err();
        assert!(err.contains("permission denied: store_members probe failed"), "{err}");

        // Owned-agent allocation (self_owner.is_some()) stays unchanged without probing.
        let owned_spawn = Spawn::new(SpawnConfig {
            self_principal: "alice--lead".into(),
            is_lead: true,
            persistent: false,
            ..SpawnConfig::default()
        });
        let owned_bridge =
            ActorBridge::new(ActorBridgeConfig::new(store.clone(), owned_spawn.handle()));
        state.lock().unwrap().reset_counts();
        assert_eq!(
            owned_bridge.next_principal("worker").unwrap().as_deref(),
            Some("alice--worker1")
        );
        assert!(state.lock().unwrap().table_query_limits.is_empty());
    }
}

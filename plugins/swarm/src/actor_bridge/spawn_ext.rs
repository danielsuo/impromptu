//! `SpawnExtension` implementation for `ActorBridge` and `inproc://` Store re-binding.

use super::store_wiring::register_agent_tools;
use super::{ActorBridge, TAG_STATUS_STARTING};
use crate::actors::{
    actor_active_node_ids, actor_delete, actor_get, actor_patch_meta, actor_upsert_host_spawn,
    agent_list, canonical_actor_id, is_ephemeral_actor, mark_actor_offline, mark_actor_retired_as,
    next_worker_principal, strip_agent_prefix, ActorUpsertReq, META_MANUALLY_STOPPED, TAG_ACTOR,
    TAG_AGENT, TAG_OFFLINE,
};
use crate::process::{opt_trimmed, validate_child_id};
use crate::spawn::{
    validate_endpoint_uri, AfterExitReport, BeforeSpawnPatch, ChildExitInfo, ChildSpec,
    InprocOptions, InprocStateMode, SpawnExtension,
};
use crate::tools::register_swarm_domain_tools;
use async_trait::async_trait;
use impromptu_core::{Context, Event, Func, StateFn};
use impromptu_core::config::{match_role_entry, try_load_config_section};
use impromptu_turn::ContextTurnExt;
use impromptu_store::{
    AttachedStore, Caller, OpenedStore, Store, StoreOpenParams, StoreRouter, StoreServerOpener,
    StoreSlot, DEFAULT_STORE_ALIAS, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_ENV,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[async_trait]
impl SpawnExtension for ActorBridge {
    fn next_principal(&self, role: &str) -> Result<Option<String>, String> {
        if role.eq_ignore_ascii_case("worker") {
            let live = self.cfg.spawn.list(None, false);
            let extra: Vec<&str> = live.iter().map(|s| s.principal.as_str()).collect();
            return next_worker_principal(&self.cfg.store, extra).map(Some);
        }
        let existing = agent_list(&self.cfg.store, None, None)?;
        let taken: HashSet<String> = existing.into_iter().map(|a| a.short_id().to_string()).collect();
        let self_p = self.cfg.spawn.config().self_principal;
        for i in 1..10_000u32 {
            let cand = format!("{role}{i}");
            if cand != self_p && !taken.contains(&cand) && !self.cfg.spawn.is_running(&cand) {
                return Ok(Some(cand));
            }
        }
        Ok(None)
    }

    fn load_saved_spec(&self, principal: &str) -> Result<Option<ChildSpec>, String> {
        let Some(actor) = actor_get(&self.cfg.store, principal)? else {
            return Ok(None);
        };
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
        Ok(Some(ChildSpec {
            target: saved_target,
            principal: validate_child_id(actor.short_id())?,
            inproc: saved_inproc,
            role,
            model,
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
        let r = role.trim();
        if r.is_empty() {
            return Err("role must not be empty".into());
        }
        if let Some(cp) = self.cfg.config_path.as_ref().filter(|p| p.exists()) {
            let roles: BTreeMap<String, Value> = try_load_config_section(cp, "roles")?;
            if !roles.is_empty()
                && match_role_entry(&roles, Some(r)).is_none()
                && !matches!(r, "worker" | "lead" | "reviewer")
                && !crate::role_fork::config_declares_pool_role(cp, r)?
                && self.role_fork.config().policy_for_role(Some(r)).is_none()
            {
                return Err(format!("unknown role '{r}' (not defined in [roles])"));
            }
        }
        Ok(())
    }

    async fn before_spawn(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        is_reload: bool,
    ) -> Result<BeforeSpawnPatch, String> {
        let st = self.cfg.store.clone();
        let this = self.clone();
        let parent_s = parent.to_string();
        let mut resolved = spec.clone();
        let spec_c = spec.clone();

        // Synchronous Store Actor pre-commit (`tags: ["actor", "agent", "status:starting", ...]`)
        // so Store-scope `PoolCaps`, `ModelPoolCaps`, and `DefaultStorePolicy` can veto BEFORE launch.
        let model_out = tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
            let existing = actor_get(&st, &spec_c.principal)?;
            let (tags, handles, spec_json, mut meta, model) = this.build_actor_tags_and_body(
                &parent_s,
                &spec_c,
                child_depth,
                existing.as_ref(),
                true,
            );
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
                &st,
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
                let _ = crate::edges::watcher_cursor_set(&st, &spec_c.principal, seq);
            }
            for ex in &this.cfg.extra_stores {
                let mut ex_meta = meta.clone();
                let ex_head_seq = (!is_reload).then(|| ex.head_seq().unwrap_or(0));
                if let Some(seq) = ex_head_seq {
                    ex_meta["last_seq"] = json!(seq);
                }
                let _ = actor_upsert_host_spawn(
                    ex,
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
                    let _ = crate::edges::watcher_cursor_set(ex, &spec_c.principal, seq);
                }
            }
            Ok(model)
        })
        .await
        .map_err(|e| format!("actor_bridge pre-commit join: {e}"))??;

        if resolved.model.is_none() {
            resolved.model = model_out;
        }

        // Mint child-scoped HMAC auth token strictly in env (never in `argv`).
        let mut env = BTreeMap::new();
        let mut extra_args = Vec::new();
        if let Some(pending) = self.role_fork.take_pending_launch(&resolved.principal) {
            for (k, v) in pending.env {
                if k != STORE_AUTH_TOKEN_ENV && k != crate::process::ENV_STORE_ADMIN_TOKEN {
                    env.insert(k, v);
                }
            }
            extra_args = pending.extra_args;
        }
        if let Some(ref sock) = self.cfg.store_socket {
            env.insert(STORE_SOCKET_ENV.into(), sock.to_string_lossy().into_owned());
        }
        if let Some(tok) = self.mint_child_token(&resolved.principal) {
            env.insert(STORE_AUTH_TOKEN_ENV.into(), tok);
        }

        Ok(BeforeSpawnPatch {
            env,
            extra_args,
            resolved_spec: Some(resolved),
        })
    }

    async fn attach_inproc_child(
        &self,
        _parent: &str,
        spec: &ChildSpec,
        options: &InprocOptions,
        child_ctx: &mut Context,
        _child_cancel: &CancellationToken,
    ) -> Result<(), String> {
        let canonical = canonical_actor_id(strip_agent_prefix(&spec.principal))?;
        let child_store = match options.state_mode {
            InprocStateMode::SharedInproc => {
                self.cfg.store.clone().with_caller(Caller::raw(canonical))
            }
            InprocStateMode::Rpc => {
                let this = self.clone();
                let p = spec.principal.clone();
                tokio::task::spawn_blocking(move || this.open_inproc_rpc_store(&p))
                    .await
                    .map_err(|e| format!("actor_bridge inproc rpc join: {e}"))??
            }
        };
        // On warm forks, snapshot inherited read/skill state from the parent's `StateFn` before
        // rebinding `state_io` to `agent:<child>` so the child gets a copy-on-write fork-point view
        // (e.g. `SafeFs` `fs.read_set` and `skills.loaded`) without re-reading files, while all
        // child writes go strictly to `agent:<child>` and never mutate parent state.
        let mut warm_state_seed: HashMap<String, Value> = HashMap::new();
        if options.fork_mode == crate::spawn::InprocForkMode::Warm {
            if let Some(parent_state) = child_ctx.state_fn() {
                for key in ["fs.read_set", "skills.loaded"] {
                    if let Ok(Some(val)) = parent_state(key.to_string()).await {
                        if !val.is_null() {
                            warm_state_seed.insert(key.to_string(), val);
                        }
                    }
                }
            }
        }
        rebind_inproc_child_store(
            child_ctx,
            child_store,
            &spec.principal,
            spec.role.as_deref(),
            warm_state_seed,
        )?;
        let mut sp = child_ctx.system_prompt();
        if !sp.trim().is_empty() && !sp.contains(super::REPLY_BOUNDARY_PROMPT) {
            impromptu_core::config::append_system_prompt(&mut sp, super::REPLY_BOUNDARY_PROMPT);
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
        let this = self.clone();
        let parent_s = parent.to_string();
        let spec_c = spec.clone();
        let actor_ep = validate_endpoint_uri(endpoint)?;
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let st = &this.cfg.store;
            let existing = actor_get(st, &spec_c.principal)?;
            let (tags, handles, spec_json, mut meta, _) = this.build_actor_tags_and_body(
                &parent_s,
                &spec_c,
                child_depth,
                existing.as_ref(),
                false,
            );
            if let Some(p) = pid {
                meta["pid"] = json!(p);
            }
            let mut delegated_tags: Vec<String> =
                handles.iter().filter(|h| h.starts_with("role:")).cloned().collect();
            if delegated_tags.is_empty() {
                delegated_tags.push("actor".into());
            }
            actor_upsert_host_spawn(
                st,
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
                st,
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
        .map_err(|e| format!("actor_bridge after_started join: {e}"))?
    }

    async fn rollback_failed_spawn(&self, _parent: &str, spec: &ChildSpec, _error: &str) {
        let st = self.cfg.store.clone();
        let extras = self.cfg.extra_stores.clone();
        let p = spec.principal.clone();
        let was_fresh = self.take_fresh_spawn_principal(&p);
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
            let existing = actor_get(&st, &p).ok().flatten();
            let existing_paged_out =
                existing.as_ref().is_some_and(super::watchdog::is_paged_out_actor);
            let existing_has_ws = existing.as_ref().is_some_and(|a| {
                opt_trimmed(a.meta.get("workspace_id").and_then(Value::as_str)).is_some()
            });
            if ephemeral && was_fresh && !spec_has_ws && !existing_paged_out && !existing_has_ws {
                let caller = Caller::new(&p);
                let _ = actor_delete(&st, &caller, &p);
                for ex in &extras {
                    let _ = actor_delete(ex, &caller, &p);
                }
                return;
            }
            if !ws_patch.is_empty() {
                let caller = Caller::new(&p);
                let _ = actor_patch_meta(&st, &caller, &p, ws_patch.clone(), None);
                for ex in &extras {
                    let _ = actor_patch_meta(ex, &caller, &p, ws_patch.clone(), None);
                }
            }
            if let Ok(cid) = canonical_actor_id(&p) {
                let caller = Caller::new(&p);
                let _ = super::watchdog::remove_actor_tags_host(
                    &st,
                    &caller,
                    &cid,
                    vec![TAG_STATUS_STARTING.into()],
                );
            }
            mark_actor_offline(&st, &p);
            for ex in &extras {
                mark_actor_offline(ex, &p);
            }
        })
        .await;
    }

    async fn after_exit(&self, _parent: &str, info: &ChildExitInfo) -> AfterExitReport {
        let this = self.clone();
        let principal = info.principal.clone();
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
        let (report, fork_plan) = tokio::task::spawn_blocking(move || {
            let active_work = actor_active_node_ids(&this.cfg.store, &principal);
            let bare = strip_agent_prefix(&principal);
            let cid = canonical_actor_id(bare).unwrap_or_else(|_| format!("agent:{bare}"));
            let existing_actor = actor_get(&this.cfg.store, bare).ok().flatten();
            let is_fork = this.role_fork.is_tracked_fork(bare)
                || crate::role_fork::is_fork_spec(&info_c.spec)
                || existing_actor.as_ref().is_some_and(crate::role_fork::is_fork_actor);
            if delete {
                this.cancel_page_in_retry(&cid);
                let del_caller = Caller::new(bare);
                let _ = actor_delete(&this.cfg.store, &del_caller, bare);
                for ex in &this.cfg.extra_stores {
                    let _ = actor_delete(ex, &del_caller, bare);
                }
            } else {
                let exit_caller = Caller::new(bare);
                let _ = super::watchdog::remove_actor_tags_host(
                    &this.cfg.store,
                    &exit_caller,
                    &cid,
                    vec![TAG_STATUS_STARTING.into()],
                );
                if is_manual_stop {
                    this.cancel_page_in_retry(&cid);
                    let stop_caller = Caller::new(bare);
                    let _ = actor_patch_meta(
                        &this.cfg.store,
                        &stop_caller,
                        bare,
                        [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
                        None,
                    );
                    if let Err(err) = super::watchdog::clear_paged_out_meta(&this.cfg.store, bare) {
                        eprintln!("[swarm] failed clearing paged_out on '{bare}': {err}");
                    }
                    for ex in &this.cfg.extra_stores {
                        let _ = actor_patch_meta(
                            ex,
                            &stop_caller,
                            bare,
                            [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
                            None,
                        );
                        let _ = super::watchdog::clear_paged_out_meta(ex, bare);
                    }
                }
                if is_fork {
                    let retire_caller = Caller::new(bare);
                    let reason = stop_reason.as_deref().or(Some("fork_exited"));
                    if let Err(err) = crate::role_fork::retire_fork_actor(
                        &this.cfg.store,
                        Some(&retire_caller),
                        bare,
                        reason,
                    ) {
                        eprintln!("[role_fork] failed retiring fork '{bare}': {err}");
                    }
                    for ex in &this.cfg.extra_stores {
                        let _ = crate::role_fork::retire_fork_actor(
                            ex,
                            Some(&retire_caller),
                            bare,
                            reason,
                        );
                    }
                } else {
                    let retire_ephemeral = !is_page_out
                        && actor_get(&this.cfg.store, bare)
                            .ok()
                            .flatten()
                            .is_some_and(|a| {
                                is_ephemeral_actor(&a) && !super::watchdog::is_paged_out_actor(&a)
                            });
                    if retire_ephemeral {
                        let retire_caller = Caller::new(bare);
                        let reason = stop_reason.as_deref().or(Some("exited"));
                        let _ = mark_actor_retired_as(
                            &this.cfg.store,
                            Some(&retire_caller),
                            bare,
                            reason,
                        );
                        for ex in &this.cfg.extra_stores {
                            let _ = mark_actor_retired_as(ex, Some(&retire_caller), bare, reason);
                        }
                    } else {
                        mark_actor_offline(&this.cfg.store, &principal);
                        for ex in &this.cfg.extra_stores {
                            mark_actor_offline(ex, &principal);
                        }
                    }
                }
            }
            let plan = if is_fork {
                this.role_fork.finalize_fork_exit_sync(
                    &this.cfg.store,
                    &info_c,
                    existing_actor.as_ref(),
                )
            } else {
                None
            };
            let suppress_wake = plan.is_some();
            (AfterExitReport { active_work, suppress_wake }, plan)
        })
        .await
        .unwrap_or_else(|_| (AfterExitReport::default(), None));
        if let Some(plan) = fork_plan {
            self.deliver_fork_exit_plan(plan).await;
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
        let st = self.cfg.store.clone();
        let par = parent.to_string();
        let p = strip_agent_prefix(principal).to_string();
        let r = reason.to_string();
        tokio::task::spawn_blocking(move || {
            let Some(actor) = actor_get(&st, &p)? else {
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

    async fn before_external_register(
        &self,
        parent: &str,
        spec: &ChildSpec,
        endpoint: &str,
        is_reload: bool,
    ) -> Result<(), String> {
        if is_reload {
            return Ok(());
        }
        let st = self.cfg.store.clone();
        let principal = spec.principal.clone();
        let parent_canonical = canonical_actor_id(strip_agent_prefix(parent))?;
        let ep = validate_endpoint_uri(endpoint)?;
        tokio::task::spawn_blocking(move || -> Result<(), String> {
            let Some(existing) = actor_get(&st, &principal)? else {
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
        .map_err(|e| format!("actor_bridge external check join: {e}"))?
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
        if self.relay_to_external_endpoints(&canonical, event.clone()).await? {
            return Ok(true);
        }
        let (st, caller) = self.resolve_sender_store_and_caller(caller_ctx, sender);
        let tgt = bare.to_string();
        tokio::task::spawn_blocking(move || {
            let Some(actor) = actor_get(&st, &tgt)? else {
                return Ok(false);
            };
            if actor.offline {
                return Ok(false);
            }
            st.emit_event(
                &caller,
                &event.kind,
                &canonical,
                Some(event.payload),
            )?;
            Ok(true)
        })
        .await
        .map_err(|e| e.to_string())?
    }

    fn reload_candidates(&self, parent: &str) -> Result<Vec<(String, Option<String>, bool)>, String> {
        let rows = agent_list(&self.cfg.store, None, None)?;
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

pub(super) struct InprocSharedStoreOpener {
    pub(super) store: Store,
}

impl StoreServerOpener for InprocSharedStoreOpener {
    fn open(
        &self,
        _params: &StoreOpenParams,
    ) -> Result<OpenedStore, impromptu_core::rpc::RpcError> {
        Ok(OpenedStore {
            backend: Arc::clone(self.store.backend()),
            backend_name: "inproc-rpc".into(),
            path: None,
            shared_hooks: self.store.hooks().cloned(),
        })
    }
}

/// Re-binds an `inproc://` child `Context` onto `child_store` (already scoped to `agent:<principal>`
/// either via `SharedInproc` or child-HMAC-authenticated `Rpc`), refreshing `AttachedStore`,
/// `store://` emission, and every Store/Swarm tool already present on `child_ctx` so zero tool
/// calls inherit the parent's `Caller` or widen the parent's tool surface.
fn rebind_inproc_child_store(
    child_ctx: &mut Context,
    child_store: Store,
    principal: &str,
    role: Option<&str>,
    warm_state_seed: HashMap<String, Value>,
) -> Result<(), String> {
    use impromptu_turn::FuncToolExt as _;

    let bare = strip_agent_prefix(principal);
    let canonical = canonical_actor_id(bare)?;
    let child_caller = Caller::raw(canonical.clone());
    child_ctx.set_trusted("principal", json!(&canonical));
    let child_get = child_store.scoped_state_fn(&canonical);
    let child_put = child_store.scoped_state_put_fn(&canonical);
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
    child_ctx.extensions.insert(AttachedStore {
        alias: DEFAULT_STORE_ALIAS.into(),
        store: child_store.clone(),
        principal: Some(bare.to_string()),
        role: role.map(str::to_string),
        primary: true,
        watcher: None,
    });
    child_ctx.emit_handler(
        "store",
        impromptu_store::store_emit_func(child_store.clone(), child_caller.clone()),
    );

    let slots = vec![StoreSlot {
        alias: DEFAULT_STORE_ALIAS.into(),
        store: child_store,
        default_caller: child_caller,
        primary: true,
    }];
    let child_tools = StoreRouter::from_stores(slots)?;

    let mut fresh_ctx = Context::default();
    child_tools.clone().register(&mut fresh_ctx);
    register_agent_tools(&mut fresh_ctx, &child_tools);
    register_swarm_domain_tools(&mut fresh_ctx, &child_tools);
    let fresh_map: HashMap<String, Func> = fresh_ctx
        .funcs
        .into_iter()
        .filter(Func::is_tool)
        .map(|f| (f.name.clone(), f))
        .collect();
    for func in &mut child_ctx.funcs {
        if func.is_tool() {
            if let Some(replacement) = fresh_map.get(&func.name) {
                *func = replacement.clone();
            }
        }
    }
    Ok(())
}

fn is_ephemeral_spec(spec: &ChildSpec) -> bool {
    let is_protected = spec.tags.iter().any(|t| {
        matches!(
            t.trim().to_ascii_lowercase().as_str(),
            "standing" | "service" | "role:standing" | "role:service"
        )
    });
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

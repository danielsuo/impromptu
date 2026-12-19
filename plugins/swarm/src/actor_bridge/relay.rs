//! Symmetric wake/human relay, child HMAC token minting, in-proc RPC store opening, and control-event dispatch.

use super::spawn_ext::InprocSharedStoreOpener;
use super::{ActorBridge, HUMAN_SCHEME, TAG_STATUS_STARTING};
use crate::actors::{
    actor_delete, actor_get, actor_handles_for, actor_patch_meta, agent_list, canonical_actor_id,
    is_retired_actor, mark_actor_offline, mark_actor_retired_as, strip_agent_prefix,
    strip_human_prefix, Actor, META_MANUALLY_STOPPED, TAG_STANDING, TAG_USER_CREATED,
};
use crate::edges::{
    configure_swarm_store, is_authorized_supervisor_caller, is_swarm_control_event,
    is_urgent_event, watcher_cursor_get, watcher_cursor_set, with_swarm_watch_defaults,
    EDGE_KIND_SUBSCRIBES,
};
use crate::process::opt_trimmed;
use crate::spawn::{
    parse_emit_scheme, AgentReloadArgs, AgentSpawnArgs, AgentStartArgs, AgentStopArgs, ChildSpec,
    InprocOptions, SpawnWorkspace, AGENT_SCHEME, INPROC_SCHEME, PROC_SCHEME, STDIO_SCHEME,
};
use impromptu_core::{Context, Event};
use impromptu_host::ContextTurnExt;
use impromptu_store::{
    build_store_registry_with_auth, generate_store_secret, mint_principal_token_for_socket,
    mint_store_auth_token,
    watcher::{build_mid_turn_preview_event, has_matching_event_between},
    AttachedStore, Caller, RpcStoreBackend, Store, StoreEvent, StoreOpenParams,
    StoreServerAuth, StoreServerOpener, StoreWatchFilter, DEFAULT_AUTH_SCOPE,
};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Matches `StoreWatcher`'s 5,000-event quiet-gap checkpoint so a mid-turn relay never triggers
/// an unbounded scan; wider gaps conservatively leave the child's cursor for its own watcher.
const MAX_CURSOR_GAP_SCAN: u64 = 5_000;

/// Returns `true` only when advancing `canonical_actor_id`'s shared `watcher_cursors` row from
/// `prev` to `seq` cannot skip an unconsumed matching or control event in `(prev, seq)`.
fn can_advance_watcher_cursor(
    st: &Store,
    canonical_actor_id: &str,
    prev: u64,
    seq: u64,
) -> Result<bool, String> {
    if seq <= prev {
        return Ok(false);
    }
    if seq == prev + 1 {
        return Ok(true);
    }
    if seq - prev > MAX_CURSOR_GAP_SCAN {
        return Ok(false);
    }
    let mut targets = vec![canonical_actor_id.to_string()];
    let mut push_target = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && !targets.iter().any(|x| x == t) {
            targets.push(t.to_string());
        }
    };
    let short = strip_agent_prefix(canonical_actor_id);
    push_target(short);
    let mut exclude_self = true;
    if let Some(actor) = actor_get(st, canonical_actor_id)? {
        for h in actor.handles_list() {
            push_target(&h);
        }
        for obj in [&actor.spec, &actor.meta] {
            if obj.get("exclude_self").and_then(Value::as_bool) == Some(false) {
                exclude_self = false;
            }
            if let Some(ch) = obj.get("channel").and_then(Value::as_str).map(str::trim) {
                if !ch.is_empty() {
                    push_target(ch);
                    let bare = ch.strip_prefix("channel:").unwrap_or(ch);
                    push_target(&format!("channel:{bare}"));
                    push_target(&format!("node:channel:{bare}"));
                }
            }
            if let Some(wt) = obj.get("watch_targets").and_then(Value::as_array) {
                for t in wt.iter().filter_map(Value::as_str) {
                    push_target(t);
                }
            }
            // If the actor declares kind/mention/tag watch filters, its watcher may match events
            // outside its explicit targets; decline to fast-forward across a gap.
            let has_extra_filter = ["watch_kinds", "watch_mentions", "watch_tags"].iter().any(|k| {
                obj.get(*k).is_some_and(|v| {
                    !v.is_null()
                        && v.as_array().is_none_or(|a| !a.is_empty())
                        && v.as_object().is_none_or(|o| !o.is_empty())
                        && v.as_str().is_none_or(|s| !s.trim().is_empty())
                })
            });
            if has_extra_filter {
                return Ok(false);
            }
        }
    }
    for edge in st.edge_list_by_kind(Some(canonical_actor_id), None, Some(EDGE_KIND_SUBSCRIBES))? {
        push_target(&edge.dst);
        if let Some(bare) = edge.dst.strip_prefix("node:") {
            push_target(bare);
        } else {
            push_target(&format!("node:{}", edge.dst));
        }
    }
    // Matches `StoreAttachment::exclude_self` (default `true`) so self-authored lifecycle/tool
    // writes (e.g. removing `status:starting` or `offline`) don't stall cursor advance; control
    // events (`shutdown`) are still checked before `exclude_actor` inside `StoreWatcher`.
    let filter = with_swarm_watch_defaults(StoreWatchFilter {
        targets,
        exclude_actor: exclude_self.then(|| canonical_actor_id.to_string()),
        ..Default::default()
    });
    let caller = Caller::raw(canonical_actor_id);
    let has_match =
        has_matching_event_between(st, &caller, &filter, prev, seq - 1, is_swarm_control_event)?;
    Ok(!has_match)
}

impl ActorBridge {
    /// Mints a child-scoped HMAC-SHA256 `IMP_STORE_AUTH_TOKEN` for `agent:<principal>` if
    /// an admin secret or shared-store socket token is available.
    pub fn mint_child_token(&self, principal: &str) -> Option<String> {
        let canonical = canonical_actor_id(strip_agent_prefix(principal)).ok()?;
        if let Some(ref secret) = self.cfg.store_secret {
            let key: &[u8; 32] = secret.as_slice().try_into().ok()?;
            let scope = Some(self.cfg.auth_scope.as_deref().unwrap_or(DEFAULT_AUTH_SCOPE));
            return mint_store_auth_token(key, scope, &canonical).ok();
        }
        mint_principal_token_for_socket(
            self.cfg.store_socket.as_deref(),
            self.cfg.auth_scope.as_deref(),
            &canonical,
        )
    }

    /// Relays a Store-emitted `wake.deliver` event symmetrically to `agent://<id>`, `human://<id>`,
    /// or any zero-supervision external endpoint URI (`unix:///...`, `http(s)://...`, `ui://...`)
    /// registered on the target Actor node.
    pub async fn relay_wake_deliver(&self, ev: &StoreEvent) -> Result<bool, String> {
        let target = ev
            .payload
            .get("target")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(ev.target.as_str())
            .trim();
        if let Some(agent_id) = target.strip_prefix("agent:") {
            let canonical = canonical_actor_id(agent_id).unwrap_or_else(|_| target.to_string());
            let prev_seq = {
                // Serialize `is_running` / page-in / direct-push against `page_out_worker` and
                // `retire_worker` so a wake is never pushed into a child about to be stopped.
                let _paging_guard = self.paging_lock.lock().await;
                let Some(prev_seq) = self.claim_relay_seq(&canonical, ev.seq) else {
                    return Ok(false);
                };
                let was_running = self.cfg.spawn.is_running(agent_id);
                let paged_in = if !was_running {
                    match self.maybe_page_in_actor_locked(agent_id, &canonical).await {
                        Ok(v) => v,
                        Err(err) => {
                            self.release_relay_seq(&canonical, ev.seq, prev_seq);
                            return Err(err);
                        }
                    }
                } else {
                    false
                };
                // Forward directly only to supervised runtimes with an out-of-Store push channel
                // (`inproc://`, `stdio://`, or registered remote transports). `proc://` children
                // consume `wake.deliver` directly from their own `StoreWatcher`; pushing through
                // `deliver_agent_event` would fall back to `send_fallback` and re-emit a duplicate
                // `StoreEvent` at `seq' > ev.seq` with parent-attributed metadata.
                if let Some(endpoint) = self.direct_push_endpoint(agent_id) {
                    let mid_turn = match self.local_turn_active(&canonical) {
                        Some(active) => active,
                        None => self.is_store_turn_active(&canonical).await.unwrap_or(false),
                    };
                    let urgent = is_urgent_event(ev);
                    let outbound = if mid_turn && urgent {
                        build_urgent_interrupt_event(ev, &canonical)
                    } else if mid_turn {
                        build_mid_turn_preview_event(ev, None)
                    } else if urgent {
                        Event::new(crate::attention_cap::EVENT_WAKE_DELIVER, ev.payload.clone())
                            .with_priority(1)
                    } else {
                        Event::new(crate::attention_cap::EVENT_WAKE_DELIVER, ev.payload.clone())
                    };
                    if let Err(err) = self.cfg.spawn.deliver_uri_event(&endpoint, outbound).await {
                        self.release_relay_seq(&canonical, ev.seq, prev_seq);
                        return Err(err);
                    }
                    self.record_relayed_wake(&canonical, ev.seq);
                    if mid_turn && ev.seq > 0 {
                        self.advance_watcher_cursor_monotonic(&canonical, ev.seq).await;
                    }
                    return Ok(true);
                }
                if paged_in {
                    // Re-paged-in `proc://` agents consume `wake.deliver` directly from Store.
                    self.record_relayed_wake(&canonical, ev.seq);
                    return Ok(true);
                }
                if was_running {
                    // Running `proc://` child consumes `wake.deliver` from Store directly; mark the
                    // wake so a racing `page_out_worker` skips stopping it before it wakes.
                    self.record_relayed_wake(&canonical, ev.seq);
                }
                prev_seq
            };
            // Forward to zero-supervision external endpoints (`http(s)://`, `unix://`, `ui://`, ...);
            // independent Store-watching `proc://` agents observe `wake.deliver` on Store directly.
            let wake = Event::new(crate::attention_cap::EVENT_WAKE_DELIVER, ev.payload.clone());
            match self.relay_to_external_endpoints(target, wake).await {
                Ok(true) => return Ok(true),
                Ok(false) => {
                    self.release_relay_seq(&canonical, ev.seq, prev_seq);
                    return Ok(false);
                }
                Err(err) => {
                    self.release_relay_seq(&canonical, ev.seq, prev_seq);
                    return Err(err);
                }
            }
        }
        if let Some(human_id) = target.strip_prefix("human:") {
            let mut delivered = false;
            if let Some(ref sink) = self.cfg.human_sink {
                sink.push(Event::new(
                    crate::attention_cap::EVENT_WAKE_DELIVER,
                    json!({
                        "to": format!("human:{human_id}"),
                        "wake": ev.payload,
                    }),
                ));
                delivered = true;
            }
            let ext_ev = Event::new(crate::attention_cap::EVENT_WAKE_DELIVER, ev.payload.clone());
            if self.relay_to_external_endpoints(target, ext_ev).await? {
                delivered = true;
            }
            return Ok(delivered);
        }
        Ok(false)
    }

    async fn is_store_turn_active(&self, canonical_actor_id: &str) -> Result<bool, String> {
        let st = self.cfg.store.clone();
        let aid = canonical_actor_id.to_string();
        tokio::task::spawn_blocking(move || {
            Ok(actor_get(&st, &aid)?.is_some_and(|a| a.is_turn_active()))
        })
        .await
        .map_err(|e| e.to_string())?
    }

    fn direct_push_endpoint(&self, agent_id: &str) -> Option<String> {
        let child = self
            .cfg
            .spawn
            .list(None, false)
            .into_iter()
            .find(|c| c.running && c.supervised && c.principal == agent_id)?;
        let scheme = child.scheme.to_ascii_lowercase();
        if scheme == INPROC_SCHEME {
            return Some(format!("{INPROC_SCHEME}://{agent_id}"));
        }
        if scheme == STDIO_SCHEME {
            if parse_emit_scheme(&child.endpoint).as_deref() == Some(STDIO_SCHEME) {
                return Some(child.endpoint);
            }
            return Some(format!("{STDIO_SCHEME}://{agent_id}"));
        }
        if !matches!(scheme.as_str(), PROC_SCHEME | AGENT_SCHEME | HUMAN_SCHEME)
            && self.cfg.spawn.remote_for_scheme(&scheme).is_some()
        {
            if parse_emit_scheme(&child.endpoint).as_deref() == Some(scheme.as_str()) {
                return Some(child.endpoint);
            }
            return Some(format!("{scheme}://{agent_id}"));
        }
        None
    }

    async fn advance_watcher_cursor_monotonic(&self, canonical_actor_id: &str, seq: u64) {
        let st = self.cfg.store.clone();
        let aid = canonical_actor_id.to_string();
        let res = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let prev = watcher_cursor_get(&st, &aid)?.unwrap_or(0);
            if !can_advance_watcher_cursor(&st, &aid, prev, seq)? {
                return Ok(());
            }
            // Re-check right before writing so we never regress a concurrent watcher advance.
            let latest = watcher_cursor_get(&st, &aid)?.unwrap_or(0);
            if seq > latest {
                watcher_cursor_set(&st, &aid, seq)?;
            }
            Ok(())
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                eprintln!("[actor_bridge] cursor advance failed for {canonical_actor_id}: {err}");
            }
            Err(err) => {
                eprintln!("[actor_bridge] cursor advance join failed for {canonical_actor_id}: {err}");
            }
        }
    }

    fn is_external_actor_endpoint(&self, uri: &str) -> bool {
        let Some(scheme) = parse_emit_scheme(uri) else {
            return false;
        };
        !matches!(
            scheme.as_str(),
            INPROC_SCHEME | PROC_SCHEME | STDIO_SCHEME | AGENT_SCHEME | HUMAN_SCHEME | "store"
        ) && self.cfg.spawn.remote_for_scheme(&scheme).is_none()
    }

    pub(super) async fn relay_to_external_endpoints(
        &self,
        actor_id: &str,
        event: Event,
    ) -> Result<bool, String> {
        let st = self.cfg.store.clone();
        let aid = actor_id.to_string();
        let endpoints: Vec<String> = tokio::task::spawn_blocking(move || -> Result<Vec<String>, String> {
            let Some(actor) = actor_get(&st, &aid)? else {
                return Ok(Vec::new());
            };
            if actor.offline {
                return Ok(Vec::new());
            }
            Ok(actor.endpoints)
        })
        .await
        .map_err(|e| e.to_string())??;
        let ext_eps: Vec<String> = endpoints
            .into_iter()
            .filter(|ep| self.is_external_actor_endpoint(ep))
            .collect();
        if ext_eps.is_empty() {
            return Ok(false);
        }
        let mut delivered = false;
        for ep in ext_eps {
            self.cfg.spawn.emit_external(&ep, event.clone()).await?;
            delivered = true;
        }
        Ok(delivered)
    }

    pub(super) fn open_inproc_rpc_store(&self, principal: &str) -> Result<Store, String> {
        let canonical = canonical_actor_id(strip_agent_prefix(principal))?;
        let scope = self.cfg.auth_scope.clone().unwrap_or_else(|| DEFAULT_AUTH_SCOPE.into());
        let secret: [u8; 32] = match self.cfg.store_secret.as_deref() {
            Some(bytes) => bytes
                .try_into()
                .map_err(|_| "invalid ActorBridge store_secret: expected 32 bytes".to_string())?,
            None => generate_store_secret()?,
        };
        let child_token = mint_store_auth_token(&secret, Some(&scope), &canonical)?;
        let opener: Arc<dyn StoreServerOpener> =
            Arc::new(InprocSharedStoreOpener { store: self.cfg.store.clone() });
        let mut server_auth = StoreServerAuth::with_secret(secret, Some(scope));
        if let Some(hooks) = self.cfg.store.hooks() {
            server_auth = server_auth.with_preinstalled_hooks(Arc::clone(hooks));
        }
        let rpc_backend = RpcStoreBackend::connect_in_process_registry_with_token(
            move |shutdown| {
                build_store_registry_with_auth(
                    "store-inproc",
                    Some("0.1.0"),
                    opener,
                    server_auth,
                    shutdown,
                )
            },
            Some(child_token),
            StoreOpenParams { target: ":inproc:".into(), ..Default::default() },
        )?;
        let store = Store::from_backend(Arc::new(rpc_backend)).with_caller(Caller::raw(canonical));
        configure_swarm_store(&store);
        Ok(store)
    }

    /// Resolves `(Store, Caller)` for an emission or fallback send initiated from `caller_ctx`,
    /// preferring the child's own [`AttachedStore`] and `trusted["spawn_id"]`/`["principal"]` so
    /// forked `inproc://` children (both `SharedInproc` and child-HMAC `Rpc`) never impersonate
    /// the parent supervisor in `Store`.
    pub(super) fn resolve_sender_store_and_caller(
        &self,
        caller_ctx: Option<&Context>,
        fallback_sender: &str,
    ) -> (Store, Caller) {
        if let Some(c) = caller_ctx {
            let trusted = c.trusted();
            let trusted_sender = trusted
                .get("spawn_id")
                .or_else(|| trusted.get("principal"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(Caller::new);
            if let Some(att) = c.extensions.get::<AttachedStore>() {
                let st = att.store.clone();
                let caller = if st.has_explicit_caller() {
                    st.default_caller().clone()
                } else if let Some(p) =
                    att.principal.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    Caller::new(p)
                } else {
                    trusted_sender.unwrap_or_else(|| st.default_caller().clone())
                };
                return (st, caller);
            }
            if let Some(tc) = trusted_sender {
                return (self.cfg.store.clone(), tc);
            }
        }
        (self.cfg.store.clone(), Caller::new(fallback_sender))
    }

    /// Delivers an event addressed to `human://<id>` symmetrically into `Store` (and optional sink).
    pub fn deliver_human_event(&self, human_id: &str, event: Event) -> Result<(), String> {
        self.deliver_human_event_from(None, human_id, event)
    }

    /// Delivers an event addressed to `human://<id>` using the effective caller from `caller_ctx`.
    pub fn deliver_human_event_from(
        &self,
        caller_ctx: Option<&Context>,
        human_id: &str,
        event: Event,
    ) -> Result<(), String> {
        let bare = strip_human_prefix(human_id.trim());
        if bare.is_empty() {
            return Err("human://<id> requires a non-empty identifier".into());
        }
        let target = format!("human:{bare}");
        let fallback_sender = self.cfg.spawn.config().self_principal;
        let (store, caller) = self.resolve_sender_store_and_caller(caller_ctx, &fallback_sender);
        store.emit_event(&caller, &event.kind, &target, Some(event.payload.clone()))?;
        if let Some(ref sink) = self.cfg.human_sink {
            sink.push(event.with_meta(json!({ "target": target })));
        }
        Ok(())
    }

    /// Processes a single `supervisor:<self>` or `supervisor:role:lead` control event.
    /// Rejects (returns `Ok(false)`) any event not emitted by `human`, `human:*`, `store`, or
    /// `agent:<self_principal>` targeting its own `supervisor:<self_principal>`.
    pub async fn handle_control_event(&self, ev: &StoreEvent) -> Result<bool, String> {
        let scfg = self.cfg.spawn.config();
        let self_bare = strip_agent_prefix(&scfg.self_principal);
        let my_sup = format!("supervisor:{self_bare}");
        let target = ev.target.trim();
        if target != my_sup && !(scfg.is_lead && target == "supervisor:role:lead") {
            return Ok(false);
        }
        if !is_authorized_supervisor_caller(&ev.actor, target) {
            return Ok(false);
        }
        if matches!(
            ev.kind.as_str(),
            "agent.spawn" | "agent.start" | "agent.stop" | "agent.delete" | "agent.reload"
        ) {
            let roster_allowed = impromptu_store::is_store_principal(&ev.actor)
                || match self.control_authorizer.as_ref() {
                    Some(auth) => auth(ev),
                    None => impromptu_store::is_human_principal(&ev.actor),
                };
            if !roster_allowed {
                return Ok(false);
            }
        }
        let p = &ev.payload;
        match ev.kind.as_str() {
            "agent.spawn" => {
                let workspace = match p.get("workspace").filter(|v| !v.is_null()) {
                    Some(v) => Some(
                        serde_json::from_value::<SpawnWorkspace>(v.clone())
                            .map_err(|e| format!("invalid agent.spawn workspace: {e}"))?,
                    ),
                    None => None,
                };
                let args = AgentSpawnArgs {
                    target: p.get("target").and_then(Value::as_str).map(str::to_string),
                    principal: p.get("principal").and_then(Value::as_str).map(str::to_string),
                    inproc: match p.get("inproc").filter(|v| !v.is_null()) {
                        Some(v) => Some(
                            serde_json::from_value::<InprocOptions>(v.clone())
                                .map_err(|e| format!("invalid agent.spawn inproc options: {e}"))?,
                        ),
                        None => None,
                    },
                    role: p.get("role").and_then(Value::as_str).map(str::to_string),
                    model: p.get("model").and_then(Value::as_str).map(str::to_string),
                    system_prompt: p
                        .get("system_prompt")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    prompt: p.get("prompt").and_then(Value::as_str).map(str::to_string),
                    cwd: p.get("cwd").and_then(Value::as_str).map(str::to_string),
                    workspace,
                    keep_alive: p.get("keep_alive").and_then(Value::as_bool),
                    channel: p.get("channel").and_then(Value::as_str).map(str::to_string),
                    tags: p.get("tags").and_then(|v| serde_json::from_value(v.clone()).ok()),
                    ..Default::default()
                };
                self.cfg.spawn.tool_spawn(args).await?;
                Ok(true)
            }
            "agent.start" => {
                let Some(principal) = p.get("principal").and_then(Value::as_str) else {
                    return Err("agent.start missing 'principal'".into());
                };
                let workspace = match p.get("workspace").filter(|v| !v.is_null()) {
                    Some(v) => Some(
                        serde_json::from_value::<SpawnWorkspace>(v.clone())
                            .map_err(|e| format!("invalid agent.start workspace: {e}"))?,
                    ),
                    None => None,
                };
                self.cfg
                    .spawn
                    .tool_start(AgentStartArgs {
                        principal: principal.to_string(),
                        role: p.get("role").and_then(Value::as_str).map(str::to_string),
                        model: p.get("model").and_then(Value::as_str).map(str::to_string),
                        prompt: p.get("prompt").and_then(Value::as_str).map(str::to_string),
                        cwd: p.get("cwd").and_then(Value::as_str).map(str::to_string),
                        workspace,
                        keep_alive: p.get("keep_alive").and_then(Value::as_bool),
                        reset_circuit: Some(true),
                        ..Default::default()
                    })
                    .await?;
                Ok(true)
            }
            "agent.stop" => {
                let Some(principal) = p.get("principal").and_then(Value::as_str) else {
                    return Err("agent.stop missing 'principal'".into());
                };
                let delete = p.get("delete").and_then(Value::as_bool).unwrap_or(false);
                self.cfg
                    .spawn
                    .tool_stop(AgentStopArgs {
                        principal: principal.to_string(),
                        delete: Some(delete),
                        reason: Some("supervisor_control_stop".into()),
                    })
                    .await?;
                if !delete {
                    let bare = strip_agent_prefix(principal).to_string();
                    let st = self.cfg.store.clone();
                    let extras = self.cfg.extra_stores.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let caller = Caller::new(&bare);
                        if let Err(err) = actor_patch_meta(
                            &st,
                            &caller,
                            &bare,
                            [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
                            None,
                        ) {
                            eprintln!(
                                "[swarm] failed marking manually_stopped on '{bare}': {err}"
                            );
                        }
                        for ex in &extras {
                            let _ = actor_patch_meta(
                                ex,
                                &caller,
                                &bare,
                                [(META_MANUALLY_STOPPED.into(), Some(json!(true)))],
                                None,
                            );
                        }
                    })
                    .await;
                }
                Ok(true)
            }
            "agent.delete" => {
                let Some(principal) = p.get("principal").and_then(Value::as_str) else {
                    return Err("agent.delete missing 'principal'".into());
                };
                self.cfg
                    .spawn
                    .tool_stop(AgentStopArgs {
                        principal: principal.to_string(),
                        delete: Some(true),
                        reason: Some("supervisor_control_delete".into()),
                    })
                    .await?;
                let bare = strip_agent_prefix(principal);
                let del_caller = Caller::new(&ev.actor);
                let _ = actor_delete(&self.cfg.store, &del_caller, bare);
                for ex in &self.cfg.extra_stores {
                    let _ = actor_delete(ex, &del_caller, bare);
                }
                Ok(true)
            }
            "agent.reload" => {
                let args: AgentReloadArgs =
                    serde_json::from_value(p.clone()).unwrap_or_default();
                let _ = self.cfg.spawn.reload(args).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn build_actor_tags_and_body(
        &self,
        parent: &str,
        spec: &ChildSpec,
        child_depth: u32,
        existing: Option<&Actor>,
        starting: bool,
    ) -> (Vec<String>, Vec<String>, Value, Value, Option<String>) {
        let model = spec
            .model
            .clone()
            .or_else(|| {
                existing.and_then(|a| {
                    opt_trimmed(a.spec.get("model").and_then(Value::as_str))
                        .or_else(|| opt_trimmed(a.meta.get("model").and_then(Value::as_str)))
                })
            })
            .or_else(|| self.cfg.default_model.clone());
        let old_handles = existing.map(Actor::handles_list).unwrap_or_default();
        let handles = actor_handles_for(Some(&spec.principal), spec.role.as_deref(), &old_handles);

        let mut tags = Vec::new();
        for t in &spec.tags {
            let clean = t.trim().to_ascii_lowercase();
            if !clean.is_empty() && !tags.contains(&clean) {
                tags.push(clean);
            }
        }
        if let Some(ref m) = model {
            let mtag = format!("model:{}", m.trim().to_ascii_lowercase());
            if !tags.contains(&mtag) {
                tags.push(mtag);
            }
        }
        if let Some(ref ch) = spec.channel {
            let ctag = format!("channel:{}", ch.trim().trim_start_matches('#').to_ascii_lowercase());
            if !tags.contains(&ctag) {
                tags.push(ctag);
            }
        }
        if starting && !tags.iter().any(|t| t == TAG_STATUS_STARTING) {
            tags.push(TAG_STATUS_STARTING.into());
        }

        let mut meta = existing
            .map(|a| a.meta.clone())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        meta["parent_agent_id"] = json!(parent);
        meta["depth"] = json!(child_depth);
        if let Some(obj) = meta.as_object_mut() {
            obj.remove("active_turn");
            obj.remove(META_MANUALLY_STOPPED);
        }
        if let Some(ref m) = model {
            meta["model"] = json!(m);
        }
        if let Some(ref ch) = spec.channel {
            meta["channel"] = json!(ch.trim().trim_start_matches('#'));
        }
        if meta.get("last_seq").and_then(Value::as_u64).is_none() {
            // Preserve an existing actor's `watcher_cursors` row instead of jumping `meta.last_seq`
            // (which `watcher_cursor_get` maxes against) to `head_seq()` across a restart.
            let seed = existing
                .and_then(|_| watcher_cursor_get(&self.cfg.store, &spec.principal).ok().flatten())
                .unwrap_or_else(|| self.cfg.store.head_seq().unwrap_or(0));
            meta["last_seq"] = json!(seed);
        }
        if let Some(extra) = spec.meta.as_object() {
            if let Some(dst) = meta.as_object_mut() {
                for (k, v) in extra {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }

        let mut spec_json = existing
            .map(|a| a.spec.clone())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if let Some(ref r) = spec.role {
            spec_json["role"] = json!(r);
        }
        if let Some(ref m) = model {
            spec_json["model"] = json!(m);
        }
        if let Some(ref sp) = spec.system_prompt {
            spec_json["system_prompt"] = json!(sp);
        }
        if let Some(ref pr) = spec.prompt {
            spec_json["prompt"] = json!(pr);
        }
        if let Some(ka) = spec.keep_alive {
            spec_json["keep_alive"] = json!(ka);
        }
        if let Some(ref sk) = spec.skills {
            spec_json["skills"] = json!(sk);
        }
        if let Some(ref tl) = spec.tools {
            spec_json["tools"] = json!(tl);
        }
        if !spec.target.trim().is_empty() {
            spec_json["target"] = json!(spec.target);
        }
        if let Some(ip) = spec.inproc {
            spec_json["inproc"] = json!(ip);
        }
        if let Some(ref cwd) = spec.cwd {
            spec_json["cwd"] = json!(cwd);
        }
        (tags, handles, spec_json, meta, model)
    }

    async fn reconcile_persisted_children_on_boot(&self, shutdown: &CancellationToken) {
        let scfg = self.cfg.spawn.config();
        if !scfg.persistent {
            return;
        }
        let self_bare = strip_agent_prefix(&scfg.self_principal).to_string();
        let st = self.cfg.store.clone();
        let snapshot = tokio::task::spawn_blocking(move || {
            let actors = agent_list(&st, None, None).unwrap_or_default();
            let open_tasks = st
                .node_query(impromptu_store::NodeQuery {
                    tags: vec!["task".into()],
                    exclude_tags: vec!["status:done".into()],
                    limit: None,
                    ..Default::default()
                })
                .unwrap_or_default();
            (actors, open_tasks)
        })
        .await;
        let Ok((actors, open_tasks)) = snapshot else {
            return;
        };

        for actor in actors {
            if shutdown.is_cancelled() {
                return;
            }
            let bare = actor.short_id().to_string();
            if bare == self_bare {
                continue;
            }
            if actor.parent_actor_id().as_deref().map(strip_agent_prefix) != Some(self_bare.as_str())
            {
                continue;
            }
            if self.cfg.spawn.is_running(&bare) {
                continue;
            }
            let is_ephemeral = super::watchdog::is_ephemeral_agent(&actor);
            let is_paged_out = super::watchdog::is_paged_out_actor(&actor);
            let manually_stopped =
                actor.meta.get(META_MANUALLY_STOPPED).and_then(Value::as_bool) == Some(true);
            let has_tag = |tag: &str| actor.tags.iter().any(|t| t.eq_ignore_ascii_case(tag));
            let is_persisted_standing = !is_ephemeral
                && (actor.spec.get("keep_alive").and_then(Value::as_bool) == Some(true)
                    || has_tag(TAG_USER_CREATED)
                    || has_tag(TAG_STANDING));

            if is_persisted_standing && !is_paged_out && !manually_stopped {
                match self
                    .cfg
                    .spawn
                    .tool_start(AgentStartArgs {
                        principal: bare.clone(),
                        reset_circuit: Some(true),
                        ..Default::default()
                    })
                    .await
                {
                    Ok(_) => {
                        let holds_manual_in_progress = open_tasks.iter().any(|t| {
                            !t.deleted
                                && strip_agent_prefix(&t.owner) == bare
                                && t.tags.iter().any(|tag| tag == "status:in_progress")
                                && t.body.get("auto_dispatched").and_then(Value::as_bool)
                                    != Some(true)
                        });
                        if holds_manual_in_progress {
                            let caller = Caller::new(&self_bare);
                            let _ = self.cfg.store.emit_event(
                                &caller,
                                "wake",
                                &format!("agent:{bare}"),
                                Some(json!({ "reason": "supervisor_restart_resume" })),
                            );
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "[swarm] boot reconcile failed to restart persisted worker '{bare}': {err}"
                        );
                        if !actor.offline {
                            mark_actor_offline_clean(&self.cfg.store, &self.cfg.extra_stores, &bare)
                                .await;
                        }
                    }
                }
            } else if is_ephemeral && !is_paged_out {
                if !actor.offline || !is_retired_actor(&actor) {
                    mark_actor_retired_clean(
                        &self.cfg.store,
                        &self.cfg.extra_stores,
                        &bare,
                        "supervisor_boot_reconcile",
                    )
                    .await;
                }
            } else if !actor.offline {
                mark_actor_offline_clean(&self.cfg.store, &self.cfg.extra_stores, &bare).await;
            }
        }
    }

    pub(super) fn spawn_control_loop(&self, start_seq: u64, shutdown: CancellationToken) {
        let this = self.clone();
        tokio::spawn(async move {
            this.reconcile_persisted_children_on_boot(&shutdown).await;
            let mut cursor = start_seq;
            loop {
                if shutdown.is_cancelled() {
                    return;
                }
                let st = this.cfg.store.clone();
                let since = cursor;
                let batch =
                    tokio::task::spawn_blocking(move || st.events_since(since, Some(128)).ok())
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_default();
                for ev in batch {
                    if ev.seq > cursor {
                        cursor = ev.seq;
                    }
                    let res = if ev.kind == crate::attention_cap::EVENT_WAKE_DELIVER {
                        this.relay_wake_deliver(&ev).await
                    } else {
                        this.handle_control_event(&ev).await
                    };
                    if let Err(err) = res {
                        let caller = Caller::new(&this.cfg.spawn.config().self_principal);
                        let _ = this.cfg.store.emit_event(
                            &caller,
                            "agent.error",
                            &ev.target,
                            Some(json!({"kind": ev.kind, "error": err})),
                        );
                        eprintln!("[swarm] control event '{}' failed: {err}", ev.kind);
                    }
                }
                tokio::select! {
                    _ = shutdown.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        });
    }
}

fn build_urgent_interrupt_event(ev: &StoreEvent, target: &str) -> Event {
    let detail = ev
        .payload
        .as_str()
        .map_or_else(|| ev.payload.to_string(), str::to_string);
    let post_id = format!("{}:{target}", ev.kind);
    let reason =
        opt_trimmed(ev.payload["reason"].as_str()).unwrap_or_else(|| format!("store:{post_id}"));
    Event::new(
        "interrupt",
        json!({
            "reason": reason,
            "detail": detail,
            "author": ev.actor,
            "seq": ev.seq,
            "post_id": post_id,
            "kind": ev.kind,
            "target": target,
            "payload": ev.payload,
        }),
    )
    .with_priority(1)
}

pub(super) fn parse_wrapped_store_event(payload: &Value) -> Option<StoreEvent> {
    if let Some(ev) = payload.get("event") {
        if let Ok(parsed) = serde_json::from_value::<StoreEvent>(ev.clone()) {
            return Some(parsed);
        }
    }
    serde_json::from_value::<StoreEvent>(payload.clone()).ok()
}

async fn mark_actor_offline_clean(store: &Store, extra_stores: &[Store], bare: &str) {
    let st = store.clone();
    let extras = extra_stores.to_vec();
    let bare_c = bare.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        let caller = Caller::new(&bare_c);
        let _ = actor_patch_meta(&st, &caller, &bare_c, [("active_turn".into(), None)], None);
        mark_actor_offline(&st, &bare_c);
        for ex in &extras {
            let _ = actor_patch_meta(ex, &caller, &bare_c, [("active_turn".into(), None)], None);
            mark_actor_offline(ex, &bare_c);
        }
    })
    .await;
}

async fn mark_actor_retired_clean(
    store: &Store,
    extra_stores: &[Store],
    bare: &str,
    reason: &str,
) {
    let st = store.clone();
    let extras = extra_stores.to_vec();
    let bare_c = bare.to_string();
    let reason_c = reason.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        let caller = Caller::new(&bare_c);
        let _ = mark_actor_retired_as(&st, Some(&caller), &bare_c, Some(&reason_c));
        for ex in &extras {
            let _ = mark_actor_retired_as(ex, Some(&caller), &bare_c, Some(&reason_c));
        }
    })
    .await;
}

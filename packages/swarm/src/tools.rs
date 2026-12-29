//! Swarm domain Store-routed agent tools (`node_readiness`, `store_reply`, `store_conversation`,
//! `store_fork`, `store_branch_lineage`, `tags_merge`, `tags_similar`, `node_merge`,
//! `channel_subscribe`, `channel_unsubscribe`, `store_react`, `set_waiting_on`, `store_migrate`,
//! `store_promote`, `store_save_to_personal`).
//!
//! Task tools (`task_create`, `task_update`, `task_list`, `task_get`, `task_review`,
//! `task_propose`, `task_readiness`, `task_rollup`) are owned solely by `packages/tasks`.

pub mod promote;
pub use promote::{
    execute_store_promote, preview_store_promote, resolve_store_promote_context,
    PromoteArtifactKind, PromoteBlobPreview, PromoteDirection, StorePromoteContext,
    StorePromotePreview, StorePromoteReq, StorePromoteResult, StoreSaveToPersonalReq,
    EVENT_STORE_PROMOTED_IN, EVENT_STORE_SHARED_OUT, TAG_ORIGIN_EXTERNAL_STORE, TOOL_STORE_PROMOTE,
    TOOL_STORE_SAVE_TO_PERSONAL,
};

use crate::conversation::{
    branch_lineage, fork_conversation, query_conversation, reply_in_store_with_peers,
    BranchLineageQuery, ConversationQuery, ForkReq, ReplyReq,
};
use crate::dedup::{
    find_similar_tags_and_nodes, merge_tags, node_merge, MergeTagsReq, NodeMergeReq,
};
use crate::edges::{
    channel_subscribe, channel_unsubscribe, node_readiness, workflow_caller, ChannelSubReq,
};
use crate::migrate::{migrate_store_graph, StoreMigrateReq};
use crate::reactions::{apply_reaction, ReactReq};
use crate::waiting::{
    collect_waiting_for_pulse, set_waiting_on, waiting_pulse_store_hint, SetWaitingOnReq,
    PULSE_COLLECT_WAITING,
};
use impromptu_core::{Context, Func, Input, Output};
use crate::store_config::{
    resolve_default_store_db_path, SwarmStoreAttachment, SwarmStoreConfig,
};
use crate::store_host::{
    build_bridge_store_backend, default_caller_or_agent, noop_store_backend,
    resolve_ctx_attached_backend, resolve_ctx_turn_resolver, swarm_tool_routed_with_access,
    IntoTurnStoreResolver, RoutedToolMeta, SwarmBackendRouter,
    SwarmBackendSlot,
};
use impromptu_core::state::{
    caller_for_store_ctx, is_noop_target, parse_store_uri_scheme, parse_trusted_stores_map,
    redact_store_uri, redact_uri_passwords_in_text, trusted_store_is_read_only,
    turn_store_scope_from_trusted, verify_pinned_store_uid_backend, Caller, CommitError,
    PluginStoreHost, ResolvedTurnStore, StoreAccessKind, StoreBackend, StoreBackendExt,
    StoreBackendKind, StoreBackendOpener, StoreProfile, StoreTarget, TurnStoreResolver,
    DEFAULT_STORE_ALIAS, PERMISSION_DENIED_PREFIX, STORE_AUTH_TOKEN_ENV, STORE_BACKEND_ENV_TARGET,
    STORE_SOCKET_ENV,
};
use std::sync::Arc;
use impromptu_core::tool::{
    classify_turn_store_trust, tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;

/// Registers the optional, non-tool read-only `pulse.collect.waiting` pull contributor `Func`
/// (zero dependency on any `pulse` crate; keeps `SWARM_DOMAIN_TOOL_NAMES` and `ContractGraph` clean).
pub fn register_waiting_pulse_collector<R: IntoTurnStoreResolver + ?Sized>(
    ctx: &mut Context,
    tools: &R,
) {
    if ctx.funcs.iter().any(|f| f.name == PULSE_COLLECT_WAITING) {
        return;
    }
    let reg = tools.to_turn_store_resolver();
    let func = Func::on(PULSE_COLLECT_WAITING, [] as [&str; 0], move |inp: Input, _state| {
        let reg = Arc::clone(&reg);
        async move {
            let trusted = inp.ctx().map(|c| c.trusted().clone());
            let payload = inp.event.payload;
            let store_hint = waiting_pulse_store_hint(&payload)?;
            let store = reg
                .resolve_turn_store(
                    store_hint.as_deref(),
                    trusted.as_deref(),
                    StoreAccessKind::Read,
                )?
                .backend;
            let value = tokio::task::spawn_blocking(move || {
                collect_waiting_for_pulse(store.as_ref(), &payload)
            })
            .await
            .map_err(|e| format!("{PULSE_COLLECT_WAITING}: {e}"))??;
            Ok(Output { value, ..Output::default() })
        }
    })
    .with_meta_field("plugin", json!("actor_bridge"))
    .with_door(DoorClass::Read);
    ctx.func(func);
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadinessArgs {
    #[serde(default)]
    store: Option<String>,
    id: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct MergeTagsToolArgs {
    pub store: Option<String>,
    pub source_tag: Option<String>,
    pub target_tag: Option<String>,
    pub source_node_id: Option<String>,
    pub target_node_id: Option<String>,
    pub expected_source_version: Option<u64>,
    pub expected_target_version: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct SimilarTagsToolArgs {
    pub store: Option<String>,
    pub node_id: Option<String>,
    #[schemars(range(min = 0.0, max = 1.0))]
    pub threshold: Option<f64>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NodeMergeToolArgs {
    #[serde(default)]
    pub store: Option<String>,
    #[schemars(length(min = 1))]
    pub source_node_id: String,
    #[schemars(length(min = 1))]
    pub target_node_id: String,
    #[serde(default)]
    pub expected_source_version: Option<u64>,
    #[serde(default)]
    pub expected_target_version: Option<u64>,
}

fn reject_store_principal(c: &Caller) -> Result<(), String> {
    workflow_caller(c).map(|_| ()).map_err(format_workflow_error)
}

fn format_workflow_error(err: CommitError) -> String {
    match err {
        CommitError::PreconditionFailed(msg) => format!("PreconditionFailed: {msg}"),
        CommitError::PermissionDenied(msg) => format!("PermissionDenied: {msg}"),
        other => other.to_string(),
    }
}

pub const SWARM_DOMAIN_TOOL_NAMES: &[&str] = &[
    "node_readiness",
    "store_reply",
    "store_conversation",
    "store_fork",
    "store_branch_lineage",
    "tags_merge",
    "tags_similar",
    "node_merge",
    "channel_subscribe",
    "channel_unsubscribe",
    "store_react",
    "set_waiting_on",
    "store_migrate",
    "store_promote",
    "store_save_to_personal",
];

pub fn swarm_domain_tool_door(name: &str) -> Option<DoorClass> {
    match name {
        "node_readiness" | "store_conversation" | "store_branch_lineage" | "tags_similar" => {
            Some(DoorClass::Read)
        }
        "store_reply"
        | "store_fork"
        | "tags_merge"
        | "node_merge"
        | "channel_subscribe"
        | "channel_unsubscribe"
        | "store_react"
        | "set_waiting_on"
        | "store_migrate"
        | "store_save_to_personal" => Some(DoorClass::TwoWay),
        "store_promote" => Some(DoorClass::OneWay),
        _ => None,
    }
}

fn swarm_domain_tool_description(name: &'static str) -> &'static str {
    match name {
        "node_readiness" => "Compute dependency readiness for a Store graph node",
        "store_reply" => {
            "Post a message reply to the Store main channel or a thread (pass waiting_on=[\"human:<id>\"] when asking a human a question, confirmation, or decision — keep human-wait bodies scannable and <= 1,500 chars; pass waiting_on=[] for non-blocking asks or long background)"
        }
        "store_conversation" => "Read messages from the Store main channel or a thread conversation",
        "store_fork" => {
            "Fork a lightweight thread branch anchored to a parent node with optional BranchSummary and isolated wake routing"
        }
        "store_branch_lineage" => {
            "Inspect parent branch lineage and inherited BranchSummary records for a forked branch"
        }
        "tags_merge" => {
            "Merge two tags across nodes or structurally merge two Store nodes with CAS preconditions"
        }
        "tags_similar" => "Find similar canonical tags and Jaccard-similar nodes",
        "node_merge" => {
            "CAS-guarded structural node merge copying tags, repointing edges, and recording a superseded_by edge"
        }
        "channel_subscribe" => {
            "Subscribe the caller to the main channel or a thread via a subscribes edge and clear any sticky opt-out"
        }
        "channel_unsubscribe" => {
            "Unsubscribe the caller from the main channel or a thread by retracting subscribes and recording a sticky opt-out"
        }
        "store_react" => {
            "Add, remove, or toggle an emoji or custom reaction on a Store message idempotently"
        }
        "set_waiting_on" => {
            "Add, remove, set, or clear canonical waiting:<target> tags on any existing Store node with optional CAS and paired wait.opened/wait.resolved events"
        }
        "store_migrate" => {
            "Idempotently audit (dry_run=true default) and clean up legacy untyped/retired reply edges, dangling edges, stale terminal parked/circuit-open tags, and Store graph anomalies"
        }
        "store_promote" => {
            "Explicitly preview or promote a single draft, message summary, task, knowledge item, or ViewClass between the personal primary Store and a shared Store using from_store/to_store aliases (one_way; personal -> shared requires preview_only=true then confirm=true + preview_digest, fail-closed secret scrubbing, selective blobs, and dual store.shared_out/store.promoted_in audit; on cross-store-tainted turns enable require_one_way_confirmation=true since a ToolGrant cannot bypass one-way confirmation)"
        }
        "store_save_to_personal" => {
            "Capture a single draft, message summary, task, knowledge item, or ViewClass from a shared Store into the personal primary Store using from_store/to_store aliases (two_way, owner directive only; tags origin:external_store, omits raw shared body text from tool JSON, records store.promoted_in in personal with zero writes to the shared source)"
        }
        _ => name,
    }
}

pub(crate) struct StoreAgentSendReq<'a> {
    pub store_arg: Option<&'a str>,
    pub target_uri: &'a str,
    pub kind: &'a str,
    pub text: &'a str,
    pub data: &'a serde_json::Value,
    pub is_forked_inproc: bool,
    pub extra_peers: Option<&'a [String]>,
}

fn trusted_store_entry_is_non_personal(
    trusted: Option<&std::collections::BTreeMap<String, serde_json::Value>>,
    alias: &str,
    has_scope: bool,
) -> Result<bool, String> {

    use serde_json::Value;

    let Some(map) = parse_trusted_stores_map(trusted, has_scope)? else {
        return Ok(false);
    };
    let Some(entry_val) = map.get(alias) else {
        return Ok(true);
    };
    let Some(entry) = entry_val.as_object() else {
        return Err("permission denied: malformed trusted store entry".into());
    };
    match entry.get("primary") {
        Some(Value::Bool(false)) => return Ok(true),
        None | Some(Value::Null) | Some(Value::Bool(true)) => {}
        Some(_) => return Err("permission denied: malformed trusted store entry".into()),
    }
    match entry.get("profile") {
        Some(Value::String(p)) => Ok(p.trim() != StoreProfile::Personal.as_str()),
        None | Some(Value::Null) => match entry.get("remote") {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(r)) => Ok(*r),
            Some(_) => Err("permission denied: malformed trusted store entry".into()),
        },
        Some(_) => Ok(true),
    }
}

/// Enforces `TurnStoreScope` and `StoreAccessMode::Ro` for `agent_send`, routing non-primary and
/// shared-Store sends directly into the resolved Store under its mapped caller and peer ACL.
/// Returns `Ok(None)` only when the call targets an authorized writable `personal` primary (or
/// store-free) slot so `SpawnHandle` handles local `inproc://` / `ActorBridge` delivery unchanged.
pub(crate) async fn route_agent_send_for_store(
    caller_ctx: Option<&Context>,
    req: StoreAgentSendReq<'_>,
) -> Result<Option<serde_json::Value>, String> {
    use crate::actors::{actor_get, canonical_actor_id, strip_agent_prefix, strip_human_prefix};

    let trusted = caller_ctx.map(|c| c.trusted());
    let scope = match trusted.as_deref() {
        Some(t) => turn_store_scope_from_trusted(t)?,
        None => None,
    };
    let scope_non_personal =
        scope.as_ref().is_some_and(|sc| sc.origin_profile.trim() != StoreProfile::Personal.as_str());
    let trust_non_personal =
        trusted.as_deref().is_some_and(|t| classify_turn_store_trust(t).is_shared());
    let forked_att = req
        .is_forked_inproc
        .then(|| caller_ctx.and_then(|c| resolve_ctx_attached_backend(c, None)))
        .flatten();
    let slot = if let Some(att) = forked_att {
        if let Some(raw) = req.store_arg {
            let alias = raw.trim().strip_prefix("store:").unwrap_or(raw.trim());
            if alias != att.alias {
                let scrubbed = redact_uri_passwords_in_text(raw);
                return Err(format!(
                    "permission denied: forked inproc child cannot send to store '{scrubbed}' (bound='{}')",
                    att.alias
                ));
            }
        }
        if let Some(ref sc) = scope {
            if sc.origin_alias != att.alias || !sc.allowed_write.iter().any(|a| a == &att.alias) {
                return Err(format!(
                    "permission denied: write to store '{}' is outside turn_store.allowed_write (origin='{}')",
                    att.alias, sc.origin_alias
                ));
            }
        }
        if let Some(t) = trusted.as_deref() {
            if trusted_store_is_read_only(t, &att.alias)? {
                return Err(format!(
                    "permission denied: store '{}' is mounted read-only (mode=ro)",
                    att.alias
                ));
            }
        }
        let entry_non_personal =
            trusted_store_entry_is_non_personal(trusted.as_deref(), &att.alias, scope.is_some())?;
        if att.primary && !scope_non_personal && !trust_non_personal && !entry_non_personal {
            return Ok(None);
        }
        if let Some(router) = caller_ctx.and_then(|c| resolve_ctx_turn_resolver(c, None)) {
            let _ = router.resolve_turn_store(
                Some(att.alias.as_str()),
                trusted.as_deref(),
                StoreAccessKind::Write,
            )?;
        }
        let default_caller = if let Some(ec) = att.backend.explicit_caller() {
            ec
        } else if let Some(p) = att.principal.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Caller::new(p)
        } else {
            default_caller_or_agent(att.backend.as_ref(), None)
        };
        ResolvedTurnStore {
            alias: att.alias.clone(),
            backend: Arc::clone(&att.backend),
            default_caller,
            primary: att.primary,
        }
    } else if let Some(router) = caller_ctx.and_then(|c| resolve_ctx_turn_resolver(c, None)) {
        let slot =
            router.resolve_turn_store(req.store_arg, trusted.as_deref(), StoreAccessKind::Write)?;
        let entry_non_personal =
            trusted_store_entry_is_non_personal(trusted.as_deref(), &slot.alias, scope.is_some())?;
        if slot.primary && !scope_non_personal && !trust_non_personal && !entry_non_personal {
            return Ok(None);
        }
        slot
    } else {
        if req.store_arg.is_some() {
            return Err("permission denied: no StoreRouter attached for agent_send store argument".into());
        }
        if let Some(ref sc) = scope {
            if let Some(t) = trusted.as_deref() {
                if trusted_store_is_read_only(t, &sc.origin_alias)? {
                    return Err(format!(
                        "permission denied: store '{}' is mounted read-only (mode=ro)",
                        sc.origin_alias
                    ));
                }
            }
            if !sc.allowed_write.iter().any(|a| a == &sc.origin_alias) {
                return Err(format!(
                    "permission denied: write to store '{}' is outside turn_store.allowed_write (origin='{}')",
                    sc.origin_alias, sc.origin_alias
                ));
            }
            if scope_non_personal
                || trust_non_personal
                || trusted_store_entry_is_non_personal(trusted.as_deref(), &sc.origin_alias, true)?
            {
                return Err(format!(
                    "permission denied: no StoreRouter attached to route agent_send to non-primary or shared store '{}'",
                    sc.origin_alias
                ));
            }
        } else if trust_non_personal {
            return Err(
                "permission denied: no StoreRouter attached to route agent_send on shared turn"
                    .into(),
            );
        }
        return Ok(None);
    };
    let caller = trusted.as_deref().map_or_else(
        || slot.default_caller.clone(),
        |t| {
            caller_for_store_ctx(
                t,
                Some(&slot.alias),
                t.get("spawn_id").and_then(serde_json::Value::as_str),
                &slot.default_caller,
            )
        },
    );
    reject_store_principal(&caller)?;
    let ctx_peers = match trusted.as_deref() {
        Some(t) => crate::spawn::read_trusted_allowed_peers(t)?,
        None => None,
    };
    let base_peers = crate::spawn::intersect_opt_peers(req.extra_peers, ctx_peers.as_deref());
    let (agent_bare, canonical_target) = if req.target_uri.starts_with("agent://") {
        let parsed = crate::spawn::parse_agent_uri(req.target_uri)?;
        let bare = strip_agent_prefix(&parsed).to_string();
        let canon = canonical_actor_id(&bare)?;
        (Some(bare), canon)
    } else if let Some(rest) = req.target_uri.strip_prefix("human://") {
        let bare = strip_human_prefix(rest.trim().trim_end_matches('/'));
        if bare.is_empty() {
            return Err("human://<id> requires a non-empty identifier".into());
        }
        let canon = canonical_actor_id(&format!("human:{bare}"))?;
        (None, canon)
    } else {
        let scrubbed = redact_uri_passwords_in_text(req.target_uri);
        return Err(format!(
            "permission denied: agent_send on non-primary or shared store '{}' only supports agent:// and human:// targets, got '{scrubbed}'",
            slot.alias
        ));
    };
    let sender_bare = strip_agent_prefix(&caller.principal).to_string();
    let target_uri = req.target_uri.to_string();
    let kind = req.kind.to_string();
    let payload = json!({
        "from": sender_bare,
        "to": target_uri,
        "text": req.text,
        "data": req.data,
        "turn": true,
    });
    let alias = slot.alias.clone();
    let st = slot.backend;
    let sender_out = sender_bare.clone();
    let target_out = target_uri.clone();
    let alias_out = alias.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        let sender_spec_peers = actor_get(st.as_ref(), &sender_bare)?
            .and_then(|a| a.spec.get("allowed_peers").cloned())
            .map(|v| serde_json::from_value::<Vec<String>>(v).map_err(|e| e.to_string()))
            .transpose()?
            .map(|l| crate::spawn::normalize_allowed_peers_list(&l, "actor.spec.allowed_peers"))
            .transpose()?;
        let eff_peers =
            crate::spawn::intersect_opt_peers(sender_spec_peers.as_deref(), base_peers.as_deref());
        if let Some(ref bare) = agent_bare {
            let actor = actor_get(st.as_ref(), bare)?;
            let target_roles = actor.as_ref().map(|a| a.roles_list()).unwrap_or_default();
            if let Some(ref peers) = eff_peers {
                if !crate::spawn::is_peer_allowed_roles(peers, bare, &target_roles) {
                    return Err(format!(
                        "peer ACL denied: '{sender_bare}' is not allowed to message '{canonical_target}' (allowed_peers={peers:?})"
                    ));
                }
            }
            if actor.as_ref().is_none_or(|a| a.offline) {
                return Err(format!("unknown or offline agent '{target_uri}' in store '{alias}'"));
            }
        } else if let Some(ref peers) = eff_peers {
            if !peers.iter().any(|p| p == "*") {
                return Err(format!(
                    "peer ACL denied: '{sender_bare}' is not allowed to message unregistered endpoint '{target_uri}' (allowed_peers={peers:?})"
                ));
            }
        }
        st.emit_event(&caller, &kind, &canonical_target, Some(payload))?;
        Ok(())
    })
    .await
    .map_err(|e| format!("agent_send: {e}"))??;
    Ok(Some(json!({
        "ok": true,
        "target": target_out,
        "from": sender_out,
        "store": alias_out,
    })))
}

fn add_swarm_tool<
    A: serde::de::DeserializeOwned + JsonSchema + Send + 'static,
    T: serde::Serialize + Send + 'static,
>(
    ctx: &mut Context,
    tools: &Arc<dyn TurnStoreResolver>,
    name: &'static str,
    pick_store: fn(&A) -> Option<&str>,
    op: fn(Arc<dyn StoreBackend>, Caller, A) -> Result<T, String>,
) {
    let access =
        swarm_domain_tool_door(name).map_or(StoreAccessKind::Write, StoreAccessKind::from_door);
    swarm_tool_routed_with_access(
        ctx,
        tools,
        RoutedToolMeta {
            name,
            description: swarm_domain_tool_description(name),
            plugin_group: "actor_bridge",
            access,
        },
        pick_store,
        op,
    );
}

/// Registers Swarm's 15 higher-level coordination, workflow, conversation/branch, readiness, dedup, and cross-store promotion tools.
pub fn register_swarm_domain_tools<R: IntoTurnStoreResolver + ?Sized>(
    ctx: &mut Context,
    tools: &R,
) {
    let resolver = tools.to_turn_store_resolver();
    if !ctx.extensions.contains::<Arc<dyn TurnStoreResolver>>() {
        ctx.extensions.insert(Arc::clone(&resolver));
    }
    let tools = &resolver;
    add_swarm_tool(
        ctx,
        tools,
        "node_readiness",
        |a: &ReadinessArgs| a.store.as_deref(),
        |s, _, a| node_readiness(s.as_ref(), &a.id),
    );
    {
        let reg = Arc::clone(tools);
        let mut reply_fn = Func::tool_typed::<ReplyReq, _, _>(
            "store_reply",
            swarm_domain_tool_description("store_reply"),
            move |a, inp| {
                let reg = reg.clone();
                let trusted = inp.ctx().map(|c| c.trusted().clone());
                let raw_args = inp.payload().clone();
                let sq_ctx_guard = inp
                    .ctx()
                    .and_then(|c| c.extensions.get::<crate::role_fork::SideQuestionGuard>())
                    .map(|g| (*g).clone());
                let waiting_on_explicit =
                    raw_args.get("waiting_on").is_some_and(|v| !v.is_null());
                async move {
                    if a.side_question || a.branch_id.is_some() || !a.attachments.is_empty() {
                        return Err(
                            "store_reply does not accept UI-only side_question, branch_id, or attachments"
                                .into(),
                        );
                    }
                    let ctx_peers = match trusted.as_deref() {
                        Some(t) => crate::spawn::read_trusted_allowed_peers(t)?,
                        None => None,
                    };
                    let slot = reg.resolve_turn_store(
                        a.store.as_deref(),
                        trusted.as_deref(),
                        StoreAccessKind::Write,
                    )?;
                    let c = trusted.as_deref().map_or_else(
                        || slot.default_caller.clone(),
                        |t| {
                            caller_for_store_ctx(
                                t,
                                Some(&slot.alias),
                                t.get("spawn_id").and_then(serde_json::Value::as_str),
                                &slot.default_caller,
                            )
                        },
                    );
                    if let Some(pin) = crate::role_fork::SideQuestionGuard::active_pin_for_trusted(
                        sq_ctx_guard.as_ref(),
                        trusted.as_deref(),
                        &c.principal,
                    ) {
                        crate::role_fork::check_side_question_tool_call_for_store(
                            &pin.store_alias,
                            &pin.branch_id,
                            Some(&slot.alias),
                            "store_reply",
                            DoorClass::TwoWay,
                            &raw_args,
                        )?;
                    }
                    let s = slot.backend;
                    let out = tokio::task::spawn_blocking(move || {
                        reject_store_principal(&c)?;
                        if !waiting_on_explicit {
                            crate::waiting_sync::check_untagged_human_decision_reply(s.as_ref(), &c, &a)?;
                        }
                        crate::waiting_sync::check_human_wait_reply_length(&c, &a)?;
                        reply_in_store_with_peers(s.as_ref(), &c, a, ctx_peers.as_deref())
                            .map_err(String::from)
                    })
                    .await
                    .map_err(|e| format!("store_reply: {e}"))??;
                    serde_json::to_string(&out)
                        .map(impromptu_core::Output::text)
                        .map_err(|e| e.to_string())
                }
            },
        );
        if let Some(meta) = reply_fn.meta.as_object_mut() {
            meta.insert("plugin".to_string(), serde_json::json!("actor_bridge"));
        }
        impromptu_core::agent::model::register_turn_tool(ctx, reply_fn);
    }
    add_swarm_tool(
        ctx,
        tools,
        "store_conversation",
        |a: &ConversationQuery| a.store.as_deref(),
        |s, _, a| query_conversation(s.as_ref(), a).map_err(String::from),
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_fork",
        |a: &ForkReq| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            fork_conversation(s.as_ref(), &c, a).map_err(String::from)
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_branch_lineage",
        |a: &BranchLineageQuery| a.store.as_deref(),
        |s, _, a| branch_lineage(s.as_ref(), &a.branch_id).map_err(String::from),
    );
    add_swarm_tool(
        ctx,
        tools,
        "tags_merge",
        |a: &MergeTagsToolArgs| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            merge_tags(
                s.as_ref(),
                &c,
                MergeTagsReq {
                    source_tag: a.source_tag,
                    target_tag: a.target_tag,
                    source_node_id: a.source_node_id,
                    target_node_id: a.target_node_id,
                    expected_source_version: a.expected_source_version,
                    expected_target_version: a.expected_target_version,
                },
            )
            .map_err(|e| e.to_string())
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "tags_similar",
        |a: &SimilarTagsToolArgs| a.store.as_deref(),
        |s, _, a| {
            find_similar_tags_and_nodes(s.as_ref(), a.node_id.as_deref(), a.threshold)
                .map_err(|e| e.to_string())
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "node_merge",
        |a: &NodeMergeToolArgs| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            node_merge(
                s.as_ref(),
                &c,
                NodeMergeReq {
                    source_node_id: a.source_node_id,
                    target_node_id: a.target_node_id,
                    expected_source_version: a.expected_source_version,
                    expected_target_version: a.expected_target_version,
                },
            )
            .map_err(|e| e.to_string())
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "channel_subscribe",
        |a: &ChannelSubReq| a.store.as_deref(),
        |s, c, a| channel_subscribe(s.as_ref(), &c, a).map_err(format_workflow_error),
    );
    add_swarm_tool(
        ctx,
        tools,
        "channel_unsubscribe",
        |a: &ChannelSubReq| a.store.as_deref(),
        |s, c, a| channel_unsubscribe(s.as_ref(), &c, a).map_err(format_workflow_error),
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_react",
        |a: &ReactReq| a.store.as_deref(),
        |s, c, a| apply_reaction(s.as_ref(), &c, a).map_err(format_workflow_error),
    );
    add_swarm_tool(
        ctx,
        tools,
        "set_waiting_on",
        |a: &SetWaitingOnReq| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            set_waiting_on(s.as_ref(), &c, a)
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_migrate",
        |a: &StoreMigrateReq| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            migrate_store_graph(s.as_ref(), &c, a)
        },
    );
    promote::register_promote_tools(ctx, tools);
    for f in &mut ctx.funcs {
        if f.is_tool() {
            if let Some(door) = swarm_domain_tool_door(&f.name) {
                *f = f.clone().with_door(door);
            }
        }
    }
    register_waiting_pulse_collector(ctx, &crate::store_host::SharedTurnStoreResolver(Arc::clone(tools)));
}

#[derive(Debug, Clone, Default)]
struct OopSwarmToolCtx {
    config_path: Option<std::path::PathBuf>,
    store_target: Option<String>,
    principal: Option<String>,
}

fn auth_token_bound_caller() -> Result<Option<Caller>, String> {
    let Ok(raw) = std::env::var(STORE_AUTH_TOKEN_ENV) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    let Some((principal, hex_mac)) = trimmed.rsplit_once('.') else {
        return Ok(None);
    };
    let principal = principal.trim();
    if principal.is_empty()
        || hex_mac.len() != 64
        || !hex_mac.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Ok(None);
    }
    Caller::from_external(principal).map(Some)
}

fn resolve_oop_swarm_caller(
    auth_caller: Option<&Caller>,
    host_principal: Option<&str>,
    cfg_principal: Option<&str>,
) -> Result<Caller, String> {
    if let Some(c) = auth_caller {
        return Ok(c.clone());
    }
    if let Some(hp) = host_principal.map(str::trim).filter(|s| !s.is_empty()) {
        return Caller::from_external(hp);
    }
    if let Some(cp) = cfg_principal.map(str::trim).filter(|s| !s.is_empty()) {
        return Caller::from_external(cp);
    }
    Ok(Caller::default())
}

struct HostBackendOpener<'a> {
    host: &'a dyn PluginStoreHost,
    cfg_path: Option<&'a std::path::Path>,
    store_socket: Option<&'a std::path::Path>,
}

impl StoreBackendOpener for HostBackendOpener<'_> {
    fn open_backend(&self, target: &StoreTarget) -> Result<Arc<dyn StoreBackend>, String> {
        self.host.open_from_config_with_socket(target, self.cfg_path, self.store_socket)
    }
}

fn open_oop_swarm_store_tools(
    hello_ctx: &OopSwarmToolCtx,
    host: Option<&dyn PluginStoreHost>,
    peer_slot: &impromptu_core::plugin::PluginPeerSlot,
    rt_handle: &tokio::runtime::Handle,
) -> Result<SwarmBackendRouter, String> {
    use crate::local_io::resolve_config_path;
    let auth_caller = auth_token_bound_caller()?;
    let cfg_path = resolve_config_path(hello_ctx.config_path.as_deref());
    let cfg = SwarmStoreConfig::load_from_path(cfg_path.as_deref())
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    let explicit_target = hello_ctx.store_target.clone().or_else(|| {
        std::env::var(STORE_BACKEND_ENV_TARGET)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    if let Some(h) = host {
        let env_socket = std::env::var_os(STORE_SOCKET_ENV)
            .filter(|s| !s.is_empty())
            .map(std::path::PathBuf::from);
        let opener = HostBackendOpener {
            host: h,
            cfg_path: cfg_path.as_deref(),
            store_socket: env_socket.as_deref(),
        };
        return open_oop_swarm_store_tools_with_opener(
            hello_ctx,
            &cfg,
            cfg_path.as_deref(),
            &opener,
            auth_caller.as_ref(),
            explicit_target.as_deref(),
        );
    }
    open_oop_swarm_store_tools_via_bridge(
        hello_ctx,
        &cfg,
        auth_caller.as_ref(),
        explicit_target.as_deref(),
        peer_slot,
        rt_handle,
    )
}

fn open_oop_swarm_store_tools_via_bridge(
    hello_ctx: &OopSwarmToolCtx,
    cfg: &SwarmStoreConfig,
    auth_caller: Option<&Caller>,
    explicit_target: Option<&str>,
    peer_slot: &impromptu_core::plugin::PluginPeerSlot,
    rt_handle: &tokio::runtime::Handle,
) -> Result<SwarmBackendRouter, String> {
    let atts = match explicit_target {
        Some(raw) => effective_attachments_for_explicit_target(cfg, raw)
            .map_err(|e| redact_uri_passwords_in_text(&e))?,
        None => cfg.effective_attachments().map_err(|e| redact_uri_passwords_in_text(&e))?,
    };
    let primary_att = atts.iter().find(|a| a.primary).or_else(|| atts.first());
    let primary_alias =
        primary_att.map(|a| a.alias.clone()).unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
    let primary_cfg_principal =
        primary_att.and_then(|a| a.principal.as_deref()).or(cfg.principal.as_deref());
    let primary_caller = resolve_oop_swarm_caller(
        auth_caller,
        hello_ctx.principal.as_deref(),
        primary_cfg_principal.or(Some("agent:swarm")),
    )?;
    let is_noop = explicit_target.is_some_and(is_noop_target)
        || (explicit_target.is_none()
            && primary_att.and_then(|a| a.path.as_deref()).is_some_and(is_noop_target));
    if let Some(raw) = explicit_target.filter(|r| !is_noop_target(r)) {
        let _ = StoreTarget::parse(raw).map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    let backend: Arc<dyn StoreBackend> = if is_noop {
        noop_store_backend()
    } else {
        build_bridge_store_backend(peer_slot.clone(), rt_handle.clone(), None)
    };
    if !is_noop {
        if let Some(uid) = primary_att
            .and_then(|a| a.store_uid.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            verify_pinned_store_uid_backend(&primary_alias, backend.as_ref(), uid)?;
        }
    }
    let mut modes = std::collections::BTreeMap::new();
    if let Some(pa) = primary_att {
        modes.insert(primary_alias.clone(), pa.mode);
    }
    let mut slots = vec![SwarmBackendSlot {
        alias: primary_alias.clone(),
        backend,
        default_caller: primary_caller.clone(),
        primary: true,
    }];
    if !is_noop {
        for att in atts.iter().filter(|a| a.alias != primary_alias) {
            let att_noop = att.path.as_deref().is_some_and(is_noop_target);
            let att_backend: Arc<dyn StoreBackend> = if att_noop {
                noop_store_backend()
            } else {
                build_bridge_store_backend(
                    peer_slot.clone(),
                    rt_handle.clone(),
                    Some(att.alias.clone()),
                )
            };
            if !att_noop {
                if let Some(uid) =
                    att.store_uid.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    verify_pinned_store_uid_backend(&att.alias, att_backend.as_ref(), uid)?;
                }
            }
            let att_caller = match auth_caller {
                Some(ac) => ac.clone(),
                None => match att.principal.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(p) => resolve_oop_swarm_caller(None, None, Some(p))?,
                    None => primary_caller.clone(),
                },
            };
            modes.insert(att.alias.clone(), att.mode);
            slots.push(SwarmBackendSlot {
                alias: att.alias.clone(),
                backend: att_backend,
                default_caller: att_caller,
                primary: false,
            });
        }
    }
    SwarmBackendRouter::from_slots(slots)
        .map(|r| r.with_modes(modes).with_bridge_only(true))
}

fn effective_attachments_for_explicit_target(
    cfg: &SwarmStoreConfig,
    raw_target: &str,
) -> Result<Vec<SwarmStoreAttachment>, String> {
    if cfg.attachments.is_empty() {
        if matches!(cfg.resolve_backend()?, StoreBackendKind::Plugin(_))
            && cfg.path.as_deref().map(str::trim).is_none_or(str::is_empty)
        {
            return Ok(Vec::new());
        }
        return cfg.effective_attachments();
    }
    if cfg.resolve_primary_target(None).is_err()
        && matches!(cfg.resolve_backend()?, StoreBackendKind::Plugin(_))
        && cfg.path.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        let mut adjusted = cfg.clone();
        let has_explicit_primary_or_default = cfg
            .attachments
            .iter()
            .any(|a| a.primary || a.alias.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS));
        let matches_att = cfg.attachments.iter().any(|a| {
            a.path
                .as_deref()
                .is_some_and(|p| redact_store_uri(p.trim()) == redact_store_uri(raw_target.trim()))
        });
        if !has_explicit_primary_or_default
            && !matches_att
            && parse_store_uri_scheme(raw_target.trim()).is_some()
        {
            adjusted.path = Some(raw_target.trim().to_string());
            if adjusted.resolve_primary_target(None).is_ok() {
                return adjusted.effective_attachments();
            }
            adjusted.path = None;
        }
        adjusted.backend = None;
        return adjusted.effective_attachments();
    }
    cfg.effective_attachments()
}

fn open_oop_swarm_store_tools_with_opener(
    hello_ctx: &OopSwarmToolCtx,
    cfg: &SwarmStoreConfig,
    cfg_path: Option<&std::path::Path>,
    opener: &dyn StoreBackendOpener,
    auth_caller: Option<&Caller>,
    explicit_target: Option<&str>,
) -> Result<SwarmBackendRouter, String> {
    if let Some(raw_target) = explicit_target {
        let atts = effective_attachments_for_explicit_target(cfg, raw_target)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let primary_att = atts.iter().find(|a| a.primary).or_else(|| atts.first());
        let primary_alias = primary_att
            .map(|a| a.alias.clone())
            .unwrap_or_else(|| DEFAULT_STORE_ALIAS.to_string());
        let primary_cfg_principal =
            primary_att.and_then(|a| a.principal.as_deref()).or(cfg.principal.as_deref());
        let primary_caller = resolve_oop_swarm_caller(
            auth_caller,
            hello_ctx.principal.as_deref(),
            primary_cfg_principal,
        )?;
        let primary_store = if is_noop_target(raw_target) {
            noop_store_backend()
        } else {
            let parsed =
                StoreTarget::parse(raw_target).map_err(|e| redact_uri_passwords_in_text(&e))?;
            opener.open_backend(&parsed).map_err(|e| redact_uri_passwords_in_text(&e))?
        };
        if let Some(uid) = primary_att
            .and_then(|a| a.store_uid.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            verify_pinned_store_uid_backend(&primary_alias, primary_store.as_ref(), uid)?;
        }
        let mut modes = std::collections::BTreeMap::new();
        if let Some(pa) = primary_att {
            modes.insert(primary_alias.clone(), pa.mode);
        }
        let mut slots = vec![SwarmBackendSlot {
            alias: primary_alias.clone(),
            backend: primary_store,
            default_caller: primary_caller,
            primary: true,
        }];
        for att in atts {
            if att.primary || att.alias.eq_ignore_ascii_case(&primary_alias) {
                continue;
            }
            if let Some(ref raw) = att.path {
                let sc = resolve_oop_swarm_caller(
                    auth_caller,
                    att.principal.as_deref(),
                    hello_ctx.principal.as_deref(),
                )?;
                let parsed = StoreTarget::parse(raw).map_err(|e| {
                    format!(
                        "store attachment '{}' invalid target: {}",
                        att.alias,
                        redact_uri_passwords_in_text(&e)
                    )
                })?;
                let st =
                    opener.open_backend(&parsed).map_err(|e| redact_uri_passwords_in_text(&e))?;
                if let Some(uid) =
                    att.store_uid.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    verify_pinned_store_uid_backend(&att.alias, st.as_ref(), uid)?;
                }
                modes.insert(att.alias.clone(), att.mode);
                slots.push(SwarmBackendSlot {
                    alias: att.alias,
                    backend: st,
                    default_caller: sc,
                    primary: false,
                });
            }
        }
        return SwarmBackendRouter::from_slots(slots).map(|r| r.with_modes(modes));
    }
    let atts = cfg.effective_attachments().map_err(|e| redact_uri_passwords_in_text(&e))?;
    if !atts.is_empty() {
        let mut slots = Vec::with_capacity(atts.len());
        let mut modes = std::collections::BTreeMap::new();
        for att in atts {
            let Some(ref raw) = att.path else {
                return Err(format!("store attachment '{}' requires a valid path", att.alias));
            };
            let sc = if att.primary {
                resolve_oop_swarm_caller(
                    auth_caller,
                    hello_ctx.principal.as_deref(),
                    att.principal.as_deref().or(cfg.principal.as_deref()),
                )?
            } else {
                resolve_oop_swarm_caller(
                    auth_caller,
                    att.principal.as_deref(),
                    hello_ctx.principal.as_deref(),
                )?
            };
            let st = if is_noop_target(raw) {
                noop_store_backend()
            } else {
                let parsed = StoreTarget::parse(raw).map_err(|e| {
                    format!(
                        "store attachment '{}' invalid target: {}",
                        att.alias,
                        redact_uri_passwords_in_text(&e)
                    )
                })?;
                opener.open_backend(&parsed).map_err(|e| redact_uri_passwords_in_text(&e))?
            };
            if let Some(uid) = att.store_uid.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                verify_pinned_store_uid_backend(&att.alias, st.as_ref(), uid)?;
            }
            modes.insert(att.alias.clone(), att.mode);
            slots.push(SwarmBackendSlot {
                alias: att.alias,
                backend: st,
                default_caller: sc,
                primary: att.primary,
            });
        }
        return SwarmBackendRouter::from_slots(slots).map(|r| r.with_modes(modes));
    }
    let caller = resolve_oop_swarm_caller(
        auth_caller,
        hello_ctx.principal.as_deref(),
        cfg.principal.as_deref(),
    )?;
    if cfg_path.is_some() {
        let _ = SwarmStoreConfig::load_from_path(cfg_path)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
    }
    let db = resolve_default_store_db_path(None);
    let parsed = impromptu_core::state::StoreTarget::Sqlite(db);
    let opened = opener.open_backend(&parsed).map_err(|e| redact_uri_passwords_in_text(&e))?;
    let st = opened;
    Ok(SwarmBackendRouter::single(st, caller))
}

/// Attaches Swarm's 15 standalone OOP domain tools (`tools/list` + lazy `tools/call` routed strictly
/// over the host's A2 reverse-RPC [`BridgeStoreBackend`]) with zero direct database access.
pub fn attach_oop_swarm_domain_tools(
    builder: impromptu_core::plugin::PluginBuilder,
) -> impromptu_core::plugin::PluginBuilder {
    attach_oop_swarm_domain_tools_inner(builder, None)
}

/// Host-injected variant of [`attach_oop_swarm_domain_tools`] delegating lazy `StoreTarget` opens
/// (including multi-store attachments) to `host` (e.g. `DefaultPluginStoreHost`).
pub fn attach_oop_swarm_domain_tools_with_host(
    builder: impromptu_core::plugin::PluginBuilder,
    host: Arc<dyn PluginStoreHost>,
) -> impromptu_core::plugin::PluginBuilder {
    attach_oop_swarm_domain_tools_inner(builder, Some(host))
}

fn attach_oop_swarm_domain_tools_inner(
    mut builder: impromptu_core::plugin::PluginBuilder,
    host: Option<Arc<dyn PluginStoreHost>>,
) -> impromptu_core::plugin::PluginBuilder {
    use impromptu_core::lock_or_recover;
    use std::sync::Mutex;

    let mut probe = Context::new();
    register_swarm_domain_tools(
        &mut probe,
        &SwarmBackendRouter::single(noop_store_backend(), Caller::new("agent")),
    );
    for f in probe.funcs.iter().filter(|f| f.is_tool()) {
        builder = builder.tool_decl(tool_decl_from_func(f, None));
    }
    let hello_ctx: Arc<Mutex<OopSwarmToolCtx>> = Arc::new(Mutex::new(OopSwarmToolCtx::default()));
    let cache: Arc<Mutex<Option<SwarmBackendRouter>>> = Arc::new(Mutex::new(None));
    let hello_ctx_w = Arc::clone(&hello_ctx);
    let cache_w = Arc::clone(&cache);
    let peer_slot = Arc::new(Mutex::new(impromptu_core::plugin::PluginPeerSlot::default()));
    let peer_hello = Arc::clone(&peer_slot);
    builder = builder.on_hello(move |hello, _reply, slot| {
        let config_path = hello.host.config_path.filter(|p| !p.as_os_str().is_empty());
        let store_target = hello
            .host
            .store_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                hello
                    .config
                    .get("store")
                    .and_then(|s| s.get("target"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        let principal = hello
            .host
            .principal
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        *lock_or_recover(&hello_ctx_w) = OopSwarmToolCtx { config_path, store_target, principal };
        *lock_or_recover(&cache_w) = None;
        *lock_or_recover(&peer_hello) = slot.clone();
        Ok(())
    });
    builder.on_tool_call(move |env, cancel| {
        use impromptu_core::plugin::ToolCallResult;
        use impromptu_core::rpc::{RpcError, RpcErrorCode};
        use impromptu_core::tool::OutputTurnExt as _;
        use impromptu_core::{BoxFut, Event, StateFn};
        let hello_ctx = Arc::clone(&hello_ctx);
        let cache = Arc::clone(&cache);
        let host = host.clone();
        let slot_tool = lock_or_recover(&peer_slot).clone();
        async move {
            if !SWARM_DOMAIN_TOOL_NAMES.contains(&env.name.as_str()) {
                return Err(RpcError::new(
                    RpcErrorCode::MethodNotFound,
                    format!("swarm: unknown tool '{}'", env.name),
                ));
            }
            let cached = lock_or_recover(&cache).clone();
            let tools = match cached {
                Some(t) => t,
                None => {
                    let snap = lock_or_recover(&hello_ctx).clone();
                    let slot_open = slot_tool.clone();
                    let rt_handle = tokio::runtime::Handle::current();
                    let opened = tokio::task::spawn_blocking(move || {
                        open_oop_swarm_store_tools(&snap, host.as_deref(), &slot_open, &rt_handle)
                    })
                    .await
                    .map_err(|e| {
                        RpcError::new(
                            RpcErrorCode::InternalError,
                            format!("swarm tool store open join failed: {e}"),
                        )
                    })?;
                    match opened {
                        Ok(built) => {
                            *lock_or_recover(&cache) = Some(built.clone());
                            built
                        }
                        Err(err) => {
                            let code = if err.trim_start().starts_with(PERMISSION_DENIED_PREFIX) {
                                RpcErrorCode::Forbidden
                            } else {
                                RpcErrorCode::InternalError
                            };
                            return Err(RpcError::new(
                                code,
                                format!("swarm tool store open failed: {err}"),
                            ));
                        }
                    }
                }
            };
            let mut live = Context::new();
            register_swarm_domain_tools(&mut live, &tools);
            let Some(func) = live.funcs.into_iter().find(|h| h.is_tool() && h.name == env.name)
            else {
                return Err(RpcError::new(
                    RpcErrorCode::MethodNotFound,
                    format!("swarm: unknown tool '{}'", env.name),
                ));
            };
            let mut inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn);
            if !env.trusted.is_empty() {
                let mut ctx = Context::default();
                ctx.cancel = cancel;
                ctx.set_trusted_map(Arc::new(env.trusted));
                inp = inp.with_ctx(Arc::new(ctx));
            }
            let state_fn: StateFn =
                Arc::new(move |key: String| -> BoxFut<Result<Option<serde_json::Value>, String>> {
                    let slot_tool = slot_tool.clone();
                    Box::pin(async move { slot_tool.state_get(key).await.map_err(|e| e.message) })
                });
            let out = func.invoke(inp, Some(state_fn)).await.map_err(|e| {
                let code = if e.trim_start().starts_with(PERMISSION_DENIED_PREFIX) {
                    RpcErrorCode::Forbidden
                } else {
                    RpcErrorCode::InternalError
                };
                RpcError::new(code, e)
            })?;
            let parts = out.parts();
            let text = match &out.value {
                serde_json::Value::Null => None,
                serde_json::Value::String(s) => Some(s.clone()),
                other => Some(other.to_string()),
            };
            Ok(ToolCallResult { text, parts, state_patch: out.state_patch })
        }
    })
}

#[cfg(test)]
mod oop_store_tools_tests {
    use crate::store_config::{SwarmStoreAttachment as StoreAttachment, SwarmStoreConfig as StoreConfig};
    use impromptu_store::StoreRouter;
    use super::*;
    use impromptu_store::adapter::StoreAccessMode;
    use impromptu_core::state::{
        CommitError, CommitOp, CommitResult, Handle, Precondition, StoreBackend, StoreRead,
        StoreReadResult, StoreSubscription, TableSchema,
    };
    use impromptu_store::{
        MemoryBackend, Store,
    };
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct ProbeBackend {
        inner: MemoryBackend,
        mode: AtomicU8, // 0 = ok, 1 = empty uid, 2 = invalid uid, 3 = sync_meta err, 4 = forbidden blob read
        commits: AtomicUsize,
        ddl: AtomicUsize,
    }

    impl ProbeBackend {
        fn new() -> Self {
            Self {
                inner: MemoryBackend::new(),
                mode: AtomicU8::new(0),
                commits: AtomicUsize::new(0),
                ddl: AtomicUsize::new(0),
            }
        }
    }

    impl StoreBackend for ProbeBackend {
        fn read(&self, q: StoreRead) -> Result<StoreReadResult, String> {
            if matches!(q, StoreRead::SyncMeta) {
                match self.mode.load(Ordering::SeqCst) {
                    1 => {
                        return match self.inner.read(q)? {
                            StoreReadResult::SyncMeta(mut m) => {
                                m.store_uid.clear();
                                Ok(StoreReadResult::SyncMeta(m))
                            }
                            other => Ok(other),
                        };
                    }
                    2 => {
                        return match self.inner.read(q)? {
                            StoreReadResult::SyncMeta(mut m) => {
                                m.store_uid = "NOT-HEX".into();
                                Ok(StoreReadResult::SyncMeta(m))
                            }
                            other => Ok(other),
                        };
                    }
                    3 => {
                        return Err(
                            "sync_meta boom on postgres://alice:topsecret@db.example/app".into(),
                        );
                    }
                    _ => {}
                }
            }
            self.inner.read(q)
        }

        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.commits.fetch_add(1, Ordering::SeqCst);
            self.inner.commit(pre, ops)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn ensure_table(&self, spec: &TableSchema) -> Result<(), String> {
            self.ddl.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(spec)
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }

        fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
            self.inner.advance_after_cursor(seq)
        }

        fn file_action(
            &self,
            path: &str,
            action: impromptu_core::state::StoreFileAction,
        ) -> Result<impromptu_core::state::StoreFileResult, String> {
            if self.mode.load(Ordering::SeqCst) == 4
                && matches!(action, impromptu_core::state::StoreFileAction::Read)
            {
                return Err(format!(
                    "permission denied: principal 'agent:alice--lead' cannot read store file '{path}'"
                ));
            }
            self.inner.file_action(path, action)
        }
    }

    struct MapOpener {
        by_key: BTreeMap<String, Arc<ProbeBackend>>,
        opened: Mutex<Vec<String>>,
    }

    impl MapOpener {
        fn key(target: &impromptu_core::state::StoreTarget) -> String {
            match target {
                impromptu_core::state::StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
                impromptu_core::state::StoreTarget::Memory => "memory".into(),
                impromptu_core::state::StoreTarget::Uri(u) => u.clone(),
            }
        }
    }

    impl StoreBackendOpener for MapOpener {
        fn open_backend(
            &self,
            target: &impromptu_core::state::StoreTarget,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            let k = Self::key(target);
            self.opened.lock().unwrap().push(k.clone());
            let be = self
                .by_key
                .get(&k)
                .ok_or_else(|| format!("unexpected open target: {k}"))?;
            Ok(Arc::clone(be) as Arc<dyn StoreBackend>)
        }
    }

    fn make_two_store_cfg(
        personal_path: &str,
        team_path: &str,
        personal_uid: Option<String>,
        personal_mode: StoreAccessMode,
    ) -> StoreConfig {
        StoreConfig {
            attachments: vec![
                StoreAttachment {
                    alias: "personal".into(),
                    path: Some(personal_path.into()),
                    principal: Some("agent:alice-personal".into()),
                    mode: personal_mode,
                    store_uid: personal_uid,
                    primary: true,
                    ..Default::default()
                },
                StoreAttachment {
                    alias: "team-a".into(),
                    path: Some(team_path.into()),
                    principal: Some("agent:alice--lead".into()),
                    mode: StoreAccessMode::Ro,
                    primary: false,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn open_oop_swarm_binds_non_default_primary_alias_mode_and_principal() {
        let tmp = tempfile::TempDir::new().unwrap();
        let p_path = tmp.path().join("personal.db").to_string_lossy().into_owned();
        let t_path = tmp.path().join("team-a.db").to_string_lossy().into_owned();
        let p_be = Arc::new(ProbeBackend::new());
        let t_be = Arc::new(ProbeBackend::new());
        let real_uid = Store::from_backend_unhooked(Arc::clone(&p_be) as Arc<dyn StoreBackend>)
            .sync_meta()
            .unwrap()
            .store_uid;
        let opener = MapOpener {
            by_key: BTreeMap::from([
                (p_path.clone(), Arc::clone(&p_be)),
                (t_path.clone(), Arc::clone(&t_be)),
            ]),
            opened: Mutex::new(Vec::new()),
        };
        let cfg = make_two_store_cfg(&p_path, &t_path, Some(real_uid), StoreAccessMode::Ro);
        let hello = OopSwarmToolCtx {
            config_path: None,
            store_target: Some(p_path.clone()),
            principal: None,
        };
        let router = open_oop_swarm_store_tools_with_opener(
            &hello,
            &cfg,
            None,
            &opener,
            None,
            Some(&p_path),
        )
        .expect("open with matching primary store_uid");

        let primary = router.resolve(None).expect("primary slot");
        assert_eq!(primary.alias, "personal");
        assert!(primary.primary);
        assert_eq!(primary.default_caller.principal, "agent:alice-personal");
        assert!(router.resolve(Some("default")).is_err(), "must not hardcode default alias");
        assert_eq!(router.mode_for("personal"), StoreAccessMode::Ro);
        let team = router.resolve(Some("team-a")).expect("team-a slot");
        assert_eq!(team.default_caller.principal, "agent:alice--lead");
        assert_eq!(router.mode_for("team-a"), StoreAccessMode::Ro);
        assert_eq!(p_be.commits.load(Ordering::SeqCst), 0);
        assert_eq!(p_be.ddl.load(Ordering::SeqCst), 0);

        // Also allow a secondary attachment literally named "default" when primary is "personal".
        let mut cfg_with_default_sec =
            make_two_store_cfg(&p_path, &t_path, None, StoreAccessMode::Rw);
        cfg_with_default_sec.attachments[1].alias = "default".into();
        let router2 = open_oop_swarm_store_tools_with_opener(
            &hello,
            &cfg_with_default_sec,
            None,
            &opener,
            None,
            Some(&p_path),
        )
        .expect("open with secondary named default");
        assert_eq!(router2.resolve(None).unwrap().alias, "personal");
        assert!(!router2.resolve(Some("default")).unwrap().primary);
        assert_eq!(router2.mode_for("personal"), StoreAccessMode::Rw);
        assert_eq!(router2.mode_for("default"), StoreAccessMode::Ro);
    }

    #[test]
    fn open_oop_swarm_primary_pinned_store_uid_fails_closed_before_secondary_or_writes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let p_path = tmp.path().join("personal.db").to_string_lossy().into_owned();
        let t_path = tmp.path().join("team-a.db").to_string_lossy().into_owned();
        let p_be = Arc::new(ProbeBackend::new());
        let t_be = Arc::new(ProbeBackend::new());
        let real_uid = Store::from_backend_unhooked(Arc::clone(&p_be) as Arc<dyn StoreBackend>)
            .sync_meta()
            .unwrap()
            .store_uid;
        let wrong_uid = if real_uid.starts_with('0') {
            "11111111111111111111111111111111"
        } else {
            "00000000000000000000000000000000"
        };
        let hello = OopSwarmToolCtx {
            config_path: None,
            store_target: Some(p_path.clone()),
            principal: Some("agent:lead".into()),
        };

        for (label, mode, expected_uid, needle) in [
            ("mismatch", 0u8, wrong_uid.to_string(), "mismatch"),
            ("empty", 1u8, real_uid.clone(), "empty"),
            ("invalid", 2u8, real_uid.clone(), "mismatch"),
            ("sync_meta_err", 3u8, real_uid.clone(), "sync_meta error"),
        ] {
            p_be.mode.store(mode, Ordering::SeqCst);
            let opener = MapOpener {
                by_key: BTreeMap::from([
                    (p_path.clone(), Arc::clone(&p_be)),
                    (t_path.clone(), Arc::clone(&t_be)),
                ]),
                opened: Mutex::new(Vec::new()),
            };
            let cfg = make_two_store_cfg(&p_path, &t_path, Some(expected_uid), StoreAccessMode::Rw);
            let err = match open_oop_swarm_store_tools_with_opener(
                &hello,
                &cfg,
                None,
                &opener,
                None,
                Some(&p_path),
            ) {
                Ok(_) => panic!("{label}: expected pinned primary store_uid failure"),
                Err(e) => e,
            };
            assert!(err.contains(needle), "{label}: expected '{needle}' in '{err}'");
            assert!(!err.contains("topsecret"), "{label}: leaked URI password in '{err}'");
            assert_eq!(
                *opener.opened.lock().unwrap(),
                vec![p_path.clone()],
                "{label}: must not open secondary attachments after primary uid failure"
            );
            assert_eq!(p_be.commits.load(Ordering::SeqCst), 0, "{label}: zero commits");
            assert_eq!(p_be.ddl.load(Ordering::SeqCst), 0, "{label}: zero DDL");
            assert_eq!(t_be.commits.load(Ordering::SeqCst), 0, "{label}: zero team commits");
            assert_eq!(t_be.ddl.load(Ordering::SeqCst), 0, "{label}: zero team DDL");
        }

        // Empty/whitespace configured store_uid is unpinned and still succeeds.
        p_be.mode.store(0, Ordering::SeqCst);
        let opener = MapOpener {
            by_key: BTreeMap::from([
                (p_path.clone(), Arc::clone(&p_be)),
                (t_path.clone(), Arc::clone(&t_be)),
            ]),
            opened: Mutex::new(Vec::new()),
        };
        let cfg = make_two_store_cfg(&p_path, &t_path, Some("   ".into()), StoreAccessMode::Rw);
        let router = open_oop_swarm_store_tools_with_opener(
            &hello,
            &cfg,
            None,
            &opener,
            None,
            Some(&p_path),
        )
        .expect("blank store_uid treated as unpinned");
        assert_eq!(router.resolve(None).unwrap().alias, "personal");
    }

    #[test]
    fn open_oop_swarm_postgres_backend_without_cfg_path_uses_explicit_target() {
        let target = "postgres://app:<redacted>@127.0.0.1:5432/main";
        let be = Arc::new(ProbeBackend::new());
        let opener = MapOpener {
            by_key: BTreeMap::from([(target.to_string(), Arc::clone(&be))]),
            opened: Mutex::new(Vec::new()),
        };
        let cfg = StoreConfig {
            backend: Some("postgres".into()),
            principal: Some("agent:lead".into()),
            ..Default::default()
        };
        let hello = OopSwarmToolCtx {
            config_path: None,
            store_target: Some(target.into()),
            principal: None,
        };
        let router = open_oop_swarm_store_tools_with_opener(
            &hello,
            &cfg,
            None,
            &opener,
            None,
            Some(target),
        )
        .expect("single-user postgres primary with explicit host.store_target");
        assert_eq!(router.resolve(None).unwrap().alias, impromptu_store::DEFAULT_STORE_ALIAS);
        assert_eq!(router.resolve(None).unwrap().default_caller.principal, "agent:lead");

        let bad_cfg = StoreConfig {
            attachments: vec![StoreAttachment {
                alias: "postgres://user:secret@host/db".into(),
                path: Some("memory".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = match open_oop_swarm_store_tools_with_opener(
            &hello,
            &bad_cfg,
            None,
            &opener,
            None,
            Some(target),
        ) {
            Ok(_) => panic!("invalid attachment alias must fail closed"),
            Err(e) => e,
        };
        assert!(!err.contains("secret"), "leaked URI password in {err}");
    }

    #[tokio::test]
    async fn m1_3d2_route_agent_send_confines_shared_primary_and_forked_inproc() {
        use impromptu_store::adapter::StoreProfile;
        use impromptu_store::in_memory_store;
        use impromptu_store::tools::{StoreRouter, StoreSlot};
        use impromptu_core::state::Caller;
        use impromptu_store::AttachedStore;

        let team_a = in_memory_store();
        crate::actors::actor_upsert(
            &team_a,
            &Caller::raw("human:alice"),
            crate::actors::ActorUpsertReq {
                id: Some("alice--lead".into()),
                ..Default::default()
            },
        )
        .unwrap();
        crate::actors::actor_upsert(
            &team_a,
            &Caller::raw("human:bob"),
            crate::actors::ActorUpsertReq {
                id: Some("bob--helper".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let make_ctx = |alias: &str, profile: &str, scope_profile: Option<&str>, attach: bool| {
            let mut ctx = Context::new();
            ctx.set_trusted("principal", json!("agent:alice--lead"));
            ctx.set_trusted(
                "stores",
                json!({
                    alias: {
                        "principal": "agent:alice--lead",
                        "primary": true,
                        "mode": "rw",
                        "profile": profile,
                        "remote": profile == StoreProfile::Shared.as_str(),
                        "store_uid": "0123456789abcdef0123456789abcdef",
                    }
                }),
            );
            if let Some(sp) = scope_profile {
                ctx.set_trusted(
                    "turn_store",
                    json!({
                        "origin_alias": alias,
                        "origin_uid": "0123456789abcdef0123456789abcdef",
                        "origin_profile": sp,
                        "origin_remote": sp == StoreProfile::Shared.as_str(),
                        "allowed_read": [alias],
                        "allowed_write": [alias],
                        "initiating_principal": "human:bob",
                        "provenance": "request",
                    }),
                );
            }
            if attach {
                ctx.extensions.insert(AttachedStore {
                    alias: alias.into(),
                    store: team_a.clone().with_caller(Caller::new("agent:alice--lead")),
                    principal: Some("agent:alice--lead".into()),
                    role: None,
                    primary: true,
                    watcher: None,
                });
            }
            let router = StoreRouter::from_stores(vec![StoreSlot {
                alias: alias.into(),
                store: team_a.clone(),
                default_caller: Caller::new("agent:alice--lead"),
                primary: true,
            }])
            .unwrap()
            .with_modes(BTreeMap::from([(alias.to_string(), StoreAccessMode::Rw)]));
            ctx.extensions.insert(router);
            ctx
        };

        // SingleUser personal primary (including loopback PG remote=true, profile=personal) stays Ok(None).
        let mut personal_ctx = make_ctx("personal", "personal", Some("personal"), true);
        let mut ts = personal_ctx.trusted()["turn_store"].clone();
        ts["origin_remote"] = json!(true);
        personal_ctx.set_trusted("turn_store", ts);
        for forked in [false, true] {
            let res = route_agent_send_for_store(
                Some(&personal_ctx),
                StoreAgentSendReq {
                    store_arg: None,
                    target_uri: "inproc://worker1",
                    kind: "agent.message",
                    text: "hi",
                    data: &json!({}),
                    is_forked_inproc: forked,
                    extra_peers: None,
                },
            )
            .await
            .unwrap();
            assert_eq!(res, None, "personal primary forked={forked} must keep Ok(None)");
        }

        // Shared primary, rebound single-store forked inproc child, and host-shared entry even when
        // turn_store is absent or claims personal must reject non-agent/human URIs and route
        // agent:// + human:// strictly through the origin Store (never Ok(None)).
        let cases = [
            ("shared-primary", make_ctx("team-a", "shared", Some("shared"), false), false),
            ("forked-shared", make_ctx("team-a", "shared", Some("shared"), true), true),
            ("forked-host-shared-unscoped", make_ctx("team-a", "shared", None, true), true),
            ("scope-shared-on-personal-entry", make_ctx("team-a", "personal", Some("shared"), true), true),
            ("host-shared-spoofed-personal", make_ctx("team-a", "shared", Some("personal"), false), false),
        ];
        for (label, ctx, forked) in &cases {
            for bad_uri in [
                "unix:///tmp/personal.sock",
                "https://user:s3cr3t@example.com/hook",
                "http://127.0.0.1:9999/hook",
                "inproc://personal-worker",
                "ui://main",
            ] {
                let err = route_agent_send_for_store(
                    Some(ctx),
                    StoreAgentSendReq {
                        store_arg: None,
                        target_uri: bad_uri,
                        kind: "agent.message",
                        text: "probe",
                        data: &json!({}),
                        is_forked_inproc: *forked,
                        extra_peers: None,
                    },
                )
                .await
                .expect_err(&format!("{label} must reject {bad_uri}"));
                assert!(err.contains("permission denied"), "{label}: {err}");
                assert!(!err.contains("s3cr3t"), "{label} leaked secret: {err}");
            }
            // Unknown agent (e.g. parent's personal active child) must fail in team-a, not return Ok(None).
            let missing = route_agent_send_for_store(
                Some(ctx),
                StoreAgentSendReq {
                    store_arg: None,
                    target_uri: "agent://personal-only-child",
                    kind: "agent.message",
                    text: "probe",
                    data: &json!({}),
                    is_forked_inproc: *forked,
                    extra_peers: None,
                },
            )
            .await;
            assert!(missing.is_err(), "{label} must not fall through to parent: {missing:?}");

            let before = team_a.head_seq().unwrap();
            let ok_agent = route_agent_send_for_store(
                Some(ctx),
                StoreAgentSendReq {
                    store_arg: None,
                    target_uri: "agent://bob--helper",
                    kind: "agent.message",
                    text: "hello-team",
                    data: &json!({}),
                    is_forked_inproc: *forked,
                    extra_peers: None,
                },
            )
            .await
            .unwrap()
            .expect("shared agent:// must return Some(routed)");
            assert_eq!(ok_agent["store"], "team-a");
            let ok_human = route_agent_send_for_store(
                Some(ctx),
                StoreAgentSendReq {
                    store_arg: None,
                    target_uri: "human://bob",
                    kind: "agent.message",
                    text: "hello-bob",
                    data: &json!({}),
                    is_forked_inproc: *forked,
                    extra_peers: None,
                },
            )
            .await
            .unwrap()
            .expect("shared human:// must return Some(routed)");
            assert_eq!(ok_human["store"], "team-a");
            assert!(team_a.head_seq().unwrap() >= before + 2);
        }

        // Shared turn with no StoreRouter and no AttachedStore fails closed (never Ok(None)).
        let mut no_router = make_ctx("team-a", "shared", Some("shared"), false);
        no_router.extensions.remove::<StoreRouter>();
        let err = route_agent_send_for_store(
            Some(&no_router),
            StoreAgentSendReq {
                store_arg: None,
                target_uri: "inproc://personal-worker",
                kind: "agent.message",
                text: "probe",
                data: &json!({}),
                is_forked_inproc: false,
                extra_peers: None,
            },
        )
        .await
        .expect_err("shared turn without StoreRouter must fail closed");
        assert!(err.contains("permission denied"), "{err}");
    }

    #[test]
    fn open_oop_swarm_without_explicit_target_redacts_uri_passwords() {
        let tmp = tempfile::TempDir::new().unwrap();
        let hello = OopSwarmToolCtx::default();
        let opener = MapOpener {
            by_key: BTreeMap::new(),
            opened: Mutex::new(Vec::new()),
        };

        // Branch 1: StoreAdapter::from_config_with_opener error (invalid alias & opener failure,
        // including a multi-'@' URI password).
        let bad_alias_cfg = StoreConfig {
            attachments: vec![StoreAttachment {
                alias: "postgres://alice:p@ssw0rd@db.example/app".into(),
                path: Some("memory".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err_alias = match open_oop_swarm_store_tools_with_opener(
            &hello,
            &bad_alias_cfg,
            None,
            &opener,
            None,
            None,
        ) {
            Ok(_) => panic!("invalid attachment alias must fail closed"),
            Err(e) => e,
        };
        assert!(!err_alias.contains("p@ssw0rd"), "leaked URI password in {err_alias}");
        assert!(!err_alias.contains("ssw0rd"), "leaked multi-@ suffix in {err_alias}");
        assert!(err_alias.contains("<redacted>") && err_alias.contains("db.example"), "{err_alias}");

        let bad_open_cfg = StoreConfig {
            attachments: vec![StoreAttachment {
                alias: "personal".into(),
                path: Some("postgres://alice:open@secr3t@db.example/app".into()),
                primary: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let err_open = match open_oop_swarm_store_tools_with_opener(
            &hello,
            &bad_open_cfg,
            None,
            &opener,
            None,
            None,
        ) {
            Ok(_) => panic!("missing opener target must fail closed"),
            Err(e) => e,
        };
        assert!(!err_open.contains("open@secr3t"), "leaked URI password in {err_open}");
        assert!(!err_open.contains("secr3t"), "leaked multi-@ suffix in {err_open}");
        assert!(err_open.contains("<redacted>") && err_open.contains("db.example"), "{err_open}");

        // Branch 2: from_config_with_opener returns Ok(None) -> open_store_target loads cfg_path.
        let bad_toml = tmp.path().join("bad_store.toml");
        std::fs::write(
            &bad_toml,
            "[store]\nschema_mode = \"postgres://alice:cfg@s3cret@db.example/app\"\n",
        )
        .unwrap();
        let err_fallback = match open_oop_swarm_store_tools_with_opener(
            &hello,
            &StoreConfig::default(),
            Some(&bad_toml),
            &opener,
            None,
            None,
        ) {
            Ok(_) => panic!("invalid schema_mode in fallback cfg_path must fail closed"),
            Err(e) => e,
        };
        assert!(!err_fallback.contains("cfg@s3cret"), "leaked URI password in {err_fallback}");
        assert!(!err_fallback.contains("s3cret"), "leaked multi-@ suffix in {err_fallback}");
        assert!(err_fallback.contains("<redacted>") && err_fallback.contains("db.example"), "{err_fallback}");
    }

    #[test]
    fn store_promote_maps_forbidden_blob_read_to_not_found() {
        let src_be = Arc::new(ProbeBackend::new());
        let src = Store::from_backend_unhooked(Arc::clone(&src_be) as Arc<dyn StoreBackend>);
        let dst = Store::from_backend_unhooked(Arc::new(MemoryBackend::new()));
        let blob_id = "a".repeat(64);
        src_be
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("msg-blob".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: "human:alice".into(),
                    body: json!({ "body": "see blob", "blob_id": blob_id }),
                }],
            )
            .unwrap();
        let pctx = StorePromoteContext {
            store_host: Some(crate::test_store_host::test_swarm_store_host()),
            direction: PromoteDirection::TeamToPersonal,
            src_alias: "team-a".into(),
            src_store: crate::test_store_host::wrap_test_store(src),
            src_caller: Caller::new("agent:alice--lead"),
            src_read_only: true,
            expected_src_uid: None,
            dst_alias: "personal".into(),
            dst_store: crate::test_store_host::wrap_test_store(dst),
            dst_caller: Caller::new("agent:alice-local"),
            dst_read_only: false,
            expected_dst_uid: None,
            initiating_principal: "human:alice".into(),
            provenance: impromptu_core::state::CommitProvenance::Directive,
            src_read_authorizer: None,
            src_commit_meta: None,
            dst_commit_meta: None,
        };
        let req = StorePromoteReq {
            from_store: "team-a".into(),
            to_store: "personal".into(),
            node_id: "msg-blob".into(),
            include_blobs: vec![blob_id],
            ..Default::default()
        };
        let missing_err = preview_store_promote(&pctx, &req).expect_err("absent blob fails");
        src_be.mode.store(4, Ordering::SeqCst);
        let denied_err = preview_store_promote(&pctx, &req).expect_err("forbidden blob fails");
        assert_eq!(denied_err, missing_err);
    }

    #[test]
    fn register_swarm_direct_domain_tools_is_idempotent_on_same_context() {
        let store = impromptu_store::in_memory_store();
        let router = StoreRouter::new(store, Caller::new("agent:w1"));
        let mut ctx = Context::default();
        register_swarm_domain_tools(&mut ctx, &router);
        register_swarm_domain_tools(&mut ctx, &router);
        for name in ["store_reply", "store_promote", "store_save_to_personal"] {
            let matches = ctx.funcs.iter().filter(|f| f.is_tool() && f.name == name).count();
            assert_eq!(matches, 1, "{name} must dedup on re-registration");
        }
    }
}

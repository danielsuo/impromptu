//! Swarm domain Store-routed agent tools (`node_readiness`, `store_reply`, `store_conversation`,
//! `store_fork`, `store_branch_lineage`, `tags_merge`, `tags_similar`, `node_merge`,
//! `channel_subscribe`, `channel_unsubscribe`, `store_react`, `set_waiting_on`, `store_migrate`).
//!
//! Task tools (`task_create`, `task_update`, `task_list`, `task_get`, `task_review`,
//! `task_propose`, `task_readiness`, `task_rollup`) are owned solely by `plugins/tasks`.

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
use impromptu_store::{store_tool_routed_meta, Caller, CommitError, Store, StoreRouter};
use impromptu_turn::{ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt, JsonSchema};
use serde::Deserialize;
use serde_json::json;

/// Registers the optional, non-tool read-only `pulse.collect.waiting` pull contributor `Func`
/// (zero dependency on any `pulse` crate; keeps `SWARM_DOMAIN_TOOL_NAMES` and `ContractGraph` clean).
pub fn register_waiting_pulse_collector(ctx: &mut Context, tools: &StoreRouter) {
    if ctx.funcs.iter().any(|f| f.name == PULSE_COLLECT_WAITING) {
        return;
    }
    let reg = tools.clone();
    let func = Func::on(PULSE_COLLECT_WAITING, [] as [&str; 0], move |inp: Input, _state| {
        let reg = reg.clone();
        async move {
            let payload = inp.event.payload;
            let store_hint = waiting_pulse_store_hint(&payload)?;
            let store = reg.resolve(store_hint.as_deref())?.store.clone();
            let value =
                tokio::task::spawn_blocking(move || collect_waiting_for_pulse(&store, &payload))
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
        | "store_migrate" => Some(DoorClass::TwoWay),
        _ => None,
    }
}

fn swarm_domain_tool_description(name: &'static str) -> &'static str {
    match name {
        "node_readiness" => "Compute dependency readiness for a Store graph node",
        "store_reply" => {
            "Post a message reply to the Store main channel or a thread (pass waiting_on=[\"human:<id>\"] when asking a human a question, confirmation, or decision; pass waiting_on=[] for non-blocking asks)"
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
        _ => name,
    }
}

fn add_swarm_tool<
    A: serde::de::DeserializeOwned + JsonSchema + Send + 'static,
    T: serde::Serialize + Send + 'static,
>(
    ctx: &mut Context,
    tools: &StoreRouter,
    name: &'static str,
    pick_store: fn(&A) -> Option<&str>,
    op: fn(Store, Caller, A) -> Result<T, String>,
) {
    store_tool_routed_meta(
        ctx,
        tools,
        name,
        swarm_domain_tool_description(name),
        "actor_bridge",
        pick_store,
        op,
    );
}

/// Registers Swarm's 14 higher-level coordination, workflow, conversation/branch, readiness, and dedup tools.
pub fn register_swarm_domain_tools(ctx: &mut Context, tools: &StoreRouter) {
    add_swarm_tool(
        ctx,
        tools,
        "node_readiness",
        |a: &ReadinessArgs| a.store.as_deref(),
        |s, _, a| node_readiness(&s, &a.id),
    );
    {
        let reg = tools.clone();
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
                    let slot = reg.resolve(a.store.as_deref())?.clone();
                    let c = trusted.as_deref().map_or_else(
                        || slot.default_caller.clone(),
                        |t| {
                            impromptu_store::caller_for_store_ctx(
                                t,
                                Some(&slot.alias),
                                t.get("spawn_id").and_then(serde_json::Value::as_str),
                                &slot.default_caller,
                            )
                        },
                    );
                    let is_child = trusted.as_deref().is_some_and(|t| t.contains_key("spawn_id"));
                    if let Some(bid) = sq_ctx_guard
                        .as_ref()
                        .and_then(|g| g.active_branch(&c.principal))
                        .or_else(|| {
                            (!is_child)
                                .then(crate::role_fork::read_only_fork_env_branch)
                                .flatten()
                        })
                    {
                        crate::role_fork::check_side_question_tool_call(
                            &bid,
                            "store_reply",
                            DoorClass::TwoWay,
                            &raw_args,
                        )?;
                    }
                    let s = slot.store;
                    let out = tokio::task::spawn_blocking(move || {
                        reject_store_principal(&c)?;
                        if !waiting_on_explicit {
                            crate::waiting_sync::check_untagged_human_decision_reply(&s, &c, &a)?;
                        }
                        reply_in_store_with_peers(&s, &c, a, ctx_peers.as_deref())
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
        ctx.tool(reply_fn);
    }
    add_swarm_tool(
        ctx,
        tools,
        "store_conversation",
        |a: &ConversationQuery| a.store.as_deref(),
        |s, _, a| query_conversation(&s, a).map_err(String::from),
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_fork",
        |a: &ForkReq| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            fork_conversation(&s, &c, a).map_err(String::from)
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_branch_lineage",
        |a: &BranchLineageQuery| a.store.as_deref(),
        |s, _, a| branch_lineage(&s, &a.branch_id).map_err(String::from),
    );
    add_swarm_tool(
        ctx,
        tools,
        "tags_merge",
        |a: &MergeTagsToolArgs| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            merge_tags(
                &s,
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
            find_similar_tags_and_nodes(&s, a.node_id.as_deref(), a.threshold)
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
                &s,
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
        |s, c, a| channel_subscribe(&s, &c, a).map_err(format_workflow_error),
    );
    add_swarm_tool(
        ctx,
        tools,
        "channel_unsubscribe",
        |a: &ChannelSubReq| a.store.as_deref(),
        |s, c, a| channel_unsubscribe(&s, &c, a).map_err(format_workflow_error),
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_react",
        |a: &ReactReq| a.store.as_deref(),
        |s, c, a| apply_reaction(&s, &c, a).map_err(format_workflow_error),
    );
    add_swarm_tool(
        ctx,
        tools,
        "set_waiting_on",
        |a: &SetWaitingOnReq| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            set_waiting_on(&s, &c, a)
        },
    );
    add_swarm_tool(
        ctx,
        tools,
        "store_migrate",
        |a: &StoreMigrateReq| a.store.as_deref(),
        |s, c, a| {
            reject_store_principal(&c)?;
            migrate_store_graph(&s, &c, a)
        },
    );
    for f in &mut ctx.funcs {
        if f.is_tool() {
            if let Some(door) = swarm_domain_tool_door(&f.name) {
                *f = f.clone().with_door(door);
            }
        }
    }
    register_waiting_pulse_collector(ctx, tools);
}

#[derive(Debug, Clone, Default)]
struct OopSwarmToolCtx {
    config_path: Option<std::path::PathBuf>,
    store_target: Option<String>,
    principal: Option<String>,
}

fn auth_token_bound_caller() -> Result<Option<Caller>, String> {
    let Ok(raw) = std::env::var(impromptu_store::STORE_AUTH_TOKEN_ENV) else {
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

fn open_oop_swarm_store_tools(hello_ctx: &OopSwarmToolCtx) -> Result<StoreRouter, String> {
    use impromptu_core::config::resolve_config_path;
    use impromptu_store::{StoreOpener, StoreTarget, STORE_BACKEND_ENV_TARGET};
    let auth_caller = auth_token_bound_caller()?;
    let cfg_path = resolve_config_path(hello_ctx.config_path.as_deref());
    let cfg = impromptu_store::StoreConfig::load_from_path(cfg_path.as_deref())?;
    let opener = impromptu_store::RpcStoreOpener::from_core_config(cfg.to_core_config())
        .with_config_path(cfg_path.as_deref());
    let explicit_target = hello_ctx.store_target.clone().or_else(|| {
        std::env::var(STORE_BACKEND_ENV_TARGET)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    if let Some(raw_target) = explicit_target {
        let primary_caller = resolve_oop_swarm_caller(
            auth_caller.as_ref(),
            hello_ctx.principal.as_deref(),
            cfg.principal.as_deref(),
        )?;
        let primary_store = if impromptu_store::is_noop_target(&raw_target) {
            impromptu_store::Store::noop()
        } else {
            let parsed = StoreTarget::parse(&raw_target)?;
            opener.open(&parsed)?.with_caller(primary_caller.clone())
        };
        let mut slots = vec![impromptu_store::StoreSlot {
            alias: impromptu_store::DEFAULT_STORE_ALIAS.to_string(),
            store: primary_store,
            default_caller: primary_caller,
            primary: true,
        }];
        for att in cfg.effective_attachments()? {
            if att.primary || att.alias == impromptu_store::DEFAULT_STORE_ALIAS {
                continue;
            }
            if let Some(ref raw) = att.path {
                let sc = resolve_oop_swarm_caller(
                    auth_caller.as_ref(),
                    hello_ctx.principal.as_deref(),
                    att.principal.as_deref(),
                )?;
                let parsed = StoreTarget::parse(raw)
                    .map_err(|e| format!("store attachment '{}' invalid target: {e}", att.alias))?;
                let st = opener.open(&parsed)?.with_caller(sc.clone());
                slots.push(impromptu_store::StoreSlot {
                    alias: att.alias,
                    store: st,
                    default_caller: sc,
                    primary: false,
                });
            }
        }
        return StoreRouter::from_stores(slots);
    }
    match impromptu_store::StoreAdapter::from_config_with_opener(&cfg, &opener)? {
        Some((adapter, _)) => {
            let mut slots = Vec::with_capacity(adapter.stores().len());
            for s in adapter.stores() {
                let sc = resolve_oop_swarm_caller(
                    auth_caller.as_ref(),
                    hello_ctx.principal.as_deref(),
                    s.principal.as_deref(),
                )?;
                slots.push(impromptu_store::StoreSlot {
                    alias: s.alias.clone(),
                    store: s.store.clone().with_caller(sc.clone()),
                    default_caller: sc,
                    primary: s.primary,
                });
            }
            StoreRouter::from_stores(slots)
        }
        None => {
            let caller = resolve_oop_swarm_caller(
                auth_caller.as_ref(),
                hello_ctx.principal.as_deref(),
                cfg.principal.as_deref(),
            )?;
            let db = impromptu_store::resolve_store_db_path(None);
            let st =
                impromptu_store::open_store_target(&db.to_string_lossy(), cfg_path.as_deref())?
                    .with_caller(caller.clone());
            Ok(StoreRouter::new(st, caller))
        }
    }
}

/// Attaches Swarm's 16 domain tools (`tools/list` + lazy `tools/call` over `store/*` RPC) to an
/// OOP [`impromptu_turn::plugin::PluginBuilder`] with zero database access during handshake or
/// `store.commit.*` callbacks, honoring `HelloParams.host.{config_path, store_target, principal}`,
/// `IMP_STORE_TARGET`, and `IMP_STORE_AUTH_TOKEN`'s bound principal.
pub fn attach_oop_swarm_domain_tools(
    mut builder: impromptu_turn::plugin::PluginBuilder,
) -> impromptu_turn::plugin::PluginBuilder {
    use impromptu_core::lock_or_recover;
    use impromptu_turn::plugin::tool_decl_from_func;
    use std::sync::{Arc, Mutex};

    let mut probe = Context::new();
    register_swarm_domain_tools(
        &mut probe,
        &StoreRouter::new(impromptu_store::Store::noop(), Caller::new("agent")),
    );
    for f in probe.funcs.iter().filter(|f| f.is_tool()) {
        builder = builder.tool_decl(tool_decl_from_func(f, None));
    }
    let hello_ctx: Arc<Mutex<OopSwarmToolCtx>> = Arc::new(Mutex::new(OopSwarmToolCtx::default()));
    let cache: Arc<Mutex<Option<StoreRouter>>> = Arc::new(Mutex::new(None));
    let hello_ctx_w = Arc::clone(&hello_ctx);
    let cache_w = Arc::clone(&cache);
    builder = builder.on_hello(move |hello, _reply, _slot| {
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
        Ok(())
    });
    builder.dynamic_tool_resolver(move |name| {
        if !SWARM_DOMAIN_TOOL_NAMES.contains(&name) {
            return None;
        }
        let cached = lock_or_recover(&cache).clone();
        let tools = match cached {
            Some(t) => t,
            None => {
                let snap = lock_or_recover(&hello_ctx).clone();
                match open_oop_swarm_store_tools(&snap) {
                    Ok(built) => {
                        *lock_or_recover(&cache) = Some(built.clone());
                        built
                    }
                    Err(err) => {
                        use impromptu_turn::FuncToolExt;
                        let tool_name = name.to_string();
                        return Some(impromptu_core::Func::tool(
                            serde_json::json!({ "name": tool_name }),
                            move |_| {
                                let err = err.clone();
                                async move { Err(format!("swarm tool store open failed: {err}")) }
                            },
                        ));
                    }
                }
            }
        };
        let mut live = Context::new();
        register_swarm_domain_tools(&mut live, &tools);
        live.funcs.into_iter().find(|h| h.is_tool() && h.name == name)
    })
}

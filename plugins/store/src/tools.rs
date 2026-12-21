//! Multi-store routed agent tools ([`StoreRouter`], [`StoreSlot`], and `store_tool_routed`).

use crate::adapter::{caller_for_store_ctx, DEFAULT_STORE_ALIAS};
use crate::backend::{
    Caller, CommitOp, CommitResult, Handle, NodePutReq, NodeQuery, Precondition, OMITTED_ACTOR,
    STORE_PRINCIPAL,
};
use crate::store::{validate_identifier, Store};
use impromptu_core::{Context, Func, Output};
use impromptu_turn::{ContextToolExt, ContextTurnExt, FuncToolExt, JsonSchema};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

macro_rules! args { ($($n:ident { $($b:tt)* })*) => { $(#[derive(Deserialize, JsonSchema)] #[serde(deny_unknown_fields)] struct $n { $($b)* })* }; }
args! {
    NodePutArgs {
        #[serde(default)] store: Option<String>,
        id: Option<String>,
        #[serde(default)] tags: Vec<String>,
        body: Value,
        expected_version: Option<u64>,
    }
    NodeGetArgs { #[serde(default)] store: Option<String>, id: String }
    NodeQueryArgs {
        #[serde(default)] store: Option<String>,
        owner: Option<String>,
        #[serde(default)] tags: Vec<String>,
        #[serde(default)] any_tags: Vec<String>,
        #[serde(default)] exclude_tags: Vec<String>,
        limit: Option<usize>,
    }
    NodeDeleteArgs { #[serde(default)] store: Option<String>, id: String, expected_version: Option<u64> }
    NodeTagsArgs {
        #[serde(default)] store: Option<String>,
        id: String,
        tags: Vec<String>,
        #[serde(default)] expected_version: Option<u64>,
    }
    TagsListArgs {
        #[serde(default)] store: Option<String>,
        #[serde(default)] prefix: Option<String>,
        #[serde(default)] limit: Option<usize>,
    }
    EdgeArgs {
        #[serde(default)] store: Option<String>,
        src: String,
        dst: String,
        #[serde(default)] kind: Option<String>,
    }
    EdgeListArgs {
        #[serde(default)] store: Option<String>,
        src: Option<String>,
        dst: Option<String>,
        #[serde(default)] kind: Option<String>,
    }
    EventEmitArgs { #[serde(default)] store: Option<String>, kind: String, target: String, payload: Option<Value> }
    EventsSinceArgs { #[serde(default)] store: Option<String>, #[serde(default)] since_seq: u64, limit: Option<usize> }
    CommitArgs { #[serde(default)] store: Option<String>, #[serde(default)] preconditions: Vec<Value>, ops: Vec<Value> }
}

fn reject_store_principal(c: &Caller) -> Result<(), String> {
    if c.principal.trim() == STORE_PRINCIPAL {
        Err("permission denied: StoreRouter cannot act as reserved 'store' principal".into())
    } else {
        Ok(())
    }
}

#[derive(Clone)]
pub struct StoreSlot {
    pub alias: String,
    pub store: Store,
    pub default_caller: Caller,
    pub primary: bool,
}

#[derive(Clone)]
pub struct StoreRouter {
    primary_alias: String,
    stores: BTreeMap<String, StoreSlot>,
}

impl StoreRouter {
    pub fn new(store: Store, default_caller: Caller) -> Self {
        let alias = DEFAULT_STORE_ALIAS.to_string();
        let mut stores = BTreeMap::new();
        stores.insert(
            alias.clone(),
            StoreSlot { alias: alias.clone(), store, default_caller, primary: true },
        );
        Self { primary_alias: alias, stores }
    }
    pub fn from_stores(slots: Vec<StoreSlot>) -> Result<Self, String> {
        if slots.is_empty() {
            return Err("StoreRouter requires at least one store".into());
        }
        let mut stores = BTreeMap::new();
        let mut primary_alias: Option<String> = None;
        for mut slot in slots {
            slot.alias =
                validate_identifier("store alias", &slot.alias).map_err(|e| e.to_string())?;
            if stores.contains_key(&slot.alias) {
                return Err(format!("duplicate store alias '{}'", slot.alias));
            }
            if slot.primary {
                if primary_alias.is_some() {
                    return Err("at most one primary store is allowed".into());
                }
                primary_alias = Some(slot.alias.clone());
            }
            stores.insert(slot.alias.clone(), slot);
        }
        let primary = match primary_alias {
            Some(p) => p,
            None => {
                let first = stores.keys().next().cloned().unwrap();
                if let Some(s) = stores.get_mut(&first) {
                    s.primary = true;
                }
                first
            }
        };
        Ok(Self { primary_alias: primary, stores })
    }
    pub fn with_store(
        mut self,
        alias: impl Into<String>,
        store: Store,
        default_caller: Caller,
    ) -> Result<Self, String> {
        let alias = validate_identifier("store alias", &alias.into()).map_err(|e| e.to_string())?;
        if self.stores.contains_key(&alias) {
            return Err(format!("duplicate store alias '{alias}'"));
        }
        self.stores
            .insert(alias.clone(), StoreSlot { alias, store, default_caller, primary: false });
        Ok(self)
    }
    pub fn resolve(&self, store_arg: Option<&str>) -> Result<&StoreSlot, String> {
        let Some(raw) = store_arg else {
            return self
                .stores
                .get(&self.primary_alias)
                .ok_or_else(|| "no primary store configured".into());
        };
        let t = raw.trim();
        if t.is_empty() {
            return Err("store alias must not be empty".into());
        }
        let alias = t.strip_prefix("store:").unwrap_or(t);
        self.stores.get(alias).ok_or_else(|| format!("unknown store '{alias}'"))
    }
    pub fn slots(&self) -> Vec<&StoreSlot> {
        self.stores.values().collect()
    }
}

impl From<Store> for StoreRouter {
    fn from(s: Store) -> Self {
        Self::new(s, Caller::default())
    }
}

fn store_tool_description(name: &'static str) -> &'static str {
    match name {
        "event_emit" => "Append a typed event to the Store event log",
        "events_since" => "Read Store events emitted after a given sequence number",
        "node_put" => "Create or update a graph node (with normalized tags and JSON body) in the Store",
        "node_get" => "Fetch a single graph node by ID from the Store",
        "node_delete" => "Delete a graph node by ID from the Store",
        "node_query" => "Query graph nodes in the Store by tags (all/any/exclude) or owner",
        "node_tag" => "Atomically add normalized tags to an existing Store node",
        "node_untag" => "Atomically remove tags from an existing Store node",
        "tags_list" => "List active tags and node counts in the Store",
        "tags_apply" => "Add or remove canonical normalized tags on a Store node",
        "tags_query" => "Query tags and tagged node IDs using AND/OR/exclude/prefix filters",
        "edge_put" => "Create or update a directed edge between two Store graph nodes",
        "edge_delete" => "Remove a directed edge between two Store graph nodes",
        "edge_list" => "List incoming or outgoing edges for a Store graph node",
        "commit" => "Atomically evaluate preconditions and apply Store writes (nodes, edges, tables, events)",
        _ => name,
    }
}

async fn execute_routed<A, T>(
    reg: &StoreRouter,
    name: &str,
    a: A,
    pick_store: fn(&A) -> Option<&str>,
    trusted: Option<&std::collections::BTreeMap<String, Value>>,
    op: fn(Store, Caller, A) -> Result<T, String>,
) -> Result<Output, String>
where
    A: Send + 'static,
    T: Serialize + Send + 'static,
{
    let sel = pick_store(&a).map(str::to_string);
    let slot = reg.resolve(sel.as_deref())?.clone();
    let c = trusted.map_or_else(
        || slot.default_caller.clone(),
        |t| {
            caller_for_store_ctx(
                t,
                Some(&slot.alias),
                t.get("spawn_id").and_then(Value::as_str),
                &slot.default_caller,
            )
        },
    );
    let s = slot.store;
    let name = name.to_string();
    let v = tokio::task::spawn_blocking(move || op(s, c, a))
        .await
        .map_err(|e| format!("{name}: {e}"))??;
    serde_json::to_string(&v).map(Output::text).map_err(|e| e.to_string())
}

pub fn store_tool_routed<
    A: serde::de::DeserializeOwned + JsonSchema + Send + 'static,
    T: Serialize + Send + 'static,
>(
    ctx: &mut Context,
    tools: &StoreRouter,
    name: &'static str,
    pick_store: fn(&A) -> Option<&str>,
    op: fn(Store, Caller, A) -> Result<T, String>,
) {
    store_tool_routed_meta(ctx, tools, name, store_tool_description(name), "store_client", pick_store, op);
}

pub fn store_tool_routed_meta<
    A: serde::de::DeserializeOwned + JsonSchema + Send + 'static,
    T: Serialize + Send + 'static,
>(
    ctx: &mut Context,
    tools: &StoreRouter,
    name: &'static str,
    description: &'static str,
    plugin_group: &'static str,
    pick_store: fn(&A) -> Option<&str>,
    op: fn(Store, Caller, A) -> Result<T, String>,
) {
    let reg = tools.clone();
    let mut func = Func::tool_typed(name, description, move |a: A, inp| {
        let reg = reg.clone();
        let trusted = inp.ctx().map(|c| c.trusted().clone());
        async move { execute_routed(&reg, name, a, pick_store, trusted.as_deref(), op).await }
    });
    if let Some(meta) = func.meta.as_object_mut() {
        meta.insert("plugin".to_string(), json!(plugin_group));
    }
    ctx.tool(func);
}

fn claim(s: &mut String, caller: &str, field: &str) -> Result<(), String> {
    if s == OMITTED_ACTOR || s.trim() == caller {
        *s = caller.into();
        Ok(())
    } else {
        Err(format!("identity mismatch: '{field}'='{s}' != '{caller}'"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ApplyTagsToolArgs {
    pub store: Option<String>,
    pub node_id: String,
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub expected_version: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct QueryTagsToolArgs {
    pub store: Option<String>,
    pub tags: Vec<String>,
    pub exclude_tags: Vec<String>,
    #[serde(default = "default_match_all")]
    pub match_all: bool,
    pub node_id: Option<String>,
    pub prefix: Option<String>,
    pub limit: Option<usize>,
}

fn default_match_all() -> bool {
    true
}

impl Default for QueryTagsToolArgs {
    fn default() -> Self {
        Self {
            store: None,
            tags: Vec::new(),
            exclude_tags: Vec::new(),
            match_all: true,
            node_id: None,
            prefix: None,
            limit: None,
        }
    }
}

fn run_commit(s: Store, c: Caller, a: CommitArgs) -> Result<CommitResult, String> {
    reject_store_principal(&c)?;
    let caller = &*c.principal;
    let pre = a
        .preconditions
        .into_iter()
        .map(|v| {
            serde_json::from_value::<Precondition>(v)
                .map_err(|e| format!("invalid precondition: {e}"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let ops = a
        .ops
        .into_iter()
        .map(|v| {
            let mut op: CommitOp =
                serde_json::from_value(v).map_err(|e| format!("invalid commit op: {e}"))?;
            match &mut op {
                CommitOp::PutNode { owner, .. } => claim(owner, caller, "owner")?,
                CommitOp::PatchNode { actor, .. }
                | CommitOp::DeleteNode { actor, .. }
                | CommitOp::AddTags { actor, .. }
                | CommitOp::RemoveTags { actor, .. }
                | CommitOp::PutEdge { actor, .. }
                | CommitOp::DeleteEdge { actor, .. }
                | CommitOp::EmitEvent { actor, .. }
                | CommitOp::TablePut { actor, .. }
                | CommitOp::TablePatch { actor, .. }
                | CommitOp::TableDelete { actor, .. } => claim(actor, caller, "actor")?,
            }
            Ok(op)
        })
        .collect::<Result<Vec<_>, String>>()?;
    s.commit_as(&c, &pre, &ops).map_err(|e| e.to_string())
}

impl StoreRouter {
    pub fn register(self, ctx: &mut Context) {
        let mut hint = String::from("Shared Store: `nodes` (`tags`, `body`, `expected_version` CAS), `edges` (directed typed links), typed ORM tables, and atomic `commit` / `events`. Caller identity is enforced by runtime context.");
        if self.stores.len() > 1 {
            let names: Vec<String> = self
                .stores
                .values()
                .map(|s| if s.primary { format!("{} (primary)", s.alias) } else { s.alias.clone() })
                .collect();
            hint.push_str(&format!(
                " Attached stores: {} (pass optional `store` arg to route).",
                names.join(", ")
            ));
        }
        let mut sys = ctx.system_prompt();
        impromptu_core::config::append_system_prompt(&mut sys, hint);
        ctx.set_system_prompt(sys);
        store_tool_routed(
            ctx,
            &self,
            "event_emit",
            |a: &EventEmitArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                s.emit_event(&c, &a.kind, &a.target, a.payload)
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "events_since",
            |a: &EventsSinceArgs| a.store.as_deref(),
            |s, _, a| s.events_since(a.since_seq, a.limit),
        );
        store_tool_routed(
            ctx,
            &self,
            "node_put",
            |a: &NodePutArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                s.node_put(
                    &c,
                    NodePutReq {
                        id: a.id,
                        tags: a.tags,
                        body: a.body,
                        expected_version: a.expected_version,
                    },
                )
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "node_get",
            |a: &NodeGetArgs| a.store.as_deref(),
            |s, _, a| s.node_get(&a.id),
        );
        store_tool_routed(
            ctx,
            &self,
            "node_query",
            |a: &NodeQueryArgs| a.store.as_deref(),
            |s, _, a| {
                s.node_query(NodeQuery {
                    owner: a.owner,
                    tags: a.tags,
                    any_tags: a.any_tags,
                    exclude_tags: a.exclude_tags,
                    limit: a.limit,
                })
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "node_tag",
            |a: &NodeTagsArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                s.node_add_tags(&c, &a.id, a.tags, a.expected_version)
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "node_untag",
            |a: &NodeTagsArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                s.node_remove_tags(&c, &a.id, a.tags, a.expected_version)
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "tags_list",
            |a: &TagsListArgs| a.store.as_deref(),
            |s, _, a| {
                let mut out = s.tag_counts(a.prefix.as_deref())?;
                if let Some(lim) = a.limit {
                    out.truncate(lim);
                }
                Ok(out)
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "node_delete",
            |a: &NodeDeleteArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                Ok(json!({ "deleted": s.node_delete(&c, &a.id, a.expected_version)?, "id": a.id }))
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "edge_put",
            |a: &EdgeArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                match a.kind.as_deref() {
                    Some(k) => s.edge_put_kind(&c, &a.src, &Handle::parse(&a.dst)?, k),
                    None => s.edge_put(&c, &a.src, &Handle::parse(&a.dst)?),
                }
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "edge_delete",
            |a: &EdgeArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                let h = Handle::parse(&a.dst)?;
                let deleted = match a.kind.as_deref() {
                    Some(k) => s.edge_delete_kind(&c, &a.src, &h, k)?,
                    None => s.edge_delete(&c, &a.src, &h)?,
                };
                Ok(json!({
                    "deleted": deleted,
                    "src": a.src,
                    "dst": h.as_str(),
                    "kind": a.kind.as_deref().unwrap_or(""),
                }))
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "edge_list",
            |a: &EdgeListArgs| a.store.as_deref(),
            |s, _, a| s.edge_list_kind(a.src.as_deref(), a.dst.as_deref(), a.kind.as_deref()),
        );
        store_tool_routed(ctx, &self, "commit", |a: &CommitArgs| a.store.as_deref(), run_commit);
        store_tool_routed(
            ctx,
            &self,
            "tags_apply",
            |a: &ApplyTagsToolArgs| a.store.as_deref(),
            |s, c, a| {
                reject_store_principal(&c)?;
                crate::tags::apply_tags(
                    &s,
                    &c,
                    crate::tags::ApplyTagsReq {
                        node_id: a.node_id,
                        add: a.add,
                        remove: a.remove,
                        expected_version: a.expected_version,
                    },
                )
                .map_err(|e| e.to_string())
            },
        );
        store_tool_routed(
            ctx,
            &self,
            "tags_query",
            |a: &QueryTagsToolArgs| a.store.as_deref(),
            |s, _, a| {
                crate::tags::query_tags(
                    &s,
                    crate::tags::QueryTagsReq {
                        tags: a.tags,
                        exclude_tags: a.exclude_tags,
                        match_all: a.match_all,
                        node_id: a.node_id,
                        prefix: a.prefix,
                        limit: a.limit,
                    },
                )
                .map_err(|e| e.to_string())
            },
        );
        for f in &mut ctx.funcs {
            if f.is_tool() {
                if let Some(door) = Self::tool_door(&f.name) {
                    *f = f.clone().with_door(door);
                }
            }
        }
    }

    /// Returns the [`DoorClass`] for a [`StoreRouter`] function by name, or `None` if unknown.
    pub fn tool_door(name: &str) -> Option<impromptu_turn::DoorClass> {
        match name {
            "events_since" | "node_get" | "node_query" | "tags_list" | "tags_query"
            | "edge_list" => Some(impromptu_turn::DoorClass::Read),
            "node_delete" | "edge_delete" => Some(impromptu_turn::DoorClass::OneWay),
            "event_emit" | "node_put" | "node_tag" | "node_untag" | "tags_apply" | "edge_put"
            | "commit" => Some(impromptu_turn::DoorClass::TwoWay),
            _ => None,
        }
    }

    /// Returns cached [`ToolDecl`] descriptors for all [`StoreRouter`] functions
    /// (`tools/list` / `HelloReply`).
    pub fn tool_decls() -> Vec<impromptu_core::plugin::ToolDecl> {
        static DECLS: std::sync::OnceLock<Vec<impromptu_core::plugin::ToolDecl>> =
            std::sync::OnceLock::new();
        DECLS
            .get_or_init(|| {
                let dummy = StoreRouter::new(Store::noop(), Caller::default());
                let mut ctx = Context::default();
                dummy.register(&mut ctx);
                ctx.funcs
                    .iter()
                    .filter(|f| f.is_tool())
                    .map(|f| impromptu_turn::plugin::tool_decl_from_func(f, None))
                    .collect()
            })
            .clone()
    }

    /// Invokes one [`StoreRouter`] function directly by name without constructing a `Context` or
    /// generating `schemars` schemas; returns `None` when `name` is not a store tool.
    pub async fn invoke_tool(
        self,
        name: &str,
        args: Value,
        _turn: u64,
    ) -> Option<Result<Output, String>> {
        async fn run<A, T>(
            tools: &StoreRouter,
            name: &'static str,
            args: Value,
            pick_store: fn(&A) -> Option<&str>,
            op: fn(Store, Caller, A) -> Result<T, String>,
        ) -> Result<Output, String>
        where
            A: serde::de::DeserializeOwned + Send + 'static,
            T: Serialize + Send + 'static,
        {
            let parsed: A = serde_json::from_value(args)
                .map_err(|e| format!("invalid arguments for '{name}': {e}"))?;
            execute_routed(tools, name, parsed, pick_store, None, op).await
        }

        Some(match name {
            "event_emit" => {
                run::<EventEmitArgs, _>(&self, "event_emit", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                    s.emit_event(&c, &a.kind, &a.target, a.payload)
                })
                .await
            }
            "events_since" => {
                run::<EventsSinceArgs, _>(&self, "events_since", args, |a| a.store.as_deref(), |s, _, a| {
                    s.events_since(a.since_seq, a.limit)
                })
                .await
            }
            "node_put" => {
                run::<NodePutArgs, _>(&self, "node_put", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                    s.node_put(
                        &c,
                        NodePutReq {
                            id: a.id,
                            tags: a.tags,
                            body: a.body,
                            expected_version: a.expected_version,
                        },
                    )
                })
                .await
            }
            "node_get" => {
                run::<NodeGetArgs, _>(&self, "node_get", args, |a| a.store.as_deref(), |s, _, a| {
                    s.node_get(&a.id)
                })
                .await
            }
            "node_query" => {
                run::<NodeQueryArgs, _>(&self, "node_query", args, |a| a.store.as_deref(), |s, _, a| {
                    s.node_query(NodeQuery {
                        owner: a.owner,
                        tags: a.tags,
                        any_tags: a.any_tags,
                        exclude_tags: a.exclude_tags,
                        limit: a.limit,
                    })
                })
                .await
            }
            "node_tag" => {
                run::<NodeTagsArgs, _>(&self, "node_tag", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                    s.node_add_tags(&c, &a.id, a.tags, a.expected_version)
                })
                .await
            }
            "node_untag" => {
                run::<NodeTagsArgs, _>(
                    &self,
                    "node_untag",
                    args,
                    |a| a.store.as_deref(),
                    |s, c, a| {
                        reject_store_principal(&c)?;
                        s.node_remove_tags(&c, &a.id, a.tags, a.expected_version)
                    },
                )
                .await
            }
            "tags_list" => {
                run::<TagsListArgs, _>(&self, "tags_list", args, |a| a.store.as_deref(), |s, _, a| {
                                    let mut out = s.tag_counts(a.prefix.as_deref())?;
                if let Some(lim) = a.limit {
                    out.truncate(lim);
                }
                Ok(out)
                })
                .await
            }
            "node_delete" => {
                run::<NodeDeleteArgs, _>(&self, "node_delete", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                    Ok(json!({ "deleted": s.node_delete(&c, &a.id, a.expected_version)?, "id": a.id }))
                })
                .await
            }
            "edge_put" => {
                run::<EdgeArgs, _>(&self, "edge_put", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                match a.kind.as_deref() {
                        Some(k) => s.edge_put_kind(&c, &a.src, &Handle::parse(&a.dst)?, k),
                        None => s.edge_put(&c, &a.src, &Handle::parse(&a.dst)?),
                    }
                })
                .await
            }
            "edge_delete" => {
                run::<EdgeArgs, _>(&self, "edge_delete", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                let h = Handle::parse(&a.dst)?;
                    let deleted = match a.kind.as_deref() {
                        Some(k) => s.edge_delete_kind(&c, &a.src, &h, k)?,
                        None => s.edge_delete(&c, &a.src, &h)?,
                    };
                    Ok(json!({
                        "deleted": deleted,
                        "src": a.src,
                        "dst": h.as_str(),
                        "kind": a.kind.as_deref().unwrap_or(""),
                    }))
                })
                .await
            }
            "edge_list" => {
                run::<EdgeListArgs, _>(&self, "edge_list", args, |a| a.store.as_deref(), |s, _, a| {
                    s.edge_list_kind(a.src.as_deref(), a.dst.as_deref(), a.kind.as_deref())
                })
                .await
            }
            "commit" => {
                run::<CommitArgs, _>(&self, "commit", args, |a| a.store.as_deref(), run_commit)
                    .await
            }
            "tags_apply" => {
                run::<ApplyTagsToolArgs, _>(&self, "tags_apply", args, |a| a.store.as_deref(), |s, c, a| {
                    reject_store_principal(&c)?;
                    crate::tags::apply_tags(
                        &s,
                        &c,
                        crate::tags::ApplyTagsReq {
                            node_id: a.node_id,
                            add: a.add,
                            remove: a.remove,
                            expected_version: a.expected_version,
                        },
                    )
                    .map_err(|e| e.to_string())
                })
                .await
            }
            "tags_query" => {
                run::<QueryTagsToolArgs, _>(&self, "tags_query", args, |a| a.store.as_deref(), |s, _, a| {
                    crate::tags::query_tags(
                        &s,
                        crate::tags::QueryTagsReq {
                            tags: a.tags,
                            exclude_tags: a.exclude_tags,
                            match_all: a.match_all,
                            node_id: a.node_id,
                            prefix: a.prefix,
                            limit: a.limit,
                        },
                    )
                    .map_err(|e| e.to_string())
                })
                .await
            }
            _ => return None,
        })
    }
}

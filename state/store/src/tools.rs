//! Multi-store routed agent tools ([`StoreRouter`], [`StoreSlot`], and `store_tool_routed`).

use crate::adapter::{
    caller_for_store_ctx, is_memory_target, parse_store_uri_scheme, redact_store_uri,
    redact_uri_passwords_in_text, resolve_configured_store_target,
    trusted_store_is_read_only, verify_pinned_store_uid, AttachedStore, StoreAccessMode,
    StoreAttachment, StoreBackendKind, StoreConfig, DEFAULT_STORE_ALIAS,
};
use crate::backend::{
    is_valid_store_uid, opt_trimmed, Caller, CommitOp, CommitResult, Handle,
    NodePutReq, NodeQuery, Precondition, OMITTED_ACTOR, STORE_PRINCIPAL,
};
use crate::daemon::is_noop_target;
use crate::policy::{STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV};
use crate::rpc::StoreOpenParams;
use crate::rpc_backend::{
    wrap_rpc_store, RpcStoreBackend, RpcStoreOpener, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
use crate::store::{validate_identifier, Store, StoreTarget};
use impromptu_core::tool::{tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt};
use impromptu_core::{lock_or_recover, Context, Func, Input, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

pub use impromptu_core::state::{
    check_turn_store_access, normalize_store_arg, parse_trusted_store_entry,
    parse_trusted_stores_map, trusted_entry_opt_str, trusted_stores_primary_alias,
    turn_store_scope_from_trusted, PluginStoreHost, PrimaryStoreConfigMeta, ResolvedTurnChoice,
    ResolvedTurnStore, StoreAccessKind, StoreAttachmentModes, TrustedStoreEntry, TurnRouteRequest,
    TurnStoreResolver, TurnStoreScope,
};

/// Registration metadata for a Store-routed tool carrying an explicit [`StoreAccessKind`].
#[derive(Debug, Clone, Copy)]
pub struct RoutedToolMeta {
    pub name: &'static str,
    pub description: &'static str,
    pub plugin_group: &'static str,
    pub access: StoreAccessKind,
}

/// Classifies a built-in [`StoreRouter`] tool name as [`StoreAccessKind::Read`] or
/// [`StoreAccessKind::Write`], defaulting fail-closed to [`StoreAccessKind::Write`] for unknown
/// or external plugin tool names (callers register external read tools via
/// [`store_tool_routed_with_access`]).
pub fn store_tool_access_kind(name: &str) -> StoreAccessKind {
    StoreRouter::tool_door(name).map_or(StoreAccessKind::Write, StoreAccessKind::from_door)
}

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
    modes: BTreeMap<String, StoreAccessMode>,
    invoke_trusted: Option<BTreeMap<String, Value>>,
}

impl StoreRouter {
    pub fn new(store: Store, default_caller: Caller) -> Self {
        let alias = DEFAULT_STORE_ALIAS.to_string();
        let mut stores = BTreeMap::new();
        stores.insert(
            alias.clone(),
            StoreSlot { alias: alias.clone(), store, default_caller, primary: true },
        );
        Self { primary_alias: alias, stores, modes: BTreeMap::new(), invoke_trusted: None }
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
        Ok(Self { primary_alias: primary, stores, modes: BTreeMap::new(), invoke_trusted: None })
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
    pub fn with_mode(mut self, alias: impl Into<String>, mode: StoreAccessMode) -> Self {
        self.modes.insert(alias.into(), mode);
        self
    }
    pub fn with_modes(mut self, modes: BTreeMap<String, StoreAccessMode>) -> Self {
        self.modes.extend(modes);
        self
    }
    pub fn mode_for(&self, alias: &str) -> StoreAccessMode {
        self.modes.get(alias).copied().unwrap_or(StoreAccessMode::Rw)
    }
    pub fn resolve(&self, store_arg: Option<&str>) -> Result<&StoreSlot, String> {
        let Some(raw) = store_arg else {
            return self
                .stores
                .get(&self.primary_alias)
                .ok_or_else(|| "no primary store configured".into());
        };
        let alias = normalize_store_arg(raw)?;
        self.stores.get(alias).ok_or_else(|| format!("unknown store '{alias}'"))
    }
    /// Resolves the target [`StoreSlot`] for a turn-scoped tool call, routing `store_arg = None`
    /// to `turn_store.origin_alias` (falling back to `primary_alias` only when `turn_store` is
    /// absent), enforcing `allowed_read` / `allowed_write` fail-closed, and rejecting writes to
    /// [`StoreAccessMode::Ro`] attachments.
    pub fn resolve_for_turn(
        &self,
        store_arg: Option<&str>,
        trusted: Option<&BTreeMap<String, Value>>,
        access: StoreAccessKind,
    ) -> Result<&StoreSlot, String> {
        let scope = match trusted {
            Some(t) => turn_store_scope_from_trusted(t)?,
            None => None,
        };
        if let Some(ref sc) = scope {
            if !self.stores.contains_key(&sc.origin_alias) {
                return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
            }
        }
        let target_alias: &str = match store_arg {
            Some(raw) => normalize_store_arg(raw)?,
            None => match scope.as_ref() {
                Some(sc) => sc.origin_alias.as_str(),
                None => self.primary_alias.as_str(),
            },
        };
        let slot = self
            .stores
            .get(target_alias)
            .ok_or_else(|| format!("permission denied: unknown store '{target_alias}'"))?;
        check_turn_store_access(
            &slot.alias,
            scope.as_ref(),
            trusted,
            self.mode_for(&slot.alias).is_read_only(),
            access,
        )?;
        Ok(slot)
    }
    pub fn slots(&self) -> Vec<&StoreSlot> {
        self.stores.values().collect()
    }
}

impl TurnStoreResolver for StoreRouter {
    fn resolve_turn_store(
        &self,
        store_arg: Option<&str>,
        trusted: Option<&BTreeMap<String, Value>>,
        access: StoreAccessKind,
    ) -> Result<ResolvedTurnStore, String> {
        let slot = self.resolve_for_turn(store_arg, trusted, access)?;
        Ok(ResolvedTurnStore {
            alias: slot.alias.clone(),
            backend: slot.store.as_hooked_backend(),
            default_caller: slot.default_caller.clone(),
            primary: slot.primary,
        })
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
    (name, access): (&str, StoreAccessKind),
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
    let slot = reg.resolve_for_turn(sel.as_deref(), trusted, access)?.clone();
    let c = match trusted {
        None => slot.default_caller.clone(),
        Some(t) => {
            validate_trusted_caller_fields(t, Some(&slot.alias))?;
            caller_for_store_ctx(
                t,
                Some(&slot.alias),
                t.get("spawn_id").and_then(Value::as_str),
                &slot.default_caller,
            )
        }
    };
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
    store_tool_routed_with_access(
        ctx,
        tools,
        RoutedToolMeta {
            name,
            description,
            plugin_group,
            access: store_tool_access_kind(name),
        },
        pick_store,
        op,
    );
}

/// Registers a Store-routed tool with an explicit [`StoreAccessKind`] so external plugins keep
/// their own read/write classification without leaking domain tool names into `impromptu_store`.
pub fn store_tool_routed_with_access<
    A: serde::de::DeserializeOwned + JsonSchema + Send + 'static,
    T: Serialize + Send + 'static,
>(
    ctx: &mut Context,
    tools: &StoreRouter,
    meta: RoutedToolMeta,
    pick_store: fn(&A) -> Option<&str>,
    op: fn(Store, Caller, A) -> Result<T, String>,
) {
    let reg = tools.clone();
    let mut func = Func::tool_typed(meta.name, meta.description, move |a: A, inp| {
        let reg = reg.clone();
        let trusted = inp.ctx().map(|c| c.trusted().clone());
        async move {
            execute_routed(&reg, (meta.name, meta.access), a, pick_store, trusted.as_deref(), op)
                .await
        }
    });
    if let Some(fmeta) = func.meta.as_object_mut() {
        fmeta.insert("plugin".to_string(), json!(meta.plugin_group));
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

/// Refuses agent-facing writes to records of what the system itself observed.
fn reject_system_record(id: &str) -> Result<(), String> {
    if impromptu_core::state::is_system_record_state_id(id) {
        return Err(format!("permission denied: '{}' is written only by the system", id.trim()));
    }
    Ok(())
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
            match &op {
                CommitOp::PutNode { id: Some(id), .. }
                | CommitOp::PatchNode { id, .. }
                | CommitOp::DeleteNode { id, .. }
                | CommitOp::AddTags { id, .. }
                | CommitOp::RemoveTags { id, .. } => reject_system_record(id)?,
                _ => {}
            }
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
    /// Returns the concise Shared Store prompt hint for LLM hosts that wish to include it.
    pub fn system_prompt_hint(&self) -> String {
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
        hint
    }

    pub fn register(self, ctx: &mut Context) {
        ctx.extensions.insert(self.clone());
        if !ctx.extensions.contains::<Arc<dyn PluginStoreHost>>() {
            let host: Arc<dyn PluginStoreHost> = Arc::new(DefaultPluginStoreHost);
            ctx.extensions.insert(host);
        }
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
    pub fn tool_door(name: &str) -> Option<DoorClass> {
        match name {
            "events_since" | "node_get" | "node_query" | "tags_list" | "tags_query"
            | "edge_list" => Some(DoorClass::Read),
            "node_delete" | "edge_delete" => Some(DoorClass::OneWay),
            "event_emit" | "node_put" | "node_tag" | "node_untag" | "tags_apply" | "edge_put"
            | "commit" => Some(DoorClass::TwoWay),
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
                    .map(|f| tool_decl_from_func(f, None))
                    .collect()
            })
            .clone()
    }

    /// Invokes one [`StoreRouter`] function directly by name with host-supplied `trusted` metadata
    /// (enforcing [`TurnStoreScope`], `mode = "ro"`, and per-alias caller resolution) through the
    /// single [`Self::invoke_tool`] dispatch table; returns `None` when `name` is not a store tool.
    pub async fn invoke_tool_with_trusted(
        mut self,
        name: &str,
        args: Value,
        turn: u64,
        trusted: Option<&BTreeMap<String, Value>>,
    ) -> Option<Result<Output, String>> {
        self.invoke_trusted = trusted.cloned();
        self.invoke_tool(name, args, turn).await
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
            let parsed: A = serde_json::from_value(args).map_err(|e| {
                format!("invalid arguments for '{name}': {}", redact_uri_passwords_in_text(&e.to_string()))
            })?;
            execute_routed(
                tools,
                (name, store_tool_access_kind(name)),
                parsed,
                pick_store,
                tools.invoke_trusted.as_ref(),
                op,
            )
            .await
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
                    reject_system_record(a.id.as_deref().unwrap_or(""))?;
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
                    reject_system_record(&a.id)?;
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
                    reject_system_record(&a.id)?;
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
                    reject_system_record(&a.id)?;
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
                    reject_system_record(&a.node_id)?;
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

/// Host routing inputs for [`resolve_turn_store`], [`open_alias_store`], and
/// [`open_alias_store_async`].
#[derive(Clone)]
pub struct TurnRouteOpts<'a> {
    pub label: &'a str,
    pub cfg_path: Option<&'a Path>,
    pub primary_target: Option<&'a StoreTarget>,
    pub primary_socket: Option<&'a Path>,
    pub cfg_store_id: Option<&'a str>,
    pub preconfigured: bool,
    pub fallback_caller: &'a Caller,
    pub has_ambient_auth: bool,
}

/// Routing outcome returned by [`resolve_turn_store`].
#[derive(Clone)]
pub enum TurnStoreChoice {
    Primary {
        alias: String,
        caller: Caller,
        pinned_uid: Option<String>,
        role: Option<String>,
        write_deny: Option<String>,
    },
    HostDirect { raw: String, caller: Caller },
    Opened {
        store: Arc<Store>,
        caller: Caller,
        is_primary: bool,
        role: Option<String>,
        write_deny: Option<String>,
    },
}

/// Parameters describing one Store attachment alias to open via [`open_alias_store`].
#[derive(Clone)]
pub struct AliasOpenSpec<'a> {
    pub alias: &'a str,
    pub raw_target: &'a str,
    pub socket: Option<&'a Path>,
    pub auth_token: Option<String>,
    pub scope_param: Option<String>,
    pub pinned_uid: Option<&'a str>,
    pub is_primary: bool,
    pub open_ro: bool,
    pub strict_env_socket: bool,
}

impl fmt::Debug for AliasOpenSpec<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AliasOpenSpec")
            .field("alias", &self.alias)
            .field("raw_target", &redact_store_uri(self.raw_target))
            .field("socket", &self.socket)
            .field("has_auth_token", &self.auth_token.is_some())
            .field("scope_param", &self.scope_param)
            .field("pinned_uid", &self.pinned_uid.map(redact_uri_passwords_in_text))
            .field("is_primary", &self.is_primary)
            .field("open_ro", &self.open_ro)
            .field("strict_env_socket", &self.strict_env_socket)
            .finish()
    }
}

pub use impromptu_core::state::{
    is_direct_store_target_syntax, resolve_alias_caller, socket_backend_matches,
    store_targets_match_with, validate_trusted_caller_fields,
};

fn target_to_string(target: &StoreTarget) -> String {
    match target {
        StoreTarget::Sqlite(p) => p.to_string_lossy().into_owned(),
        StoreTarget::Memory => "memory".into(),
        StoreTarget::Uri(u) => u.clone(),
    }
}

fn to_core_target(target: &StoreTarget) -> impromptu_core::state::StoreTarget {
    match target {
        StoreTarget::Sqlite(p) => impromptu_core::state::StoreTarget::Sqlite(p.clone()),
        StoreTarget::Memory => impromptu_core::state::StoreTarget::Memory,
        StoreTarget::Uri(u) => impromptu_core::state::StoreTarget::Uri(u.clone()),
    }
}

/// Compares two parsed [`StoreTarget`] values, canonicalizing SQLite paths when possible and
/// comparing URIs after password redaction.
pub fn store_targets_match(a: &StoreTarget, b: &StoreTarget) -> bool {
    store_targets_match_with(&to_core_target(a), &to_core_target(b), |p| {
        std::fs::canonicalize(p).ok()
    })
}

/// Loads effective `[[stores]]` attachments from `cfg_path`, returning an empty list when
/// `cfg_path` is absent or when a single-store config already has a primary target/fallback.
pub fn load_config_attachments(
    cfg_path: Option<&Path>,
    primary_target: Option<&StoreTarget>,
    preconfigured: bool,
) -> Result<Vec<StoreAttachment>, String> {
    let Some(cp) = cfg_path.filter(|p| p.exists()) else {
        return Ok(Vec::new());
    };
    let cfg = StoreConfig::load_from_path(Some(cp)).map_err(|e| redact_uri_passwords_in_text(&e))?;
    if cfg.attachments.is_empty() && (primary_target.is_some() || preconfigured) {
        let _ = cfg.resolve_backend().map_err(|e| redact_uri_passwords_in_text(&e))?;
        return Ok(Vec::new());
    }
    if !cfg.attachments.is_empty()
        && cfg.resolve_primary_target(None).is_err()
        && matches!(
            cfg.resolve_backend().map_err(|e| redact_uri_passwords_in_text(&e))?,
            StoreBackendKind::Plugin(_)
        )
        && cfg.path.as_deref().map(str::trim).is_none_or(str::is_empty)
    {
        let mut adjusted = cfg.clone();
        let has_prim_or_def = cfg
            .attachments
            .iter()
            .any(|a| a.primary || a.alias.eq_ignore_ascii_case(DEFAULT_STORE_ALIAS));
        if let Some(StoreTarget::Uri(raw_u)) = primary_target {
            let matches_att = cfg.attachments.iter().any(|a| {
                a.path
                    .as_deref()
                    .is_some_and(|p| redact_store_uri(p.trim()) == redact_store_uri(raw_u))
            });
            if !has_prim_or_def && !matches_att && parse_store_uri_scheme(raw_u).is_some() {
                adjusted.path = Some(raw_u.clone());
                if adjusted.resolve_primary_target(None).is_ok() {
                    return adjusted
                        .effective_attachments()
                        .map_err(|e| redact_uri_passwords_in_text(&e));
                }
                adjusted.path = None;
            }
        }
        adjusted.backend = None;
        return adjusted.effective_attachments().map_err(|e| redact_uri_passwords_in_text(&e));
    }
    cfg.effective_attachments().map_err(|e| redact_uri_passwords_in_text(&e))
}

fn env_opt_trimmed(name: &str) -> Option<String> {
    std::env::var(name).ok().and_then(|v| opt_trimmed(Some(&v)))
}

/// Returns `true` when either `IMP_STORE_AUTH_TOKEN` or `IMP_STORE_ADMIN_TOKEN` is set and
/// non-empty in the process environment.
pub fn has_ambient_store_auth() -> bool {
    env_opt_trimmed(STORE_AUTH_TOKEN_ENV).is_some()
        || env_opt_trimmed(STORE_ADMIN_TOKEN_ENV).is_some()
}

fn is_local_sqlite_path(p: &Path) -> bool {
    let raw = p.to_string_lossy();
    !is_noop_target(&raw) && !is_memory_target(&raw)
}

fn env_socket_applies_to_target(target: &StoreTarget) -> bool {
    if env_opt_trimmed(STORE_SOCKET_ENV).is_none() {
        return false;
    }
    let backend = env_opt_trimmed(STORE_SOCKET_BACKEND_ENV);
    match target {
        StoreTarget::Memory | StoreTarget::Sqlite(_) => {
            socket_backend_matches(&StoreBackendKind::Sqlite, backend.as_deref())
        }
        StoreTarget::Uri(u) => parse_store_uri_scheme(u).is_some_and(|(scheme, _)| {
            let s = scheme.to_ascii_lowercase();
            if s == "noop" {
                return false;
            }
            let kind = match StoreBackendKind::parse(&s) {
                Ok(StoreBackendKind::Memory) => StoreBackendKind::Sqlite,
                Ok(k) => k,
                Err(_) => StoreBackendKind::Plugin(s),
            };
            socket_backend_matches(&kind, backend.as_deref())
        }),
    }
}

fn verify_pinned_uid_redacted(alias: &str, store: &Store, uid: &str) -> Result<(), String> {
    verify_pinned_store_uid(alias, store, uid).map_err(|e| redact_uri_passwords_in_text(&e))
}

const MAX_POOLED_UDS_STORES: usize = 16;

#[derive(Clone, PartialEq, Eq)]
struct UdsPoolKey {
    socket: PathBuf,
    target: String,
    scope: Option<String>,
    read_only: bool,
    auth_token_digest: Option<[u8; 32]>,
}

impl fmt::Debug for UdsPoolKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UdsPoolKey")
            .field("socket", &self.socket)
            .field("target", &redact_store_uri(&self.target))
            .field("scope", &self.scope)
            .field("read_only", &self.read_only)
            .field("has_auth_token", &self.auth_token_digest.is_some())
            .finish()
    }
}

struct UdsPoolEntry {
    id: u64,
    key: UdsPoolKey,
    sock_id: Option<(u64, u64)>,
    store: Store,
}

#[derive(Default)]
struct UdsPool {
    next_id: u64,
    entries: VecDeque<UdsPoolEntry>,
}

fn alias_uds_pool() -> &'static Mutex<UdsPool> {
    static POOL: OnceLock<Mutex<UdsPool>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(UdsPool::default()))
}

fn socket_identity(path: &Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

fn normalize_pool_target(target: &StoreTarget) -> String {
    match target {
        StoreTarget::Memory => "memory".into(),
        StoreTarget::Uri(u) => u.trim().to_string(),
        StoreTarget::Sqlite(p) => {
            if let Ok(canon) = std::fs::canonicalize(p) {
                return canon.to_string_lossy().into_owned();
            }
            if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
                if let Ok(canon_parent) = std::fs::canonicalize(parent) {
                    return canon_parent.join(name).to_string_lossy().into_owned();
                }
            }
            p.to_string_lossy().into_owned()
        }
    }
}

fn run_off_multithread_worker<T>(f: impl FnOnce() -> T) -> T {
    if matches!(
        tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()),
        Ok(tokio::runtime::RuntimeFlavor::MultiThread)
    ) {
        tokio::task::block_in_place(f)
    } else {
        f()
    }
}

enum CachedUdsCheck {
    Alive,
    Dead,
    Reject(String),
}

fn check_cached_uds(alias: &str, store: &Store, pinned_uid: Option<&str>) -> CachedUdsCheck {
    match pinned_uid {
        None if store.head_seq().is_ok() => CachedUdsCheck::Alive,
        None => CachedUdsCheck::Dead,
        Some(uid) => match verify_pinned_uid_redacted(alias, store, uid) {
            Ok(()) => CachedUdsCheck::Alive,
            Err(e) if !is_valid_store_uid(uid) || store.head_seq().is_ok() => {
                CachedUdsCheck::Reject(e)
            }
            Err(_) => CachedUdsCheck::Dead,
        },
    }
}

fn open_pooled_uds_store(
    pool_mutex: &Mutex<UdsPool>,
    max_entries: usize,
    sock: &Path,
    target: &StoreTarget,
    spec: AliasOpenSpec<'_>,
    label: &str,
) -> Result<Store, String> {
    let pinned_uid = opt_trimmed(spec.pinned_uid);
    if let Some(ref uid) = pinned_uid {
        if !is_valid_store_uid(uid) {
            verify_pinned_uid_redacted(spec.alias, &Store::noop(), uid)?;
        }
    }
    let canon_sock = std::fs::canonicalize(sock).unwrap_or_else(|_| sock.to_path_buf());
    let key = UdsPoolKey {
        socket: canon_sock,
        target: normalize_pool_target(target),
        scope: spec.scope_param.clone(),
        read_only: spec.open_ro,
        auth_token_digest: spec.auth_token.as_deref().map(|t| Sha256::digest(t.as_bytes()).into()),
    };
    let cached = {
        let mut pool = lock_or_recover(pool_mutex);
        pool.entries.iter().position(|e| e.key == key).and_then(|idx| {
            let entry = pool.entries.remove(idx)?;
            let hit = (entry.id, entry.sock_id, entry.store.clone());
            pool.entries.push_back(entry);
            Some(hit)
        })
    };
    if let Some((entry_id, entry_sock_id, store)) = cached {
        let cur_id = socket_identity(&key.socket);
        let same_socket = cur_id.is_some() && cur_id == entry_sock_id;
        if same_socket {
            match check_cached_uds(spec.alias, &store, pinned_uid.as_deref()) {
                CachedUdsCheck::Alive => return Ok(store),
                CachedUdsCheck::Reject(e) => return Err(e),
                CachedUdsCheck::Dead => {}
            }
        }
        let removed = {
            let mut pool = lock_or_recover(pool_mutex);
            pool.entries
                .iter()
                .position(|e| e.id == entry_id)
                .and_then(|idx| pool.entries.remove(idx))
        };
        drop(removed);
        drop(store);
    }

    // Plugin URI backends (e.g. PostgreSQL) may reject read_only store/open; writes are gated above.
    let open = StoreOpenParams {
        target: target_to_string(target),
        scope: spec.scope_param,
        read_only: spec.open_ro && matches!(target, StoreTarget::Sqlite(_) | StoreTarget::Memory),
        ..Default::default()
    };
    let sock_id = socket_identity(&key.socket);
    let be = RpcStoreBackend::connect_unix_with_token(sock, spec.auth_token, open).map_err(|e| {
        format!("{label} store open '{}': {}", spec.alias, redact_uri_passwords_in_text(&e))
    })?;
    let store = wrap_rpc_store(be);
    // Disable background reconnect loops on pooled handles so dead peers fail fast and get evicted.
    store.cancel_reconnect();
    if let Some(ref uid) = pinned_uid {
        verify_pinned_uid_redacted(spec.alias, &store, uid)?;
    }
    let mut evicted = Vec::new();
    {
        let mut pool = lock_or_recover(pool_mutex);
        if let Some(idx) = pool.entries.iter().position(|e| e.key == key) {
            if let Some(old) = pool.entries.remove(idx) {
                evicted.push(old);
            }
        }
        pool.next_id = pool.next_id.wrapping_add(1);
        let id = pool.next_id;
        pool.entries.push_back(UdsPoolEntry { id, key, sock_id, store: store.clone() });
        while pool.entries.len() > max_entries {
            if let Some(old) = pool.entries.pop_front() {
                evicted.push(old);
            }
        }
    }
    drop(evicted);
    Ok(store)
}

fn primary_sqlite_socket(primary_socket: Option<&Path>) -> Option<PathBuf> {
    let env_sock = env_opt_trimmed(STORE_SOCKET_ENV).map(PathBuf::from);
    let candidate = primary_socket.map(Path::to_path_buf).or_else(|| env_sock.clone())?;
    let is_env_sock = env_sock.as_deref() == Some(candidate.as_path());
    let env_backend = env_opt_trimmed(STORE_SOCKET_BACKEND_ENV);
    (!is_env_sock || socket_backend_matches(&StoreBackendKind::Sqlite, env_backend.as_deref()))
        .then_some(candidate)
}

/// Opens a Store attachment alias synchronously, reusing the bounded UDS session pool when an
/// explicit `socket` is provided, isolating per-alias/ambient auth tokens, gating UDS `read_only`
/// to SQLite/Memory, and verifying any non-empty pinned `store_uid` with redacted errors.
///
/// Async callers should prefer [`open_alias_store_async`] or run inside `spawn_blocking`.
pub fn open_alias_store(spec: AliasOpenSpec<'_>, opts: &TurnRouteOpts<'_>) -> Result<Store, String> {
    let resolved = resolve_configured_store_target(Some(spec.raw_target), opts.cfg_path)
        .map_err(|e| redact_uri_passwords_in_text(&e))?;
    let target = StoreTarget::parse(&resolved).map_err(|e| redact_uri_passwords_in_text(&e))?;
    if let Some(sock) = spec.socket {
        return run_off_multithread_worker(|| {
            open_pooled_uds_store(
                alias_uds_pool(),
                MAX_POOLED_UDS_STORES,
                sock,
                &target,
                spec,
                opts.label,
            )
        });
    }
    if spec.auth_token.is_some() {
        return Err(format!(
            "permission denied: store '{}' specifies auth_token without a unix socket",
            spec.alias
        ));
    }
    if !spec.is_primary && (opts.has_ambient_auth || has_ambient_store_auth()) {
        return Err(format!(
            "permission denied: non-primary store '{}' requires an explicit unix socket when ambient store auth credentials are set",
            spec.alias
        ));
    }
    let pinned_uid = opt_trimmed(spec.pinned_uid);
    let fmt_err = |e: String| {
        format!("{} store open '{}': {}", opts.label, spec.alias, redact_uri_passwords_in_text(&e))
    };
    let sock_opt = if spec.is_primary { opts.primary_socket } else { None };
    let opener = RpcStoreOpener::from_config_path(opts.cfg_path)
        .map_err(|e| redact_uri_passwords_in_text(&e))?
        .with_optional_store_socket(sock_opt);
    let store = run_off_multithread_worker(|| -> Result<Store, String> {
        if let StoreTarget::Sqlite(ref p) = target {
            if spec.open_ro && is_local_sqlite_path(p) {
                if let Some(sock) = spec.is_primary.then(|| primary_sqlite_socket(sock_opt)).flatten()
                {
                    let open = StoreOpenParams {
                        target: p.to_string_lossy().into_owned(),
                        scope: spec.scope_param.clone(),
                        read_only: true,
                        ..Default::default()
                    };
                    return RpcStoreBackend::connect_unix(&sock, open)
                        .map(wrap_rpc_store)
                        .map_err(fmt_err);
                }
                return opener.open_read_only_sqlite(p).map_err(fmt_err);
            }
        }
        if !spec.is_primary && spec.strict_env_socket && env_socket_applies_to_target(&target) {
            return Err(format!(
                "permission denied: non-primary store '{}' requires an explicit unix socket when {STORE_SOCKET_ENV} matches its backend",
                spec.alias
            ));
        }
        opener.open_with_params(&target, spec.scope_param.as_deref(), None).map_err(fmt_err)
    })?;
    if let Some(ref uid) = pinned_uid {
        run_off_multithread_worker(|| verify_pinned_uid_redacted(spec.alias, &store, uid))?;
    }
    Ok(store)
}

/// Runs [`open_alias_store`] off the async worker thread via [`tokio::task::spawn_blocking`].
pub async fn open_alias_store_async(
    spec: AliasOpenSpec<'_>,
    opts: &TurnRouteOpts<'_>,
) -> Result<Store, String> {
    let (alias, raw_target) = (spec.alias.to_string(), spec.raw_target.to_string());
    let (socket, auth_token, scope_param) =
        (spec.socket.map(Path::to_path_buf), spec.auth_token, spec.scope_param);
    let pinned_uid = spec.pinned_uid.map(str::to_string);
    let (is_primary, open_ro, strict_env_socket) =
        (spec.is_primary, spec.open_ro, spec.strict_env_socket);
    let (label, cfg_path, primary_socket, fallback_caller, has_ambient_auth) = (
        opts.label.to_string(),
        opts.cfg_path.map(Path::to_path_buf),
        opts.primary_socket.map(Path::to_path_buf),
        opts.fallback_caller.clone(),
        opts.has_ambient_auth,
    );
    let join_label = label.clone();
    tokio::task::spawn_blocking(move || {
        let s = AliasOpenSpec {
            alias: &alias, raw_target: &raw_target, socket: socket.as_deref(), auth_token,
            scope_param, pinned_uid: pinned_uid.as_deref(), is_primary, open_ro, strict_env_socket,
        };
        let o = TurnRouteOpts {
            label: &label, cfg_path: cfg_path.as_deref(), primary_target: None,
            primary_socket: primary_socket.as_deref(), cfg_store_id: None, preconfigured: false,
            fallback_caller: &fallback_caller, has_ambient_auth,
        };
        open_alias_store(s, &o)
    })
    .await
    .map_err(|e| format!("{join_label} store open join: {e}"))?
}

/// Resolves a turn-scoped Store target from [`StoreRouter`], `trusted["stores"]`, or `config.toml`
/// `[[stores]]` fail-closed, enforcing [`TurnStoreScope`], `mode = "ro"`, strict caller validation,
/// and stamped pathless-primary rejection when no primary target is configured.
pub fn resolve_turn_store(
    requested_store: Option<&str>,
    inp: Option<&Input>,
    access: StoreAccessKind,
    opts: &TurnRouteOpts<'_>,
) -> Result<TurnStoreChoice, String> {
    let ctx = inp.and_then(|i| i.ctx.as_deref());
    let trusted_arc = ctx.map(|c| c.trusted());
    let trusted = trusted_arc.as_deref();
    let scope = trusted.map(turn_store_scope_from_trusted).transpose()?.flatten();
    let trusted_stores = parse_trusted_stores_map(trusted, scope.is_some())?;
    if let Some(router) = ctx.and_then(|c| c.extensions.get::<StoreRouter>()) {
        let slot = router
            .resolve_for_turn(requested_store, trusted, access)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        if let Some(t) = trusted {
            let _ = trusted_store_is_read_only(t, &slot.alias)
                .map_err(|e| redact_uri_passwords_in_text(&e))?;
        }
        let write_deny = router
            .resolve_for_turn(requested_store, trusted, StoreAccessKind::Write)
            .err()
            .map(|e| redact_uri_passwords_in_text(&e));
        let caller = resolve_alias_caller(
            trusted,
            &slot.alias,
            slot.primary,
            &slot.default_caller,
            Some(&slot.default_caller.principal),
        )?;
        let role = trusted_stores
            .and_then(|m| m.get(&slot.alias))
            .and_then(Value::as_object)
            .map(|e| trusted_entry_opt_str(e, &slot.alias, "role"))
            .transpose()?
            .flatten();
        return Ok(TurnStoreChoice::Opened {
            store: Arc::new(slot.store.clone()),
            caller,
            is_primary: slot.primary,
            role,
            write_deny,
        });
    }
    let explicit_alias = requested_store.map(normalize_store_arg).transpose()?;
    let cfg_sid = opts.cfg_store_id.map(str::trim).filter(|s| !s.is_empty());
    let has_primary = opts.primary_target.is_some() || opts.preconfigured;

    if let (Some(t), Some(map)) = (trusted, trusted_stores) {
        let primary_alias = trusted_stores_primary_alias(map)?;
        if let Some(ref sc) = scope {
            if !map.contains_key(&sc.origin_alias) {
                return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
            }
        }
        let target_alias = match (explicit_alias, scope.as_ref(), cfg_sid) {
            (Some(a), _, _) => a,
            (None, Some(sc), _) => sc.origin_alias.as_str(),
            (None, None, Some(sid)) => normalize_store_arg(sid)?,
            (None, None, None) => primary_alias.unwrap_or(DEFAULT_STORE_ALIAS),
        };
        let Some(raw_entry) = map.get(target_alias) else {
            check_turn_store_access(target_alias, scope.as_ref(), None, false, access)?;
            return Err(format!("permission denied: unknown store '{target_alias}'"));
        };
        let entry = parse_trusted_store_entry(t, target_alias, raw_entry)?;
        check_turn_store_access(target_alias, scope.as_ref(), Some(t), entry.read_only, access)?;
        let write_deny =
            check_turn_store_access(target_alias, scope.as_ref(), Some(t), entry.read_only, StoreAccessKind::Write).err();
        let caller =
            resolve_alias_caller(Some(t), target_alias, entry.primary, opts.fallback_caller, None)?;
        if entry.primary && entry.socket.is_none() && entry.auth_token.is_none() && entry.scope.is_none() {
            let reuse = match (entry.path.as_deref(), opts.primary_target) {
                (None, _) => scope.is_none() || has_primary,
                (Some(p), Some(pt)) => resolve_configured_store_target(Some(p), opts.cfg_path)
                    .ok()
                    .and_then(|r| StoreTarget::parse(&r).ok())
                    .is_some_and(|parsed| store_targets_match(&parsed, pt)),
                (Some(_), None) => opts.preconfigured,
            };
            if reuse {
                return Ok(TurnStoreChoice::Primary {
                    alias: target_alias.to_string(),
                    caller,
                    pinned_uid: entry.store_uid,
                    role: entry.role,
                    write_deny,
                });
            }
        }
        let raw_target = entry
            .path
            .or_else(|| entry.primary.then(|| opts.primary_target.map(target_to_string)).flatten())
            .ok_or_else(|| format!("permission denied: store '{target_alias}' has no configured path"))?;
        let store = open_alias_store(
            AliasOpenSpec {
                alias: target_alias,
                raw_target: &raw_target,
                socket: entry.socket.as_deref(),
                auth_token: entry.auth_token,
                scope_param: entry.scope,
                pinned_uid: entry.store_uid.as_deref(),
                is_primary: entry.primary,
                open_ro: write_deny.is_some(),
                strict_env_socket: true,
            },
            opts,
        )?;
        return Ok(TurnStoreChoice::Opened {
            store: Arc::new(store), caller, is_primary: entry.primary, role: entry.role, write_deny,
        });
    }

    let allow_single_fallback =
        opts.preconfigured || (scope.is_none() && explicit_alias.is_none() && cfg_sid.is_none());
    let atts = load_config_attachments(opts.cfg_path, opts.primary_target, allow_single_fallback)?;
    let primary_alias = atts
        .iter()
        .find(|a| a.primary)
        .or_else(|| atts.first())
        .map_or(DEFAULT_STORE_ALIAS, |a| a.alias.as_str());
    let target_alias = match (explicit_alias, scope.as_ref(), cfg_sid) {
        (Some(a), _, _) => a,
        (None, Some(sc), _) => sc.origin_alias.as_str(),
        (None, None, Some(sid)) => {
            if opts.preconfigured && opts.cfg_path.is_none() {
                let caller = resolve_alias_caller(trusted, primary_alias, true, opts.fallback_caller, None)?;
                return Ok(TurnStoreChoice::Primary {
                    alias: primary_alias.to_string(), caller, pinned_uid: None, role: None, write_deny: None,
                });
            }
            if is_direct_store_target_syntax(sid) {
                let caller = resolve_alias_caller(trusted, primary_alias, true, opts.fallback_caller, None)?;
                return Ok(TurnStoreChoice::HostDirect { raw: sid.to_string(), caller });
            }
            normalize_store_arg(sid)?
        }
        (None, None, None) => primary_alias,
    };
    if atts.is_empty() {
        if let Some(sc) = scope.as_ref().filter(|sc| sc.origin_alias != DEFAULT_STORE_ALIAS) {
            return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
        }
        if target_alias != DEFAULT_STORE_ALIAS {
            check_turn_store_access(target_alias, scope.as_ref(), None, false, access)?;
            return Err(format!("permission denied: unknown store '{target_alias}'"));
        }
        check_turn_store_access(DEFAULT_STORE_ALIAS, scope.as_ref(), None, false, access)?;
        if scope.is_some() && !has_primary {
            return Err(format!("permission denied: store '{DEFAULT_STORE_ALIAS}' has no configured path"));
        }
        let write_deny =
            check_turn_store_access(DEFAULT_STORE_ALIAS, scope.as_ref(), None, false, StoreAccessKind::Write).err();
        let caller = resolve_alias_caller(trusted, DEFAULT_STORE_ALIAS, true, opts.fallback_caller, None)?;
        return Ok(TurnStoreChoice::Primary {
            alias: DEFAULT_STORE_ALIAS.to_string(), caller, pinned_uid: None, role: None, write_deny,
        });
    }
    if let Some(sc) = scope.as_ref().filter(|sc| !atts.iter().any(|a| a.alias.eq_ignore_ascii_case(&sc.origin_alias))) {
        return Err(format!("permission denied: unknown store '{}'", sc.origin_alias));
    }
    let Some(att) = atts.iter().find(|a| a.alias.eq_ignore_ascii_case(target_alias)) else {
        check_turn_store_access(target_alias, scope.as_ref(), None, false, access)?;
        return Err(format!("permission denied: unknown store '{target_alias}'"));
    };
    let is_primary = att.primary || att.alias == primary_alias;
    let read_only = att.mode.is_read_only();
    check_turn_store_access(&att.alias, scope.as_ref(), None, read_only, access)?;
    let write_deny =
        check_turn_store_access(&att.alias, scope.as_ref(), None, read_only, StoreAccessKind::Write).err();
    let caller =
        resolve_alias_caller(trusted, &att.alias, is_primary, opts.fallback_caller, att.principal.as_deref())?;
    let pinned_uid = opt_trimmed(att.store_uid.as_deref());
    let role = (!is_primary).then(|| opt_trimmed(att.role.as_deref())).flatten();
    if is_primary && (has_primary || (explicit_alias.is_none() && scope.is_none() && cfg_sid.is_none())) {
        return Ok(TurnStoreChoice::Primary { alias: att.alias.clone(), caller, pinned_uid, role, write_deny });
    }
    let raw_target = opt_trimmed(att.path.as_deref())
        .ok_or_else(|| format!("permission denied: store '{}' has no configured path", att.alias))?;
    let store = open_alias_store(
        AliasOpenSpec {
            alias: &att.alias, raw_target: &raw_target, socket: None, auth_token: None,
            scope_param: None, pinned_uid: pinned_uid.as_deref(), is_primary,
            open_ro: write_deny.is_some(), strict_env_socket: scope.is_some(),
        },
        opts,
    )?;
    Ok(TurnStoreChoice::Opened { store: Arc::new(store), caller, is_primary, role, write_deny })
}

fn resolve_core_store_target(target: &impromptu_core::state::StoreTarget) -> StoreTarget {
    match target {
        impromptu_core::state::StoreTarget::Sqlite(p) => {
            let raw = p.to_string_lossy();
            StoreTarget::Sqlite(
                crate::daemon::local_io::resolve_path(&raw).unwrap_or_else(|| p.clone()),
            )
        }
        other => StoreTarget::from(other.clone()),
    }
}

/// Default host-side [`PluginStoreHost`] delegating directly to [`crate::in_memory_store`],
/// [`RpcStoreOpener`], [`load_config_attachments`], [`StoreConfig`], and [`resolve_turn_store`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultPluginStoreHost;

impl PluginStoreHost for DefaultPluginStoreHost {
    fn in_memory_backend(&self) -> Arc<dyn crate::StoreBackend> {
        crate::in_memory_store().as_hooked_backend()
    }

    fn open_from_config(
        &self,
        target: &impromptu_core::state::StoreTarget,
        cfg_path: Option<&Path>,
    ) -> Result<Arc<dyn crate::StoreBackend>, String> {
        self.open_from_config_with_socket(target, cfg_path, None)
    }

    fn open_from_config_with_socket(
        &self,
        target: &impromptu_core::state::StoreTarget,
        cfg_path: Option<&Path>,
        store_socket: Option<&Path>,
    ) -> Result<Arc<dyn crate::StoreBackend>, String> {
        use impromptu_core::state::StoreBackendOpener;
        let opener = RpcStoreOpener::from_config_path(cfg_path)
            .map_err(|e| redact_uri_passwords_in_text(&e))?
            .with_optional_store_socket(store_socket);
        opener.open_backend(target).map_err(|e| redact_uri_passwords_in_text(&e))
    }

    fn open_primary_read_only(
        &self,
        alias: &str,
        target: &impromptu_core::state::StoreTarget,
        opts: &TurnRouteRequest<'_>,
    ) -> Result<Arc<dyn crate::StoreBackend>, String> {
        let resolved_target = resolve_core_store_target(target);
        let store = if let (Some(sock), StoreTarget::Memory) =
            (opts.primary_socket, &resolved_target)
        {
            Store::from_backend(Arc::new(
                RpcStoreBackend::connect_unix(
                    sock,
                    StoreOpenParams {
                        target: "memory".into(),
                        read_only: true,
                        ..Default::default()
                    },
                )
                .map_err(|e| redact_uri_passwords_in_text(&e))?,
            ))
        } else {
            let raw_target = target_to_string(&resolved_target);
            let resolved_primary = opts.primary_target.map(resolve_core_store_target);
            let route_opts = TurnRouteOpts {
                label: opts.label,
                cfg_path: opts.cfg_path,
                primary_target: resolved_primary.as_ref().or(Some(&resolved_target)),
                primary_socket: opts.primary_socket,
                cfg_store_id: opts.cfg_store_id,
                preconfigured: opts.preconfigured,
                fallback_caller: opts.fallback_caller,
                has_ambient_auth: has_ambient_store_auth(),
            };
            open_alias_store(
                AliasOpenSpec {
                    alias,
                    raw_target: &raw_target,
                    socket: None,
                    auth_token: None,
                    scope_param: None,
                    pinned_uid: None,
                    is_primary: true,
                    open_ro: true,
                    strict_env_socket: false,
                },
                &route_opts,
            )
            .map_err(|e| redact_uri_passwords_in_text(&e))?
        };
        Ok(store.as_hooked_backend())
    }

    fn load_primary_store_config(
        &self,
        cfg_path: Option<&Path>,
        primary_target: Option<&impromptu_core::state::StoreTarget>,
    ) -> Result<PrimaryStoreConfigMeta, String> {
        let resolved_target = primary_target.map(resolve_core_store_target);
        let atts = load_config_attachments(cfg_path, resolved_target.as_ref(), true)?;
        if let Some(pa) = atts.iter().find(|a| a.primary).or_else(|| atts.first()) {
            return Ok(PrimaryStoreConfigMeta {
                alias: pa.alias.clone(),
                profile: pa.profile,
                client_only: pa.client_only,
                read_only: pa.mode.is_read_only(),
                pinned_store_uid: opt_trimmed(pa.store_uid.as_deref()),
            });
        }
        let Some(cp) = cfg_path else {
            return Ok(PrimaryStoreConfigMeta {
                alias: DEFAULT_STORE_ALIAS.to_string(),
                ..Default::default()
            });
        };
        let cfg =
            StoreConfig::load_from_path(Some(cp)).map_err(|e| redact_uri_passwords_in_text(&e))?;
        Ok(PrimaryStoreConfigMeta {
            alias: DEFAULT_STORE_ALIAS.to_string(),
            profile: cfg.profile,
            client_only: cfg.client_only,
            read_only: false,
            pinned_store_uid: None,
        })
    }

    fn load_store_attachment_modes(
        &self,
        cfg_path: Option<&Path>,
        primary_target: Option<&impromptu_core::state::StoreTarget>,
    ) -> Result<StoreAttachmentModes, String> {
        let resolved_target = primary_target.map(resolve_core_store_target);
        let atts = load_config_attachments(cfg_path, resolved_target.as_ref(), false)
            .map_err(|e| redact_uri_passwords_in_text(&e))?;
        let primary_alias =
            atts.iter().find(|a| a.primary).or_else(|| atts.first()).map(|a| a.alias.clone());
        let read_only_aliases =
            atts.into_iter().filter(|a| a.mode.is_read_only()).map(|a| a.alias).collect();
        Ok(StoreAttachmentModes { primary_alias, read_only_aliases })
    }

    fn has_scoped_router(&self, ctx: &Context) -> bool {
        ctx.extensions.get::<StoreRouter>().is_some()
    }

    fn attached_store_alias(&self, ctx: &Context) -> Option<String> {
        ctx.extensions
            .get::<AttachedStore>()
            .map(|att| att.alias.clone())
            .or_else(|| {
                ctx.extensions
                    .get::<impromptu_core::state::AttachedBackend>()
                    .map(|att| att.alias.clone())
            })
    }

    fn router_store_is_read_only(&self, ctx: &Context, alias: &str) -> bool {
        ctx.extensions.get::<StoreRouter>().is_some_and(|r| r.mode_for(alias).is_read_only())
    }

    fn resolve_turn_store(
        &self,
        requested_store: Option<&str>,
        inp: Option<&Input>,
        access: StoreAccessKind,
        opts: &TurnRouteRequest<'_>,
    ) -> Result<ResolvedTurnChoice, String> {
        let resolved_target = opts.primary_target.map(resolve_core_store_target);
        let route_opts = TurnRouteOpts {
            label: opts.label,
            cfg_path: opts.cfg_path,
            primary_target: resolved_target.as_ref(),
            primary_socket: opts.primary_socket,
            cfg_store_id: opts.cfg_store_id,
            preconfigured: opts.preconfigured,
            fallback_caller: opts.fallback_caller,
            has_ambient_auth: has_ambient_store_auth(),
        };
        match resolve_turn_store(requested_store, inp, access, &route_opts)? {
            TurnStoreChoice::Primary { alias, caller, pinned_uid, role, write_deny } => {
                Ok(ResolvedTurnChoice::Primary { alias, caller, pinned_uid, role, write_deny })
            }
            TurnStoreChoice::HostDirect { raw, caller } => {
                Ok(ResolvedTurnChoice::HostDirect { raw, caller })
            }
            TurnStoreChoice::Opened { store, caller, is_primary, role, write_deny } => {
                Ok(ResolvedTurnChoice::Opened {
                    backend: store.as_hooked_backend(),
                    caller,
                    is_primary,
                    role,
                    write_deny,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapter::TRUSTED_TURN_STORE;
    use crate::in_memory_store;

    fn three_store_router() -> (StoreRouter, Store, Store, Store) {
        let personal = in_memory_store();
        let team_a = in_memory_store();
        let team_b = in_memory_store();
        let router = StoreRouter::from_stores(vec![
            StoreSlot {
                alias: "personal".into(),
                store: personal.clone(),
                default_caller: Caller::new("agent:lead"),
                primary: true,
            },
            StoreSlot {
                alias: "team-a".into(),
                store: team_a.clone(),
                default_caller: Caller::new("agent:alice--lead"),
                primary: false,
            },
            StoreSlot {
                alias: "team-b".into(),
                store: team_b.clone(),
                default_caller: Caller::new("agent:alice--lead"),
                primary: false,
            },
        ])
        .unwrap()
        .with_mode("team-b", StoreAccessMode::Ro);
        (router, personal, team_a, team_b)
    }

    #[test]
    fn turn_store_redacts_malformed_errors_and_rejects_unknown_origin_with_explicit_store() {
        let (router, _, _, _) = three_store_router();
        let mut bad = BTreeMap::new();
        bad.insert(TRUSTED_TURN_STORE.into(), json!("postgres://u:s3cr3t_pw@h/db"));
        let err = router.resolve_for_turn(None, Some(&bad), StoreAccessKind::Read).err().unwrap();
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{err}");

        let mut bad_mode = BTreeMap::new();
        bad_mode.insert(
            "stores".into(),
            json!({ "team-a": { "mode": "postgres://u:s3cr3t_pw@h/db" } }),
        );
        let err = router
            .resolve_for_turn(Some("team-a"), Some(&bad_mode), StoreAccessKind::Write)
            .err()
            .unwrap();
        assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{err}");

        let mut unknown_origin = BTreeMap::new();
        unknown_origin.insert(
            TRUSTED_TURN_STORE.into(),
            json!({
                "origin_alias": "ghost",
                "allowed_read": ["personal"],
                "allowed_write": ["personal"],
            }),
        );
        let err = router
            .resolve_for_turn(Some("personal"), Some(&unknown_origin), StoreAccessKind::Read)
            .err()
            .expect("unknown origin_alias must fail closed even with explicit store_arg");
        assert!(err.contains("permission denied") && err.contains("ghost"), "{err}");

        let mut bad_stores = BTreeMap::new();
        bad_stores.insert("stores".into(), json!(["not-a-map"]));
        let err = router.resolve_for_turn(None, Some(&bad_stores), StoreAccessKind::Read).err().unwrap();
        assert!(err.contains("permission denied"), "{err}");
    }

    /// The lead shares the dispatcher's principal, so the namespace rule alone would let it write
    /// its own check record. The tools must refuse.
    #[tokio::test]
    async fn agent_tools_cannot_write_system_records() {
        let (router, personal, _, _) = three_store_router();
        let lead = Caller::new("agent:lead");
        let id = "state:agent:lead:swarm.check_run.task-1";
        let put = json!({ "PutNode": { "id": id, "tags": ["state"], "owner": "", "body": {} } });
        let real = personal
            .node_put(
                &lead,
                NodePutReq { id: Some(id.into()), body: json!({ "passed": false }), ..Default::default() },
            )
            .unwrap();
        for (tool, args) in [
            ("node_put", json!({ "id": id, "body": { "passed": true } })),
            ("node_put", json!({ "id": format!(" {id} "), "body": { "passed": true } })),
            ("node_tag", json!({ "id": id, "tags": ["x"] })),
            ("node_untag", json!({ "id": id, "tags": ["state"] })),
            ("node_delete", json!({ "id": id })),
            ("tags_apply", json!({ "node_id": id, "add": ["x"] })),
            ("commit", json!({ "ops": [put] })),
            ("commit", json!({ "ops": [{ "DeleteNode": { "id": id, "actor": "" } }] })),
        ] {
            let res = router.clone().invoke_tool(tool, args, 1).await;
            let err = res.expect("known tool").expect_err(tool);
            assert!(err.contains("written only by the system"), "{tool}: {err}");
        }
        assert_eq!(personal.node_get(id).unwrap().unwrap().version, real.version);
    }

    #[tokio::test]
    async fn invoke_tool_with_trusted_enforces_turn_store_and_preserves_invoke_tool() {
        let (router, personal, team_a, team_b) = three_store_router();
        let stores = json!({
            "personal": { "primary": true, "mode": "rw", "principal": "agent:lead" },
            "team-a": { "primary": false, "mode": "rw", "principal": "agent:alice--lead" },
            "team-b": { "primary": false, "mode": "ro", "principal": "agent:alice--lead" },
        });
        let mk_trusted = |scope: Value| {
            let mut t = BTreeMap::new();
            t.insert("principal".into(), json!("agent:lead"));
            t.insert("stores".into(), stores.clone());
            t.insert(TRUSTED_TURN_STORE.into(), scope);
            t
        };

        // Direct invoke_tool and trusted=None still route to primary (`personal`).
        router
            .clone()
            .invoke_tool("node_put", json!({ "id": "p-1", "body": { "v": 1 } }), 1)
            .await
            .unwrap()
            .unwrap();
        router
            .clone()
            .invoke_tool_with_trusted("node_put", json!({ "id": "p-2", "body": { "v": 2 } }), 1, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(personal.node_get("p-1").unwrap().unwrap().owner, "agent:lead");
        assert!(personal.node_get("p-2").unwrap().is_some());
        assert!(team_a.node_get("p-1").unwrap().is_none());

        // team-a wake: store: None and Some("team-a") route to team-a as agent:alice--lead.
        let ta = mk_trusted(json!({
            "origin_alias": "team-a",
            "origin_profile": "shared",
            "origin_remote": true,
            "allowed_read": ["team-a"],
            "allowed_write": ["team-a"],
            "provenance": "request",
        }));
        router
            .clone()
            .invoke_tool_with_trusted("node_put", json!({ "id": "a-1", "body": { "v": 1 } }), 2, Some(&ta))
            .await
            .unwrap()
            .unwrap();
        router
            .clone()
            .invoke_tool_with_trusted(
                "node_put",
                json!({ "store": "team-a", "id": "a-2", "body": { "v": 2 } }),
                2,
                Some(&ta),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(team_a.node_get("a-1").unwrap().unwrap().owner, "agent:alice--lead");
        assert!(team_a.node_get("a-2").unwrap().is_some());
        assert!(personal.node_get("a-1").unwrap().is_none());

        // Disallowed aliases and raw paths/URIs fail closed with password redaction.
        for bad in ["personal", "team-b", "/tmp/evil.db", "sqlite:///tmp/x", "postgres://u:s3cr3t_pw@h/db"] {
            let err = router
                .clone()
                .invoke_tool_with_trusted("node_get", json!({ "store": bad, "id": "p-1" }), 2, Some(&ta))
                .await
                .unwrap()
                .unwrap_err();
            assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{bad}: {err}");
        }
        // Spoofed args["turn_store"] is rejected by strict arg parsing and never routes to personal.
        assert!(router
            .clone()
            .invoke_tool_with_trusted(
                "node_put",
                json!({
                    "id": "spoof",
                    "body": {},
                    "turn_store": { "origin_alias": "personal", "allowed_write": ["personal"] }
                }),
                2,
                Some(&ta),
            )
            .await
            .unwrap()
            .is_err());
        assert!(personal.node_get("spoof").unwrap().is_none());

        // Personal wake reads team-a, denies bare cross-store write to team-a.
        let pt = mk_trusted(json!({
            "origin_alias": "personal",
            "allowed_read": ["personal", "team-a", "team-b"],
            "allowed_write": ["personal"],
        }));
        let got = router
            .clone()
            .invoke_tool_with_trusted("node_get", json!({ "store": "team-a", "id": "a-1" }), 3, Some(&pt))
            .await
            .unwrap()
            .unwrap();
        assert!(got.as_text().unwrap().contains("a-1"));
        let cross_err = router
            .clone()
            .invoke_tool_with_trusted(
                "node_put",
                json!({ "store": "team-a", "id": "leak", "body": {} }),
                3,
                Some(&pt),
            )
            .await
            .unwrap()
            .unwrap_err();
        assert!(cross_err.contains("permission denied") && cross_err.contains("allowed_write"), "{cross_err}");

        // mode=ro team-b allows read, denies write even when allowed_write includes team-b.
        let tb = mk_trusted(json!({
            "origin_alias": "team-b",
            "allowed_read": ["team-b"],
            "allowed_write": ["team-b"],
        }));
        assert!(router
            .clone()
            .invoke_tool_with_trusted("events_since", json!({ "since_seq": 0 }), 4, Some(&tb))
            .await
            .unwrap()
            .is_ok());
        let ro_err = router
            .clone()
            .invoke_tool_with_trusted("node_put", json!({ "id": "b-1", "body": {} }), 4, Some(&tb))
            .await
            .unwrap()
            .unwrap_err();
        assert!(ro_err.contains("permission denied") && ro_err.contains("read-only"), "{ro_err}");
        assert_eq!(team_b.head_seq().unwrap(), 0);

        // Malformed turn_store and unknown origin_alias fail closed; unknown tool returns None.
        let bad = mk_trusted(json!("postgres://u:s3cr3t_pw@h/db"));
        let bad_err = router
            .clone()
            .invoke_tool_with_trusted("events_since", json!({}), 5, Some(&bad))
            .await
            .unwrap()
            .unwrap_err();
        assert!(bad_err.contains("permission denied") && !bad_err.contains("s3cr3t_pw"), "{bad_err}");
        assert!(router.clone().invoke_tool_with_trusted("no_such_tool", json!({}), 5, Some(&ta)).await.is_none());

        // Every declared StoreRouter tool is wired through invoke_tool_with_trusted.
        for decl in StoreRouter::tool_decls() {
            assert!(
                router.clone().invoke_tool_with_trusted(&decl.name, json!({}), 6, Some(&bad)).await.is_some(),
                "missing dispatch arm for {}",
                decl.name
            );
        }

        // Strict caller validation on execute_routed rejects reserved/invalid principals.
        for (k, v) in [("principal", "store"), ("principal", "role:admin"), ("spawn_id", "store")] {
            let mut t = BTreeMap::new();
            t.insert(k.into(), json!(v));
            assert!(router.clone().invoke_tool_with_trusted("events_since", json!({}), 7, Some(&t)).await.unwrap().is_err());
        }
    }

    fn inp_with(pairs: &[(&str, Value)]) -> Input {
        let mut ctx = Context::default();
        for (k, v) in pairs {
            ctx.set_trusted(*k, v.clone());
        }
        Input { ctx: Some(Arc::new(ctx)), ..Default::default() }
    }

    fn base_opts(fb: &Caller) -> TurnRouteOpts<'_> {
        TurnRouteOpts {
            label: "unit", cfg_path: None, primary_target: None, primary_socket: None,
            cfg_store_id: None, preconfigured: false, fallback_caller: fb, has_ambient_auth: false,
        }
    }

    #[test]
    fn resolve_turn_store_validates_trusted_stores_callers_and_pathless_primary() {
        let fb = Caller::new("agent:lead");
        let pre = TurnRouteOpts { preconfigured: true, ..base_opts(&fb) };
        let def_scope = json!({ "origin_alias": "default", "allowed_read": ["default"], "allowed_write": ["default"] });

        // Malformed trusted["stores"] shapes, field types, duplicate primaries, and mode redaction.
        for bad_stores in [
            json!("nope"),
            json!([]),
            json!({}),
            json!({ "default": "not-obj" }),
            json!({ "default": { "primary": "yes" } }),
            json!({ "default": { "primary": true }, "other": { "primary": "no" } }),
            json!({ "default": { "primary": true }, "other": { "primary": true } }),
            json!({ "default": { "primary": true, "mode": "postgres://u:s3cr3t_pw@h/db" } }),
            json!({ "default": { "primary": true, "path": 1 } }),
            json!({ "default": { "primary": true, "target": 1 } }),
            json!({ "default": { "primary": true, "socket": 1 } }),
            json!({ "default": { "primary": true, "auth_token": 1 } }),
            json!({ "default": { "primary": true, "principal": 1 } }),
            json!({ "default": { "primary": true, "role": 1 } }),
            json!({ "default": { "primary": true, "store_uid": 1 } }),
            json!({ "default": { "primary": true, "scope": 1 } }),
        ] {
            let inp = inp_with(&[("stores", bad_stores.clone()), (TRUSTED_TURN_STORE, def_scope.clone())]);
            let err = resolve_turn_store(None, Some(&inp), StoreAccessKind::Read, &pre).err().unwrap();
            assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{bad_stores}: {err}");
        }
        // Unstamped empty `{}` falls through to primary; unknown origin fails even with explicit store.
        let empty_unstamped = inp_with(&[("stores", json!({}))]);
        assert!(matches!(resolve_turn_store(None, Some(&empty_unstamped), StoreAccessKind::Read, &pre), Ok(TurnStoreChoice::Primary { .. })));
        let ghost = inp_with(&[
            ("stores", json!({ "default": { "primary": true } })),
            (TRUSTED_TURN_STORE, json!({ "origin_alias": "ghost", "allowed_read": ["default"] })),
        ]);
        let err = resolve_turn_store(Some("default"), Some(&ghost), StoreAccessKind::Read, &pre).err().unwrap();
        assert!(err.contains("permission denied") && err.contains("ghost"), "{err}");

        // Canonical keys only + Debug never leaks URI passwords or auth tokens.
        let t = BTreeMap::from([("stores".into(), json!({
            "a": { "path": "postgres://u:s3cr3t_pw@h:5432/db", "auth_token": "tok_secret",
                   "store_socket": "/tmp/legacy.sock", "token": "legacy_tok", "store_uid": "  " }
        }))]);
        let parsed = parse_trusted_store_entry(&t, "a", &t["stores"]["a"]).unwrap();
        assert!(parsed.socket.is_none() && parsed.store_uid.is_none() && parsed.auth_token.as_deref() == Some("tok_secret"));
        let spec = AliasOpenSpec {
            alias: "a", raw_target: "postgres://u:s3cr3t_pw@h:5432/db", socket: None,
            auth_token: Some("tok_secret".into()), scope_param: None,
            pinned_uid: Some("postgres://u:s3cr3t_pw@h/uid"), is_primary: false, open_ro: true, strict_env_socket: true,
        };
        let key = UdsPoolKey {
            socket: PathBuf::from("/tmp/a.sock"), target: spec.raw_target.into(), scope: None,
            read_only: true, auth_token_digest: Some(Sha256::digest(b"tok_secret").into()),
        };
        for dbg in [format!("{parsed:?}"), format!("{spec:?}"), format!("{key:?}")] {
            assert!(!dbg.contains("s3cr3t_pw") && !dbg.contains("tok_secret"), "{dbg}");
        }

        // Caller validation: rejects store/human/role:*/non-string/URL (redacted), allows bare IDs.
        for (k, v) in [
            ("principal", json!("store")), ("principal", json!("human")), ("principal", json!("role:admin")),
            ("principal", json!(42)), ("principal", json!("postgres://u:s3cr3t_pw@h/db")),
            ("spawn_id", json!("store")), ("spawn_id", json!("role:lead")), ("spawn_id", json!(true)),
        ] {
            let m = BTreeMap::from([(k.into(), v.clone())]);
            let err = resolve_alias_caller(Some(&m), "default", true, &fb, None).unwrap_err();
            assert!(!err.contains("s3cr3t_pw"), "{k}={v}: {err}");
        }
        let bare = BTreeMap::from([("principal".into(), json!("worker-1"))]);
        assert_eq!(resolve_alias_caller(Some(&bare), "default", true, &fb, None).unwrap().principal, "agent:worker-1");
        assert_eq!(resolve_alias_caller(Some(&bare), "team", false, &fb, Some("alice--bot")).unwrap().principal, "agent:alice--bot");

        // Stamped pathless primary fails closed when primary_target=None && !preconfigured.
        let uncfg = base_opts(&fb);
        let pathless_t = inp_with(&[("stores", json!({ "default": { "primary": true } })), (TRUSTED_TURN_STORE, def_scope.clone())]);
        let pathless_s = inp_with(&[(TRUSTED_TURN_STORE, def_scope.clone())]);
        for inp in [&pathless_t, &pathless_s] {
            let err = resolve_turn_store(None, Some(inp), StoreAccessKind::Read, &uncfg).err().unwrap();
            assert!(err.contains("permission denied") && err.contains("no configured path"), "{err}");
            assert!(matches!(resolve_turn_store(None, Some(inp), StoreAccessKind::Read, &pre), Ok(TurnStoreChoice::Primary { .. })));
        }
        assert!(matches!(resolve_turn_store(None, None, StoreAccessKind::Read, &uncfg), Ok(TurnStoreChoice::Primary { .. })));
        let pg_pt = StoreTarget::Uri("postgres://u:s3cr3t_pw@127.0.0.1:5432/app".into());
        let pg_opts = TurnRouteOpts { primary_target: Some(&pg_pt), ..base_opts(&fb) };
        assert!(matches!(resolve_turn_store(None, Some(&pathless_s), StoreAccessKind::Read, &pg_opts), Ok(TurnStoreChoice::Primary { .. })));
        let pg_inp = inp_with(&[
            ("stores", json!({ "default": { "primary": true, "path": "postgres://u:<redacted>@127.0.0.1:5432/app", "store_uid": "" } })),
            (TRUSTED_TURN_STORE, json!({ "origin_alias": "default", "origin_remote": true, "allowed_read": ["default"], "allowed_write": ["default"] })),
        ]);
        assert!(matches!(
            resolve_turn_store(None, Some(&pg_inp), StoreAccessKind::Write, &pg_opts),
            Ok(TurnStoreChoice::Primary { pinned_uid: None, write_deny: None, .. })
        ));
        // Scope override on primary prevents reuse (pathless fails closed).
        let scoped_p = inp_with(&[("stores", json!({ "default": { "primary": true, "scope": "s2" } })), (TRUSTED_TURN_STORE, def_scope)]);
        assert!(resolve_turn_store(None, Some(&scoped_p), StoreAccessKind::Read, &pre).is_err());

        // socket_backend_matches alias normalization.
        for ok in [None, Some(""), Some("store"), Some("sqlite"), Some("sqlite_store"), Some("sqlite-store")] {
            assert!(socket_backend_matches(&StoreBackendKind::Sqlite, ok), "{ok:?}");
        }
        let pg_kind = StoreBackendKind::parse("postgres").unwrap();
        for ok in ["postgres", "postgres_store", "postgres-store", "postgresql", "postgresql_store", "postgresql-store"] {
            assert!(socket_backend_matches(&pg_kind, Some(ok)), "{ok}");
        }
        assert!(!socket_backend_matches(&StoreBackendKind::Sqlite, Some("postgres")));
        assert!(!socket_backend_matches(&pg_kind, None));
    }

    #[test]
    fn resolve_turn_store_config_attachments_fallback_with_turn_store() {
        let dir = tempfile::tempdir().unwrap();
        let missing_ro = dir.path().join("archive.db");
        let uid = "0123456789abcdef0123456789abcdef";
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, format!(
            "[store]\nbackend = \"postgres\"\n\
             [[stores]]\nalias = \"personal\"\npath = \"postgres://u:pw@127.0.0.1:5432/p\"\nprimary = true\nstore_uid = \"{uid}\"\n\
             [[stores]]\nalias = \"archive\"\npath = {:?}\nmode = \"ro\"\nprincipal = \"agent:alice--ro\"\nrole = \"reader\"\n",
            missing_ro.to_string_lossy()
        )).unwrap();
        let fb = Caller::new("agent:lead");
        let opts = TurnRouteOpts { cfg_path: Some(&cfg), preconfigured: true, ..base_opts(&fb) };

        let p_ro_inp = inp_with(&[(TRUSTED_TURN_STORE, json!({ "origin_alias": "personal", "allowed_read": ["personal", "archive"], "allowed_write": [] }))]);
        match resolve_turn_store(None, Some(&p_ro_inp), StoreAccessKind::Read, &opts).unwrap() {
            TurnStoreChoice::Primary { alias, pinned_uid, write_deny, .. } => {
                assert_eq!(alias, "personal");
                assert_eq!(pinned_uid.as_deref(), Some(uid));
                assert!(write_deny.is_some());
            }
            _ => panic!("expected primary reuse"),
        }
        let a_inp = inp_with(&[(TRUSTED_TURN_STORE, json!({ "origin_alias": "archive", "allowed_read": ["archive"], "allowed_write": ["archive"] }))]);
        assert!(resolve_turn_store(None, Some(&a_inp), StoreAccessKind::Write, &opts).err().unwrap().contains("mode=ro"));
        assert!(resolve_turn_store(Some("personal"), Some(&a_inp), StoreAccessKind::Read, &opts).err().unwrap().contains("allowed_read"));
        let ghost = inp_with(&[(TRUSTED_TURN_STORE, json!({ "origin_alias": "ghost", "allowed_read": ["personal"] }))]);
        assert!(resolve_turn_store(Some("personal"), Some(&ghost), StoreAccessKind::Read, &opts).err().unwrap().contains("ghost"));
        let armed = TurnRouteOpts { has_ambient_auth: true, ..opts.clone() };
        assert!(resolve_turn_store(None, Some(&a_inp), StoreAccessKind::Read, &armed).err().unwrap().contains("ambient store auth"));
        if !has_ambient_store_auth() {
            assert!(resolve_turn_store(None, Some(&a_inp), StoreAccessKind::Read, &opts).err().unwrap().contains("does not exist"));
        }
        let direct_opts = TurnRouteOpts { cfg_store_id: Some("/tmp/direct.db"), ..opts };
        assert!(matches!(resolve_turn_store(None, None, StoreAccessKind::Read, &direct_opts), Ok(TurnStoreChoice::HostDirect { .. })));
        assert!(matches!(resolve_turn_store(None, Some(&p_ro_inp), StoreAccessKind::Read, &direct_opts), Ok(TurnStoreChoice::Primary { .. })));
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn uds_pool_isolates_keys_hydrates_prefixes_bounds_and_evicts_dead_or_restarted() {
        use crate::rpc_server::{build_store_registry_with_auth, OpenedStore, StoreInitFn, StoreServerAuth, StoreServerOpener, STORE_AUTH_SCOPE_ENV};
        use crate::{mint_store_auth_token, MemoryBackend, StoreBackend};
        use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer};
        use tokio_util::sync::CancellationToken;

        struct RecOpener(Arc<dyn StoreBackend>, Arc<Mutex<Vec<bool>>>);
        impl StoreServerOpener for RecOpener {
            fn open(&self, p: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
                self.1.lock().unwrap().push(p.read_only);
                if p.target.starts_with("postgres://") && p.read_only {
                    return Err(RpcError::new(RpcErrorCode::InvalidParams, "no pg ro"));
                }
                Ok(OpenedStore { backend: Arc::clone(&self.0), backend_name: "mem".into(), path: None, shared_hooks: None })
            }
        }
        type Conns = Arc<Mutex<Vec<(CancellationToken, tokio::task::JoinHandle<()>)>>>;
        async fn close_conns(conns: &Conns) {
            let drained: Vec<_> = conns.lock().unwrap().drain(..).collect();
            for (tok, h) in drained { tok.cancel(); let _ = h.await; }
        }
        fn spawn_srv(sock: &Path, sec: [u8; 32], anchor: &str, be: Arc<dyn StoreBackend>) -> (Arc<Mutex<Vec<bool>>>, Conns, tokio::task::JoinHandle<()>) {
            let listener = tokio::net::UnixListener::bind(sock).unwrap();
            let (seen_ro, conns): (Arc<Mutex<Vec<bool>>>, Conns) = (Arc::default(), Arc::default());
            let opener: Arc<dyn StoreServerOpener> = Arc::new(RecOpener(be, Arc::clone(&seen_ro)));
            let env = BTreeMap::from([
                (STORE_ADMIN_TOKEN_ENV.into(), hex::encode(sec)), ("IMP_STORE_TARGET".into(), anchor.into()),
                ("IMP_STORE_PATH".into(), String::new()), ("IMP_CONFIG_PATH".into(), String::new()),
                (impromptu_core::state::STORE_PLUGIN_ROOTS_ENV.into(), String::new()), (STORE_AUTH_SCOPE_ENV.into(), String::new()),
            ]);
            let init: StoreInitFn = Arc::new(|st, _| {
                st.update_protected_writes(|pw| pw.mutable_tag_prefixes.push("custom:".into())).map(|_| ())
            });
            let auth = StoreServerAuth::from_env_map(&env).with_store_initializer(init);
            let c_bg = Arc::clone(&conns);
            let h = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (r, w) = tokio::io::split(stream);
                    let tok = CancellationToken::new();
                    let reg = build_store_registry_with_auth("t", Some("0.1"), Arc::clone(&opener), auth.clone(), tok.clone()).unwrap();
                    let t_c = tok.clone();
                    c_bg.lock().unwrap().push((tok, tokio::spawn(RpcPeer::serve(tokio::io::BufReader::new(r), w, reg, Some(t_c)))));
                }
            });
            (seen_ro, conns, h)
        }
        async fn open_in(pool: &Arc<Mutex<UdsPool>>, cap: usize, sock: &Path, tok: Option<&str>, scope: Option<&str>, ro: bool, uid: Option<&str>) -> Result<Store, String> {
            let (pool, sock, tok, scope, uid) = (Arc::clone(pool), sock.to_path_buf(), tok.map(str::to_string), scope.map(str::to_string), uid.map(str::to_string));
            tokio::task::spawn_blocking(move || {
                let spec = AliasOpenSpec { alias: "a", raw_target: "memory", socket: Some(&sock), auth_token: tok, scope_param: scope, pinned_uid: uid.as_deref(), is_primary: false, open_ro: ro, strict_env_socket: true };
                open_pooled_uds_store(&pool, cap, &sock, &StoreTarget::Memory, spec, "unit")
            }).await.unwrap()
        }

        let dir = tempfile::tempdir().unwrap();
        let (sock, pg_sock) = (dir.path().join("a.sock"), dir.path().join("pg.sock"));
        let sec = [0x55u8; 32];
        let tok_a = mint_store_auth_token(&sec, None, "agent:a").unwrap();
        let tok_b = mint_store_auth_token(&sec, None, "agent:b").unwrap();
        let be1: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let uid1 = Store::from_backend_unhooked(Arc::clone(&be1)).sync_meta().unwrap().store_uid;
        let wrong_uid = "00000000000000000000000000000000";
        let (seen_ro, conns1, srv1) = spawn_srv(&sock, sec, "memory", Arc::clone(&be1));
        let pool = Arc::new(Mutex::new(UdsPool::default()));

        // Invalid/mismatched store_uid fails closed before inserting; invalid UID redacts password.
        let bad_uid = open_in(&pool, 8, &sock, Some(&tok_a), None, false, Some("postgres://u:s3cr3t_pw@h/db")).await.unwrap_err();
        assert!(!bad_uid.contains("s3cr3t_pw") && pool.lock().unwrap().entries.is_empty() && seen_ro.lock().unwrap().is_empty());
        assert!(open_in(&pool, 8, &sock, Some(&tok_a), None, false, Some(wrong_uid)).await.is_err());
        assert!(pool.lock().unwrap().entries.is_empty());
        seen_ro.lock().unwrap().clear();

        // Hit reuses session, hydrates mutable_tag_prefixes via wrap_rpc_store, and checks UID on hit.
        let s1 = open_in(&pool, 8, &sock, Some(&tok_a), None, false, Some(&uid1)).await.unwrap();
        let s1_hit = open_in(&pool, 8, &sock, Some(&tok_a), None, false, Some(&uid1)).await.unwrap();
        assert!(Arc::ptr_eq(s1.backend(), s1_hit.backend()));
        assert!(s1.mutable_tag_prefixes().iter().any(|p| p == "custom:"));
        assert!(open_in(&pool, 8, &sock, Some(&tok_a), None, false, Some(wrong_uid)).await.is_err());
        // Distinct token (incl. None), scope, and mode never share a pooled handle.
        let s_tok_b = open_in(&pool, 8, &sock, Some(&tok_b), None, false, None).await.unwrap();
        let s_none = open_in(&pool, 8, &sock, None, None, false, None).await.unwrap();
        let s_scope = open_in(&pool, 8, &sock, Some(&tok_a), Some("sc1"), false, None).await.unwrap();
        let s_ro = open_in(&pool, 8, &sock, Some(&tok_a), None, true, None).await.unwrap();
        for other in [&s_tok_b, &s_none, &s_scope, &s_ro] {
            assert!(!Arc::ptr_eq(s1.backend(), other.backend()));
        }
        assert_eq!(seen_ro.lock().unwrap().as_slice(), &[false, false, true, false, true]);

        // Disconnected peer (same socket inode) is evicted and reopened.
        close_conns(&conns1).await;
        let s1_re = open_in(&pool, 8, &sock, Some(&tok_a), None, false, Some(&uid1)).await.unwrap();
        assert!(!Arc::ptr_eq(s1.backend(), s1_re.backend()));

        // Bounded LRU eviction (cap = 2).
        let small = Arc::new(Mutex::new(UdsPool::default()));
        let l1 = open_in(&small, 2, &sock, Some(&tok_a), Some("1"), false, None).await.unwrap();
        let _l2 = open_in(&small, 2, &sock, Some(&tok_a), Some("2"), false, None).await.unwrap();
        let _ = open_in(&small, 2, &sock, Some(&tok_a), Some("1"), false, None).await.unwrap();
        let l3 = open_in(&small, 2, &sock, Some(&tok_a), Some("3"), false, None).await.unwrap();
        assert_eq!(small.lock().unwrap().entries.len(), 2);
        assert!(Arc::ptr_eq(l1.backend(), open_in(&small, 2, &sock, Some(&tok_a), Some("1"), false, None).await.unwrap().backend()));

        // Dead/removed socket evicts promptly; restarted socket at same path opens new backend.
        srv1.abort();
        close_conns(&conns1).await;
        let _ = std::fs::remove_file(&sock);
        assert!(open_in(&small, 2, &sock, Some(&tok_a), Some("1"), false, None).await.is_err());
        assert_eq!(small.lock().unwrap().entries.len(), 1);
        let be2: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let uid2 = Store::from_backend_unhooked(Arc::clone(&be2)).sync_meta().unwrap().store_uid;
        let (_ro2, conns2, srv2) = spawn_srv(&sock, sec, "memory", be2);
        let s_new = open_in(&small, 2, &sock, Some(&tok_a), Some("3"), false, Some(&uid2)).await.unwrap();
        assert!(!Arc::ptr_eq(l3.backend(), s_new.backend()));
        let got_uid = tokio::task::spawn_blocking(move || s_new.sync_meta().unwrap().store_uid).await.unwrap();
        assert_eq!(got_uid, uid2);

        // open_alias_store_async yields on current_thread and gates PG read_only to false.
        let pg_uri = "postgres://u:pw@127.0.0.1:5432/team";
        let (pg_ro, pg_conns, pg_srv) = spawn_srv(&pg_sock, sec, pg_uri, Arc::new(MemoryBackend::new()));
        let fb = Caller::new("agent:a");
        let pg_st = open_alias_store_async(
            AliasOpenSpec { alias: "pg", raw_target: pg_uri, socket: Some(&pg_sock), auth_token: Some(tok_a), scope_param: None, pinned_uid: None, is_primary: false, open_ro: true, strict_env_socket: true },
            &base_opts(&fb),
        ).await.unwrap();
        assert_eq!(pg_ro.lock().unwrap().as_slice(), &[false]);
        assert!(pg_st.mutable_tag_prefixes().iter().any(|p| p == "custom:"));

        srv2.abort(); pg_srv.abort();
        close_conns(&conns2).await; close_conns(&pg_conns).await;
    }
}

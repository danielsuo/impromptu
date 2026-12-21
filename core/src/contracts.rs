use crate::{Context, Func};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Classification of an individual `[[groups]]` `core::Plugin` within a plugin manifest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginGroupKind {
    #[default]
    Capability,
    Policy,
    Adapter,
    Observer,
}

impl PluginGroupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Capability => "capability",
            Self::Policy => "policy",
            Self::Adapter => "adapter",
            Self::Observer => "observer",
        }
    }
}

/// Stamps canonical contract metadata (`description`, `emits`, `state_keys`, `requires`) onto a
/// [`Func`] (`Func.meta` JSON fields).
pub fn annotate_contract(
    func: Func,
    description: &str,
    emits: &[&str],
    state_reads: &[&str],
    state_writes: &[&str],
    requires: &[&str],
) -> Func {
    annotate_contract_with_lifecycle(
        func,
        description,
        emits,
        &[],
        state_reads,
        state_writes,
        requires,
    )
}

/// Stamps canonical contract metadata including `lifecycle_emits` (observability / hook-point
/// broadcasts that do not require an enabled subscriber) onto a [`Func`].
pub fn annotate_contract_with_lifecycle(
    func: Func,
    description: &str,
    emits: &[&str],
    lifecycle_emits: &[&str],
    state_reads: &[&str],
    state_writes: &[&str],
    requires: &[&str],
) -> Func {
    func.with_contract(description, emits, state_reads, state_writes, requires)
        .with_lifecycle_emits(lifecycle_emits)
}

pub const KERNEL_EVENT_TOPICS: &[&str] = &[
    "app.start",
    "app.shutdown",
    "shutdown",
    "interrupt",
    "steer",
    "external",
    "trace.*",
];

/// Runtime `Context` partition for a plugin group or `Func`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EntityScope {
    #[default]
    Agent,
    Store,
}

impl EntityScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::Store => "store",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "agent" => Some(Self::Agent),
            "store" => Some(Self::Store),
            _ => None,
        }
    }

    pub fn parse_lossy(raw: Option<&str>) -> Self {
        raw.and_then(Self::parse).unwrap_or(Self::Agent)
    }
}

impl std::fmt::Display for EntityScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed contract metadata attached to a single `core::Func` (via `Func.ext`)
/// or synthesized from a manifest hook/tool declaration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FuncContract {
    pub name: String,
    pub plugin: String,
    pub scope: EntityScope,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lifecycle_emits: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_reads: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state_writes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub emit_schemes: Vec<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub is_tool: bool,
}

/// Builder + extractor extension for attaching typed `FuncContract` metadata
/// onto `impromptu_core::Func` (`Func.meta`) without expanding `core/`.
pub trait FuncContractExt: Sized {
    fn with_contract(
        self,
        description: impl Into<String>,
        emits: &[&str],
        state_reads: &[&str],
        state_writes: &[&str],
        requires: &[&str],
    ) -> Self;

    fn with_lifecycle_emits(self, topics: &[&str]) -> Self;

    fn with_emit_schemes(self, schemes: &[&str]) -> Self;

    fn with_scope(self, scope: EntityScope) -> Self;

    fn func_contract(&self, default_scope: EntityScope) -> FuncContract;
}

pub fn default_true() -> bool {
    true
}

pub fn to_string_vec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

pub fn push_unique(out: &mut Vec<String>, item: impl Into<String>) {
    let s = item.into();
    if !out.contains(&s) {
        out.push(s);
    }
}

pub fn extend_unique<I, S>(out: &mut Vec<String>, items: I)
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    for item in items {
        push_unique(out, item);
    }
}

pub fn normalize_scheme(raw: &str) -> String {
    raw.trim().trim_end_matches("://").to_ascii_lowercase()
}

fn meta_str_vec(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToString::to_string)
        .collect()
}

impl FuncContractExt for Func {
    fn with_contract(
        mut self,
        description: impl Into<String>,
        emits: &[&str],
        state_reads: &[&str],
        state_writes: &[&str],
        requires: &[&str],
    ) -> Self {
        use serde_json::json;
        let desc = description.into();
        if !desc.is_empty() {
            self = self.with_meta_field("description", json!(desc));
        }
        if !emits.is_empty() {
            let mut cur = meta_str_vec(self.meta.get("emits"));
            extend_unique(&mut cur, to_string_vec(emits));
            self = self.with_meta_field("emits", json!(cur));
        }
        if !state_reads.is_empty() || !state_writes.is_empty() {
            let sk = self.meta.get("state_keys");
            let mut reads = meta_str_vec(sk.and_then(|v| v.get("reads").or_else(|| v.get("read"))));
            let mut writes =
                meta_str_vec(sk.and_then(|v| v.get("writes").or_else(|| v.get("write"))));
            extend_unique(&mut reads, to_string_vec(state_reads));
            extend_unique(&mut writes, to_string_vec(state_writes));
            self = self.with_meta_field(
                "state_keys",
                json!({ "reads": reads, "writes": writes }),
            );
        }
        if !requires.is_empty() {
            let mut cur = meta_str_vec(self.meta.get("requires"));
            extend_unique(&mut cur, to_string_vec(requires));
            self = self.with_meta_field("requires", json!(cur));
        }
        self
    }

    fn with_lifecycle_emits(mut self, topics: &[&str]) -> Self {
        if !topics.is_empty() {
            let mut cur = meta_str_vec(self.meta.get("lifecycle_emits"));
            extend_unique(&mut cur, to_string_vec(topics));
            self = self.with_meta_field("lifecycle_emits", serde_json::json!(cur));
        }
        self
    }

    fn with_emit_schemes(mut self, schemes: &[&str]) -> Self {
        let mut cur = meta_str_vec(self.meta.get("emit_schemes"));
        let before = cur.len();
        for s in schemes {
            let norm = normalize_scheme(s);
            if !norm.is_empty() {
                push_unique(&mut cur, norm);
            }
        }
        if cur.len() != before {
            self = self.with_meta_field("emit_schemes", serde_json::json!(cur));
        }
        self
    }

    fn with_scope(self, scope: EntityScope) -> Self {
        self.with_meta_field("scope", serde_json::json!(scope.as_str()))
    }

    fn func_contract(&self, default_scope: EntityScope) -> FuncContract {
        let plugin = self
            .meta
            .get("plugin")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("host")
            .to_string();
        let scope = self
            .meta
            .get("scope")
            .and_then(Value::as_str)
            .and_then(EntityScope::parse)
            .unwrap_or(default_scope);
        let tool_schema = self.meta.get("tool_schema").filter(|v| !v.is_null());
        let description = self
            .meta
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                tool_schema
                    .and_then(|s| s.get("description"))
                    .and_then(Value::as_str)
            })
            .unwrap_or_default()
            .to_string();
        let sk = self.meta.get("state_keys");
        let state_reads = meta_str_vec(sk.and_then(|v| v.get("reads").or_else(|| v.get("read"))));
        let state_writes =
            meta_str_vec(sk.and_then(|v| v.get("writes").or_else(|| v.get("write"))));
        FuncContract {
            name: self.name.clone(),
            plugin,
            scope,
            description,
            on: self.on.clone(),
            emits: meta_str_vec(self.meta.get("emits")),
            lifecycle_emits: meta_str_vec(self.meta.get("lifecycle_emits")),
            state_reads,
            state_writes,
            requires: meta_str_vec(self.meta.get("requires")),
            emit_schemes: meta_str_vec(self.meta.get("emit_schemes"))
                .into_iter()
                .map(|s| normalize_scheme(&s))
                .filter(|s| !s.is_empty())
                .collect(),
            priority: self.priority,
            is_tool: tool_schema.is_some(),
        }
    }
}

/// Group-level contract metadata recorded on a `core::Context` by an in-process
/// `core::Plugin::install` implementation. Also covers plugins that contribute
/// `Source`s, `RunDriver`s, or `on_emit` scheme handlers without any `Func`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginContractMeta {
    pub name: String,
    pub scope: EntityScope,
    #[serde(default)]
    pub kind: Option<PluginGroupKind>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub binary: String,
    #[serde(default)]
    pub requires: Vec<String>,
    #[serde(default)]
    pub emit_schemes: Vec<String>,
    #[serde(default)]
    pub on: Vec<String>,
    #[serde(default)]
    pub emits: Vec<String>,
    #[serde(default)]
    pub lifecycle_emits: Vec<String>,
    #[serde(default)]
    pub state_reads: Vec<String>,
    #[serde(default)]
    pub state_writes: Vec<String>,
    #[serde(default)]
    pub owned_tables: Vec<String>,
    #[serde(default)]
    pub read_tables: Vec<String>,
    #[serde(default)]
    pub write_tables: Vec<String>,
    #[serde(default)]
    pub config_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_schemas: BTreeMap<String, Value>,
}

impl PluginContractMeta {
    pub fn new(name: impl Into<String>, scope: EntityScope) -> Self {
        Self {
            name: name.into(),
            scope,
            ..Self::default()
        }
    }

    pub fn kind(mut self, kind: PluginGroupKind) -> Self {
        self.kind = Some(kind);
        self
    }

    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }

    pub fn description(mut self, desc: impl Into<String>) -> Self {
        self.description = desc.into();
        self
    }

    pub fn binary(mut self, binary: impl Into<String>) -> Self {
        self.binary = binary.into();
        self
    }

    pub fn requires(mut self, items: &[&str]) -> Self {
        extend_unique(&mut self.requires, to_string_vec(items));
        self
    }

    pub fn emit_schemes(mut self, schemes: &[&str]) -> Self {
        for s in schemes {
            let norm = normalize_scheme(s);
            if !norm.is_empty() {
                push_unique(&mut self.emit_schemes, norm);
            }
        }
        self
    }

    pub fn on(mut self, topics: &[&str]) -> Self {
        extend_unique(&mut self.on, to_string_vec(topics));
        self
    }

    pub fn emits(mut self, topics: &[&str]) -> Self {
        extend_unique(&mut self.emits, to_string_vec(topics));
        self
    }

    pub fn lifecycle_emits(mut self, topics: &[&str]) -> Self {
        extend_unique(&mut self.lifecycle_emits, to_string_vec(topics));
        self
    }

    pub fn state_reads(mut self, keys: &[&str]) -> Self {
        extend_unique(&mut self.state_reads, to_string_vec(keys));
        self
    }

    pub fn state_writes(mut self, keys: &[&str]) -> Self {
        extend_unique(&mut self.state_writes, to_string_vec(keys));
        self
    }

    pub fn owned_tables(mut self, tables: &[&str]) -> Self {
        extend_unique(&mut self.owned_tables, to_string_vec(tables));
        self
    }

    pub fn config_schema(mut self, schema: Value) -> Self {
        self.config_schema = Some(schema);
        self
    }

    pub fn event_schema(mut self, topic: impl Into<String>, schema: Value) -> Self {
        let t = topic.into().trim().to_string();
        if !t.is_empty() {
            self.event_schemas.insert(t, schema);
        }
        self
    }
}

#[derive(Debug, Clone, Default)]
struct RegisteredPluginContracts {
    groups: BTreeMap<(EntityScope, String), PluginContractMeta>,
}

/// Extension on `core::Context` to declare group-level `PluginContractMeta`
/// and atomically enable/disable every `Func` registered by a `core::Plugin`
/// group without mutating `core/`.
pub trait ContextContractExt {
    fn declare_plugin_contract(&mut self, meta: PluginContractMeta);
    fn declared_plugin_contracts(&self) -> Vec<PluginContractMeta>;
    fn set_plugin_group_enabled(&mut self, group: &str, enabled: bool) -> Result<bool, String>;
    fn set_plugin_groups_enabled(
        &mut self,
        groups: &[String],
        enabled: bool,
    ) -> Result<usize, String>;
    fn is_plugin_group_enabled(&self, group: &str) -> bool;
}

impl ContextContractExt for Context {
    fn declare_plugin_contract(&mut self, meta: PluginContractMeta) {
        let mut reg = self
            .extensions
            .get::<RegisteredPluginContracts>()
            .map(|arc| (*arc).clone())
            .unwrap_or_default();
        let key = (meta.scope, meta.name.clone());
        match reg.groups.get_mut(&key) {
            Some(existing) => {
                if existing.kind.is_none() {
                    existing.kind = meta.kind;
                }
                existing.pinned |= meta.pinned;
                if existing.description.is_empty() && !meta.description.is_empty() {
                    existing.description = meta.description;
                }
                if existing.binary.is_empty() && !meta.binary.is_empty() {
                    existing.binary = meta.binary;
                }
                extend_unique(&mut existing.requires, meta.requires);
                extend_unique(&mut existing.emit_schemes, meta.emit_schemes);
                extend_unique(&mut existing.on, meta.on);
                extend_unique(&mut existing.emits, meta.emits);
                extend_unique(&mut existing.lifecycle_emits, meta.lifecycle_emits);
                extend_unique(&mut existing.state_reads, meta.state_reads);
                extend_unique(&mut existing.state_writes, meta.state_writes);
                extend_unique(&mut existing.owned_tables, meta.owned_tables);
                extend_unique(&mut existing.read_tables, meta.read_tables);
                extend_unique(&mut existing.write_tables, meta.write_tables);
                if existing.config_schema.is_none() {
                    existing.config_schema = meta.config_schema;
                }
                for (k, v) in meta.event_schemas {
                    existing.event_schemas.entry(k).or_insert(v);
                }
            }
            None => {
                reg.groups.insert(key, meta);
            }
        }
        self.extensions.insert(reg);
    }

    fn declared_plugin_contracts(&self) -> Vec<PluginContractMeta> {
        self.extensions
            .get::<RegisteredPluginContracts>()
            .map(|r| r.groups.values().cloned().collect())
            .unwrap_or_default()
    }

    fn set_plugin_group_enabled(&mut self, group: &str, enabled: bool) -> Result<bool, String> {
        set_context_group_enabled(self, group, enabled)
    }

    fn set_plugin_groups_enabled(
        &mut self,
        groups: &[String],
        enabled: bool,
    ) -> Result<usize, String> {
        set_context_groups_enabled(self, groups, enabled)
    }

    fn is_plugin_group_enabled(&self, group: &str) -> bool {
        is_context_group_enabled(self, group)
    }
}

#[derive(Clone, Default)]
pub struct DisabledPluginGroups {
    pub parked: BTreeMap<String, Vec<Func>>,
}

fn func_plugin_name(f: &Func) -> &str {
    f.meta
        .get("plugin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("host")
}

fn is_context_group_enabled(ctx: &Context, group: &str) -> bool {
    let g = group.trim();
    !ctx.extensions
        .get::<DisabledPluginGroups>()
        .is_some_and(|d| d.parked.contains_key(g))
}

fn check_group_toggle_allowed(
    ctx: &Context,
    declared: &[PluginContractMeta],
    raw_group: &str,
    enabled: bool,
) -> Result<String, String> {
    let g = raw_group.trim();
    if g.is_empty() {
        return Err("plugin group name must not be empty".into());
    }
    if !enabled && declared.iter().any(|m| m.name == g && m.pinned) {
        return Err(format!("plugin group '{g}' is pinned and cannot be disabled"));
    }
    let known = ctx
        .extensions
        .get::<DisabledPluginGroups>()
        .is_some_and(|d| d.parked.contains_key(g))
        || declared.iter().any(|m| m.name == g)
        || ctx.installed_plugins().iter().any(|p| p == g)
        || ctx.funcs.iter().any(|f| func_plugin_name(f) == g);
    if !known {
        return Err(format!("plugin group '{g}' is not installed on this context"));
    }
    Ok(g.to_string())
}

fn set_context_group_enabled(
    ctx: &mut Context,
    group: &str,
    enabled: bool,
) -> Result<bool, String> {
    let declared = ctx.declared_plugin_contracts();
    let g = check_group_toggle_allowed(ctx, &declared, group, enabled)?;
    let mut state = ctx
        .extensions
        .get::<DisabledPluginGroups>()
        .map(|arc| (*arc).clone())
        .unwrap_or_default();

    if enabled {
        let Some(restored) = state.parked.remove(&g) else {
            return Ok(false);
        };
        for f in restored {
            ctx.func(f);
        }
        ctx.extensions.insert(state);
        Ok(true)
    } else {
        if state.parked.contains_key(&g) {
            return Ok(false);
        }
        let mut parked = Vec::new();
        let mut kept = Vec::with_capacity(ctx.funcs.len());
        for f in std::mem::take(&mut ctx.funcs) {
            if func_plugin_name(&f) == g {
                parked.push(f);
            } else {
                kept.push(f);
            }
        }
        ctx.funcs = kept;
        state.parked.insert(g, parked);
        ctx.extensions.insert(state);
        Ok(true)
    }
}

fn set_context_groups_enabled(
    ctx: &mut Context,
    groups: &[String],
    enabled: bool,
) -> Result<usize, String> {
    let declared = ctx.declared_plugin_contracts();
    let mut targets = Vec::with_capacity(groups.len());
    let mut seen = BTreeSet::new();
    for raw in groups {
        let g = check_group_toggle_allowed(ctx, &declared, raw, enabled)?;
        if seen.insert(g.clone()) {
            targets.push(g);
        }
    }
    let mut changed = 0usize;
    for g in targets {
        if set_context_group_enabled(ctx, &g, enabled)? {
            changed += 1;
        }
    }
    Ok(changed)
}

/// Matches an event subscription pattern against a concrete topic or pattern:
/// exact match, prefix glob `prefix.*`, suffix glob `*.suffix`, or `*` (all
/// non-`trace.*` topics, matching `core::matches_event_pattern`).
pub fn event_pattern_matches(pattern: &str, topic: &str) -> bool {
    let p = pattern.trim();
    let t = topic.trim();
    if p.is_empty() || t.is_empty() {
        return false;
    }
    if p == "*" {
        return !t.starts_with("trace.");
    }
    if p == t {
        return true;
    }
    if let Some(prefix) = p.strip_suffix(".*") {
        return t.strip_prefix(prefix).is_some_and(|r| r.starts_with('.'));
    }
    p.strip_prefix("*.")
        .and_then(|suffix| t.strip_suffix(suffix))
        .is_some_and(|r| r.ends_with('.'))
}

/// Canonical non-blocking trace event topic emitted when a `Func` with an
/// explicit `emits` / `PluginContractMeta` declaration emits an undeclared
/// domain event at runtime (observed via `trace.callback`, 0 `core/` edits).
pub const TRACE_CONTRACT_UNDECLARED_EMIT: &str = "trace.contract.undeclared_emit";

/// Inspects a `trace.callback` payload against `ctx`'s declared contracts and
/// returns one structured warning JSON object per undeclared domain event
/// emitted by the invoked `Func`. Never fails or blocks execution.
pub fn detect_undeclared_emits_in_callback(
    ctx: &Context,
    trace_callback_payload: &Value,
) -> Vec<Value> {
    detect_undeclared_emits_in_callback_scoped(ctx, EntityScope::Agent, trace_callback_payload)
}

/// Scope-aware variant of [`detect_undeclared_emits_in_callback`] resolving un-annotated `Func`s
/// against `default_scope` and matching [`PluginContractMeta`] by `(scope, name)`.
pub fn detect_undeclared_emits_in_callback_scoped(
    ctx: &Context,
    default_scope: EntityScope,
    trace_callback_payload: &Value,
) -> Vec<Value> {
    let emitted = match trace_callback_payload
        .get("output")
        .and_then(|o| o.get("Ok"))
        .and_then(|ok| ok.get("emit"))
        .and_then(Value::as_array)
    {
        Some(arr) if !arr.is_empty() => arr,
        _ => return Vec::new(),
    };
    let Some(func_name) = trace_callback_payload
        .get("input")
        .and_then(|i| i.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Vec::new();
    };
    let Some(func) = ctx.funcs.iter().find(|f| f.name == func_name) else {
        return Vec::new();
    };
    let fc = func.func_contract(default_scope);
    let func_has_explicit_decl =
        func.meta.get("emits").is_some() || func.meta.get("lifecycle_emits").is_some();
    let group_decl = ctx
        .declared_plugin_contracts()
        .into_iter()
        .find(|m| m.name == fc.plugin && m.scope == fc.scope);
    if !func_has_explicit_decl && group_decl.is_none() {
        return Vec::new();
    }
    let mut declared: Vec<String> = fc.emits;
    extend_unique(&mut declared, fc.lifecycle_emits);
    if let Some(gd) = group_decl {
        extend_unique(&mut declared, gd.emits);
        extend_unique(&mut declared, gd.lifecycle_emits);
    }
    let trigger = trace_callback_payload
        .get("input")
        .and_then(|i| i.get("event"))
        .and_then(|e| e.get("kind"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let mut warnings = Vec::new();
    for ev in emitted {
        let Some(kind) = ev
            .get("kind")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|k| !k.is_empty())
        else {
            continue;
        };
        if kind.starts_with("trace.")
            || KERNEL_EVENT_TOPICS
                .iter()
                .any(|k| event_pattern_matches(k, kind))
        {
            continue;
        }
        if declared.iter().any(|pat| event_pattern_matches(pat, kind)) {
            continue;
        }
        let target = format!("{}:{func_name}", fc.plugin);
        warnings.push(serde_json::json!({
            "plugin": fc.plugin,
            "func": func_name,
            "event": kind,
            "trigger": trigger,
            "declared_emits": declared,
            "message": format!(
                "{target} emitted undeclared event '{kind}' (declared: [{}])",
                declared.join(", ")
            ),
        }));
    }
    warnings
}

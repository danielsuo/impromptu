//! Tool metadata extensions ([`FuncToolExt`], [`ContextToolExt`]), authorization hooks, and
//! parallel checked tool execution extracted from `impromptu_core`.

use crate::install_host_hooks;
use crate::turn::{
    output_to_tool_text, schema_for, ContextTurnExt, DoorClass, OutputTurnExt, StatePatch,
    ToolCall, ToolResult, TurnState,
};
use impromptu_core::{
    lock_or_recover, Context, Event, EventQueue, Func, Input, Output, Preempted, RefFut, StateFn,
    TraceRecord,
};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub const META_TOOL_SCHEMA: &str = "tool_schema";
pub const META_DOOR: &str = "door";
pub const META_UI_RENDERER: &str = "ui_renderer";
pub const META_STREAM_COALESCE: &str = "stream_coalesce";

#[derive(Default)]
struct NestedSideEffectsInner {
    tainted: bool,
    state_patch: BTreeMap<String, Option<Value>>,
    emit: Vec<Event>,
}

/// Side-effect accumulator attached to child tool snapshots during
/// [`ContextToolExt::invoke_tools_checked`] so nested tool executions propagate monotonic
/// `tainted`, `state_patch`, and emitted events even when the outer tool errors or is cancelled.
#[derive(Default)]
pub struct NestedSideEffects {
    inner: Mutex<NestedSideEffectsInner>,
}

impl NestedSideEffects {
    pub fn record(
        &self,
        tainted: bool,
        state_patch: BTreeMap<String, Option<Value>>,
        emit: Vec<Event>,
    ) {
        let mut g = lock_or_recover(&self.inner);
        g.tainted |= tainted;
        g.state_patch.extend(state_patch);
        g.emit.extend(emit);
    }

    pub fn take_as_output(&self) -> Option<Output> {
        let mut g = lock_or_recover(&self.inner);
        let tainted = std::mem::take(&mut g.tainted);
        let state_patch = std::mem::take(&mut g.state_patch);
        let emit = std::mem::take(&mut g.emit);
        if !tainted && state_patch.is_empty() && emit.is_empty() {
            return None;
        }
        let mut out = Output { state_patch, emit, ..Default::default() };
        if tainted {
            out = out.with_patch(StatePatch { tainted: Some(true), ..Default::default() });
        }
        Some(out)
    }
}

/// Optional tool `ui_renderer` resolver hook stored in [`Context::extensions`].
pub trait UiRendererHook: Send + Sync {
    fn resolve<'a>(
        &self,
        name: &str,
        declared: Option<&str>,
        lookup: &mut dyn FnMut(&str) -> Option<&'a str>,
    ) -> Option<String>;
}

/// Optional tool-authorization hook stored in [`Context::extensions`].
pub trait ToolAuthorizer: Send + Sync {
    fn filter_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>>;

    /// Returns the prefix-stable subset of authorized tools exposed directly in top-level model
    /// `tool_specs` (defaults to [`ToolAuthorizer::filter_tool_names`]). Authorizers that defer
    /// secondary tools behind lazy discovery keep them in `filter_tool_names` (so `codemode`
    /// `tool_search` / `tool_execute` can discover and invoke them) while omitting them here.
    fn filter_visible_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        self.filter_tool_names(state, doors)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>>;

    /// Side-effect-free preflight authorization check (defaults to [`ToolAuthorizer::check_call`];
    /// implementations with interactive confirmation hooks override this to skip prompting).
    fn check_call_dry_run<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        self.check_call(state, call, door)
    }
}

/// Baseline fail-closed [`ToolAuthorizer`] restricting tainted turns to `Read` tools +
/// `return_output` when no richer `ToolPolicy` plugin is installed.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultTaintAuthorizer;

impl ToolAuthorizer for DefaultTaintAuthorizer {
    fn filter_tool_names(
        &self,
        state: &TurnState,
        doors: &BTreeMap<String, DoorClass>,
    ) -> Option<Vec<String>> {
        if !state.tainted {
            return None;
        }
        let allow = if state.tool_specs.is_empty() {
            doors
                .iter()
                .filter(|(n, d)| *n == "return_output" || **d == DoorClass::Read)
                .map(|(n, _)| n.clone())
                .collect()
        } else {
            state
                .tool_specs
                .iter()
                .filter_map(|t| t["name"].as_str())
                .filter(|n| {
                    *n == "return_output"
                        || doors.get(*n).copied().unwrap_or_default() == DoorClass::Read
                })
                .map(str::to_string)
                .collect()
        };
        Some(allow)
    }

    fn check_call<'a>(
        &'a self,
        state: &'a TurnState,
        call: &'a ToolCall,
        door: DoorClass,
    ) -> RefFut<'a, Result<(), String>> {
        Box::pin(async move {
            if state.tainted && door != DoorClass::Read && call.name != "return_output" {
                Err(format!(
                    "tainted turn restricts '{}' ({}) to read-only tools",
                    call.name,
                    door.as_str()
                ))
            } else {
                Ok(())
            }
        })
    }
}

/// Allow/deny tool name patterns returned by [`RolePolicyHook::load_and_install_role_policy`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleToolFilter {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

/// Optional host hook stored in [`Context::extensions`] that loads and installs a role-scoped
/// [`ToolAuthorizer`] onto a forked child `Context` without coupling `plugins/swarm` to
/// `plugins/services`.
pub trait RolePolicyHook: Send + Sync {
    fn load_and_install_role_policy(
        &self,
        child_ctx: &mut Context,
        config_path: Option<&Path>,
        role: Option<&str>,
    ) -> Result<Option<RoleToolFilter>, String>;
}

fn parse_char_class(pat: &[char], idx: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = idx + 1;
    if i >= pat.len() {
        return None;
    }
    let negate = matches!(pat[i], '!' | '^');
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < pat.len() {
        if pat[i] == ']' && !first {
            return Some((matched ^ negate, i + 1));
        }
        first = false;
        let lo = pat[i];
        if i + 2 < pat.len() && pat[i + 1] == '-' && pat[i + 2] != ']' {
            let hi = pat[i + 2];
            if lo <= ch && ch <= hi {
                matched = true;
            }
            i += 3;
        } else {
            if ch == lo {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

fn glob_match_chars(pat: &[char], text: &[char], depth: usize) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < text.len() {
        // Zero-or-more path-segment globstar `**/` at a segment boundary.
        if depth < 16
            && pat[pi..].starts_with(&['*', '*', '/'])
            && (pi == 0 || pat[pi - 1] == '/')
            && (ti == 0 || text[ti - 1] == '/')
        {
            let mut next_pi = pi + 3;
            while pat[next_pi..].starts_with(&['*', '*', '/']) {
                next_pi += 3;
            }
            if glob_match_chars(&pat[next_pi..], &text[ti..], depth + 1) {
                return true;
            }
        }
        if pi < pat.len() && pat[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < pat.len() && pat[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '[' {
            if let Some((ok, next_pi)) = parse_char_class(pat, pi, text[ti]) {
                if ok {
                    pi = next_pi;
                    ti += 1;
                    continue;
                }
            }
            if let Some(sp) = star_pi {
                star_ti += 1;
                ti = star_ti;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if pi < pat.len() && pat[pi] == text[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    loop {
        if depth < 16
            && pat[pi..].starts_with(&['*', '*', '/'])
            && (pi == 0 || pat[pi - 1] == '/')
            && (ti == 0 || text[ti - 1] == '/')
        {
            pi += 3;
            continue;
        }
        if pi < pat.len() && pat[pi] == '*' {
            pi += 1;
            continue;
        }
        break;
    }
    pi == pat.len()
}

fn find_top_level_brace_group(pat: &str) -> Option<(usize, usize, Vec<&str>)> {
    let bytes = pat.as_bytes();
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        match bytes[i] {
            b'[' if !in_class => in_class = true,
            b']' if in_class => in_class = false,
            b'{' if !in_class => {
                let start = i;
                let mut depth = 1usize;
                let mut j = i + 1;
                let mut cls = false;
                let mut opts = Vec::new();
                let mut opt_start = i + 1;
                while j < bytes.len() {
                    match bytes[j] {
                        b'[' if !cls => cls = true,
                        b']' if cls => cls = false,
                        b'{' if !cls => depth += 1,
                        b',' if !cls && depth == 1 => {
                            opts.push(&pat[opt_start..j]);
                            opt_start = j + 1;
                        }
                        b'}' if !cls => {
                            depth -= 1;
                            if depth == 0 {
                                opts.push(&pat[opt_start..j]);
                                return Some((start, j, opts));
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                return None;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn glob_match_depth(glob: &str, text: &str, depth: usize, budget: &mut usize) -> bool {
    if depth < 16 && *budget > 0 {
        if let Some((open, close, opts)) = find_top_level_brace_group(glob) {
            if opts.len() > 1 {
                let prefix = &glob[..open];
                let suffix = &glob[close + 1..];
                return opts.into_iter().any(|opt| {
                    if *budget == 0 {
                        return false;
                    }
                    *budget -= 1;
                    let expanded = format!("{prefix}{opt}{suffix}");
                    glob_match_depth(&expanded, text, depth + 1, budget)
                });
            }
        }
    }
    let p: Vec<char> = glob.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_match_chars(&p, &t, 0)
}

/// Returns `true` when `glob` matches `text` (`*`, `?`, `[...]`, zero-segment `**/`, and `{a,b}`).
pub fn glob_match(glob: &str, text: &str) -> bool {
    let mut budget = 256usize;
    glob_match_depth(glob, text, 0, &mut budget)
}

/// Returns `true` when `patterns` is empty or at least one glob pattern matches `tool`.
pub fn allows_tool_patterns(patterns: &[String], tool: &str) -> bool {
    patterns.is_empty()
        || patterns.iter().any(|p| glob_match(p.trim_matches(['"', '\'', ' ']), tool))
}

/// Tool schema, [`DoorClass`], UI renderer, and stream-coalescing metadata over [`Func::meta`].
pub trait FuncToolExt: Sized {
    fn tool<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value,
        f: impl Fn(Input) -> Fut + Send + Sync + 'static,
    ) -> Func;

    fn tool_with_state<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value,
        f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> Func;

    fn tool_typed<
        T: JsonSchema + DeserializeOwned + Send + 'static,
        F: Fn(T, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    >(
        name: &str,
        desc: &str,
        f: F,
    ) -> Func;

    fn tool_typed_with_door<
        T: JsonSchema + DeserializeOwned + Send + 'static,
        F: Fn(T, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    >(
        name: &str,
        desc: &str,
        door: DoorClass,
        f: F,
    ) -> Func;

    /// Like [`FuncToolExt::tool_typed_with_door`], while defaulting top-level `Value::Null`
    /// argument payloads to `T::default()` via [`parse_null_default`].
    fn tool_typed_null_safe_with_door<
        T: JsonSchema + DeserializeOwned + Default + Send + 'static,
        F: Fn(T, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    >(
        name: &str,
        desc: &str,
        door: DoorClass,
        f: F,
    ) -> Func;

    fn with_door(self, door: DoorClass) -> Self;
    fn with_ui_renderer(self, renderer: impl Into<String>) -> Self;
    fn with_stream_coalesce(self, coalesce: bool) -> Self;
    fn tool_schema(&self) -> Option<&Value>;
    fn is_tool(&self) -> bool;
    fn door(&self) -> DoorClass;
    fn ui_renderer(&self) -> Option<&str>;
    fn stream_coalesce(&self) -> bool;
}

/// Parses a `serde_json::Value` into `T`, mapping top-level `Value::Null` to `T::default()`.
pub fn parse_null_default<T: DeserializeOwned + Default>(value: Value) -> Result<T, String> {
    if value.is_null() {
        return Ok(T::default());
    }
    serde_json::from_value(value).map_err(|e| e.to_string())
}

fn build_typed_tool<
    T: JsonSchema + Send + 'static,
    F: Fn(T, Input) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Output, String>> + Send + 'static,
>(
    name: &str,
    desc: &str,
    door: DoorClass,
    parse: fn(&Input) -> Result<T, String>,
    f: F,
) -> Func {
    let (tn, f) = (name.to_string(), Arc::new(f));
    let spec = json!({"name": name, "description": desc, "parameters": schema_for::<T>()});
    Func::tool(spec, move |i| {
        let (f, tn) = (Arc::clone(&f), tn.clone());
        async move {
            let parsed = parse(&i).map_err(|e| format!("Invalid arguments for '{tn}': {e}"))?;
            f(parsed, i).await
        }
    })
    .with_door(door)
}

impl FuncToolExt for Func {
    fn tool<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value,
        f: impl Fn(Input) -> Fut + Send + Sync + 'static,
    ) -> Func {
        Self::tool_with_state(schema, move |i, _| f(i))
    }

    fn tool_with_state<Fut: Future<Output = Result<Output, String>> + Send + 'static>(
        schema: Value,
        f: impl Fn(Input, Option<StateFn>) -> Fut + Send + Sync + 'static,
    ) -> Func {
        let name = schema["name"].as_str().unwrap_or("").to_string();
        let meta = json!({ META_TOOL_SCHEMA: schema, META_DOOR: DoorClass::TwoWay.as_str() });
        Func::new(
            name,
            std::iter::empty::<&str>(),
            meta,
            Arc::new(move |i, s| Box::pin(f(i, s))),
        )
    }

    fn tool_typed<
        T: JsonSchema + DeserializeOwned + Send + 'static,
        F: Fn(T, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    >(
        name: &str,
        desc: &str,
        f: F,
    ) -> Func {
        Self::tool_typed_with_door(name, desc, DoorClass::TwoWay, f)
    }

    fn tool_typed_with_door<
        T: JsonSchema + DeserializeOwned + Send + 'static,
        F: Fn(T, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    >(
        name: &str,
        desc: &str,
        door: DoorClass,
        f: F,
    ) -> Func {
        build_typed_tool(name, desc, door, |i| i.parse(), f)
    }

    fn tool_typed_null_safe_with_door<
        T: JsonSchema + DeserializeOwned + Default + Send + 'static,
        F: Fn(T, Input) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Output, String>> + Send + 'static,
    >(
        name: &str,
        desc: &str,
        door: DoorClass,
        f: F,
    ) -> Func {
        build_typed_tool(name, desc, door, |i| parse_null_default(i.event.payload.clone()), f)
    }

    fn with_door(self, door: DoorClass) -> Self {
        self.with_meta_field(META_DOOR, json!(door.as_str()))
    }

    fn with_ui_renderer(mut self, renderer: impl Into<String>) -> Self {
        let s = renderer.into();
        let trimmed = s.trim();
        if trimmed.is_empty() {
            if let Some(obj) = self.meta.as_object_mut() {
                obj.remove(META_UI_RENDERER);
            }
            self
        } else {
            self.with_meta_field(META_UI_RENDERER, json!(trimmed))
        }
    }

    fn with_stream_coalesce(self, coalesce: bool) -> Self {
        self.with_meta_field(META_STREAM_COALESCE, json!(coalesce))
    }

    fn tool_schema(&self) -> Option<&Value> {
        self.meta.get(META_TOOL_SCHEMA).filter(|v| !v.is_null())
    }

    fn is_tool(&self) -> bool {
        self.tool_schema().is_some()
    }

    fn door(&self) -> DoorClass {
        self.meta
            .get(META_DOOR)
            .and_then(|v| serde_json::from_value::<DoorClass>(v.clone()).ok())
            .unwrap_or_default()
    }

    fn ui_renderer(&self) -> Option<&str> {
        self.meta.get(META_UI_RENDERER).and_then(Value::as_str).filter(|s| !s.is_empty())
    }

    fn stream_coalesce(&self) -> bool {
        self.meta.get(META_STREAM_COALESCE).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// Sorts and deduplicates `tool_specs` deterministically by tool name (`BTreeMap`) so serialized
/// prompt tool declarations remain byte-identical across plugin discovery and registration orders.
pub fn sort_tool_specs(specs: &mut Vec<Value>) {
    let mut ordered: BTreeMap<String, Value> = BTreeMap::new();
    let mut unnamed = Vec::new();
    for spec in specs.drain(..) {
        match spec["name"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => {
                ordered.insert(name.to_string(), spec);
            }
            None => unnamed.push(spec),
        }
    }
    specs.extend(ordered.into_values());
    specs.extend(unnamed);
}

/// Tool registration, policy enforcement, and parallel checked execution.
pub trait ContextToolExt {
    fn tool(&mut self, func: Func) -> &mut Self;
    fn tool_doors(&self) -> BTreeMap<String, DoorClass>;
    fn base_tool_specs(&self) -> Vec<Value>;
    fn authorized_tool_names(&self) -> Option<Vec<String>>;
    fn visible_tool_names(&self) -> Option<Vec<String>>;
    fn apply_tool_policy_now(&mut self);
    fn take_nested_effects(&mut self) -> Option<Arc<NestedSideEffects>>;
    fn invoke_tools_checked<'a>(
        &'a mut self,
        calls: Vec<ToolCall>,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<Vec<ToolResult>, Preempted>>;
    fn invoke_tool_checked<'a>(
        &'a mut self,
        call: ToolCall,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<ToolResult, Preempted>>;
}

impl ContextToolExt for Context {
    fn tool(&mut self, func: Func) -> &mut Self {
        install_host_hooks(self);
        if let Some(spec) = func.tool_schema().filter(|_| !func.name.is_empty()).cloned() {
            let fname = func.name.clone();
            self.funcs.retain(|f| !f.is_tool() || f.name != fname);
            let mut st = self
                .extensions
                .get::<TurnState>()
                .map(|s| (*s).clone())
                .unwrap_or_default();
            st.tool_specs.retain(|v| v["name"].as_str() != Some(fname.as_str()));
            st.tool_specs.push(spec);
            sort_tool_specs(&mut st.tool_specs);
            self.extensions.insert(st);
        }
        self.func(func)
    }

    fn tool_doors(&self) -> BTreeMap<String, DoorClass> {
        self.funcs
            .iter()
            .filter(|f| f.is_tool() && !f.name.is_empty())
            .map(|f| (f.name.clone(), f.door()))
            .collect()
    }

    fn base_tool_specs(&self) -> Vec<Value> {
        let mut specs: Vec<Value> =
            self.funcs.iter().filter_map(|f| f.tool_schema().cloned()).collect();
        sort_tool_specs(&mut specs);
        specs
    }

    fn authorized_tool_names(&self) -> Option<Vec<String>> {
        let doors = self.tool_doors();
        let st = self.turn_state();
        if let Some(auth) = self.extensions.get::<Arc<dyn ToolAuthorizer>>() {
            auth.filter_tool_names(&st, &doors)
        } else if st.tainted {
            let allow = if st.tool_specs.is_empty() {
                self.funcs
                    .iter()
                    .filter(|f| f.is_tool() && !f.name.is_empty())
                    .filter(|f| f.name == "return_output" || f.door() == DoorClass::Read)
                    .map(|f| f.name.clone())
                    .collect()
            } else {
                st.tool_specs
                    .iter()
                    .filter_map(|t| t["name"].as_str())
                    .filter(|n| {
                        *n == "return_output"
                            || doors.get(*n).copied().unwrap_or_default() == DoorClass::Read
                    })
                    .map(str::to_string)
                    .collect()
            };
            Some(allow)
        } else {
            None
        }
    }

    fn visible_tool_names(&self) -> Option<Vec<String>> {
        let doors = self.tool_doors();
        let st = self.turn_state();
        if let Some(auth) = self.extensions.get::<Arc<dyn ToolAuthorizer>>() {
            auth.filter_visible_tool_names(&st, &doors)
        } else {
            self.authorized_tool_names()
        }
    }

    fn apply_tool_policy_now(&mut self) {
        if self.turn_state().preserve_wire_tool_specs {
            return;
        }
        if let Some(allow) = self.visible_tool_names() {
            self.update_turn_state(|st| {
                st.apply_patch(StatePatch { allow_tools: Some(allow), ..Default::default() });
            });
        }
    }

    fn take_nested_effects(&mut self) -> Option<Arc<NestedSideEffects>> {
        self.extensions.remove::<Arc<NestedSideEffects>>().map(|e| Arc::clone(&*e))
    }

    fn invoke_tools_checked<'a>(
        &'a mut self,
        calls: Vec<ToolCall>,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<Vec<ToolResult>, Preempted>> {
        Box::pin(async move {
            install_host_hooks(self);
            if !self.has_state() {
                self.enable_memory_state();
            }
            let (mut slots, mut set, mut panicked) =
                (vec![None; calls.len()], JoinSet::new(), false);
            let nested_effects = Arc::new(NestedSideEffects::default());
            let mut batch = ToolInvokeBatch { q, stop, nested_effects: &nested_effects, set: &mut set };
            for (idx, call) in calls.iter().enumerate() {
                if let Some(slot) = authorize_and_prepare_tool(self, idx, call, turn, &mut batch).await {
                    slots[idx] = Some(slot);
                }
            }
            let join_outcome: Result<(), Preempted> = async {
                while let Some(res) = self.race_preempt(q, stop, set.join_next()).await? {
                    match res {
                        Ok((i, ms, o, ui)) => slots[i] = Some((ms, o, false, ui)),
                        Err(e) if e.is_panic() => panicked = true,
                        _ => {}
                    }
                }
                Ok(())
            }
            .await;
            if let Some(eff) = nested_effects.take_as_output() {
                let _ = self.apply_turn_output(eff, q).await;
            }
            join_outcome?;
            let cerr = if panicked { "tool worker panicked" } else { "tool task cancelled" };
            let mut results = Vec::with_capacity(calls.len());
            for (idx, call) in calls.into_iter().enumerate() {
                let slot = slots[idx].take().unwrap_or((0, Err(cerr.into()), false, None));
                results.push(finalize_tool_slot(self, call, slot, turn, step, q, stop).await);
            }
            Ok(results)
        })
    }

    fn invoke_tool_checked<'a>(
        &'a mut self,
        call: ToolCall,
        turn: u64,
        step: u64,
        q: &'a EventQueue,
        stop: &'a CancellationToken,
    ) -> RefFut<'a, Result<ToolResult, Preempted>> {
        Box::pin(async move {
            let mut results = self.invoke_tools_checked(vec![call], turn, step, q, stop).await?;
            Ok(results.pop().expect("single tool invocation yields one ToolResult"))
        })
    }
}

type ToolSlot = (u64, Result<Output, String>, bool, Option<String>);
type ToolJoinItem = (usize, u64, Result<Output, String>, Option<String>);

struct ToolInvokeBatch<'a> {
    q: &'a EventQueue,
    stop: &'a CancellationToken,
    nested_effects: &'a Arc<NestedSideEffects>,
    set: &'a mut JoinSet<ToolJoinItem>,
}

fn resolve_call_ui_renderer(ctx: &Context, name: &str, declared_ui: Option<&str>) -> Option<String> {
    if let Some(ui_hook) = ctx.extensions.get::<Arc<dyn UiRendererHook>>() {
        let mut lookup = |target: &str| {
            ctx.funcs
                .iter()
                .find(|f| f.is_tool() && f.name == target)
                .and_then(FuncToolExt::ui_renderer)
        };
        ui_hook.resolve(name, declared_ui, &mut lookup)
    } else {
        declared_ui.map(str::to_string)
    }
}

async fn authorize_and_prepare_tool(
    ctx: &mut Context,
    idx: usize,
    call: &ToolCall,
    turn: u64,
    batch: &mut ToolInvokeBatch<'_>,
) -> Option<ToolSlot> {
    let found = ctx.funcs.iter().find(|f| f.is_tool() && f.name == call.name).cloned();
    let door = found.as_ref().map_or(DoorClass::TwoWay, FuncToolExt::door);
    let ui_renderer =
        resolve_call_ui_renderer(ctx, &call.name, found.as_ref().and_then(FuncToolExt::ui_renderer));
    let mut call_pl = json!(call);
    if let Some(ref ui) = ui_renderer {
        call_pl["ui_renderer"] = json!(ui);
    }
    let st = ctx.turn_state();
    let auth_res = if let Some(auth) = ctx.extensions.get::<Arc<dyn ToolAuthorizer>>() {
        auth.check_call(&st, call, door).await
    } else if st.tainted && door != DoorClass::Read && call.name != "return_output" {
        Err(format!("tainted turn restricts '{}' ({}) to read-only tools", call.name, door.as_str()))
    } else {
        Ok(())
    };
    if let Err(r) = auth_res {
        return Some((0, Err(r), true, ui_renderer));
    }
    if let Err((_, r)) =
        ctx.dispatch_turn_event(Event::new("tool.call", call_pl), turn, batch.q, batch.stop).await
    {
        return Some((0, Err(r), true, ui_renderer));
    }
    if let Some(f) = found {
        let mut child = (*ctx.light_snapshot(batch.stop)).clone();
        child.cancel = batch.stop.child_token();
        child.extensions.insert(Arc::clone(batch.nested_effects));
        let snap = Arc::new(child);
        let inp = Input::new(&call.name, Event::new("tool.invoke", call.args.clone()), turn)
            .with_ctx(snap);
        let state = ctx.state_fn();
        batch.set.spawn(async move {
            let s = Instant::now();
            let out = f.invoke(inp, state).await;
            (idx, s.elapsed().as_millis() as u64, out, ui_renderer)
        });
        None
    } else {
        Some((0, Err(format!("unknown tool '{}'", call.name)), false, ui_renderer))
    }
}

async fn finalize_tool_slot(
    ctx: &mut Context,
    call: ToolCall,
    slot: ToolSlot,
    turn: u64,
    step: u64,
    q: &EventQueue,
    stop: &CancellationToken,
) -> ToolResult {
    let (ms, raw, denied, ui_renderer) = slot;
    let mut parts = Vec::new();
    let output = match raw {
        Ok(mut o) => {
            parts = o.parts();
            let val = std::mem::take(&mut o.value);
            match ctx.apply_turn_output(o, q).await {
                Ok(_) => Ok(output_to_tool_text(val)),
                Err(e) => Err(e),
            }
        }
        Err(e) => Err(e),
    };
    let mut res = ToolResult { id: call.id.clone(), name: call.name.clone(), output, parts };
    if denied {
        return res;
    }
    ctx.emit_trace_event(
        q,
        stop,
        TraceRecord {
            kind: "tool",
            seq: turn,
            input: json!(&call),
            output: json!(&res),
            ms,
        },
    )
    .await;
    let mut pl = json!({
        "turn": turn,
        "step": step,
        "ms": ms,
        "ok": res.output.is_ok(),
        "call": call,
        "result": &res,
    });
    if let Some(ref ui) = ui_renderer {
        pl["ui_renderer"] = json!(ui);
    }
    let mut staged_res = res.clone();
    if ctx
        .dispatch_turn_event_with(Event::new("tool.done", pl), turn, q, stop, |ev, o| {
            let out_parts = o.parts();
            let txt = o.as_text();
            if txt.is_some() || !out_parts.is_empty() {
                if let Some(t) = txt {
                    staged_res.output =
                        if staged_res.output.is_ok() { Ok(t.to_string()) } else { Err(t.to_string()) };
                }
                if !out_parts.is_empty() {
                    staged_res.parts = out_parts;
                }
                ev.payload["result"] = json!(&staged_res);
            }
        })
        .await
        .is_ok()
    {
        res = staged_res;
    }
    res
}

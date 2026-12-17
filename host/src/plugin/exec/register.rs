use super::prepare::filter_spec;
use super::reload::{InstalledPluginSpecs, LivePluginSlot};
use super::{
    merge_extra_env, ExecPlugins, PreparedPlugin, OOP_LAYOUTS_KEY, OOP_PLUGINS_KEY,
    OOP_WIDGETS_KEY,
};
use super::super::runtime::{
    extend_state_array, inject_bundled_skills, register_callback, register_lazy_skill_hook,
    register_tool_proxy,
};
use super::super::supervisor::{EmitInbox, PluginChildHandle};
use super::super::{CallbackMode, Capability};
use crate::{Context, Func, Output};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl crate::Plugin for ExecPlugins {
    fn name(&self) -> &str {
        "exec_plugins"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if self.installed.swap(true, Ordering::AcqRel) {
            return Err("ExecPlugins already registered on a Context".into());
        }
        self.register_inner(ctx)
    }
}

fn prepare_unprepared_specs(exec: &ExecPlugins, is_subagent: bool) -> Result<Vec<PreparedPlugin>, String> {
    let taken = std::mem::take(&mut *crate::lock_or_recover(&exec.prepared));
    if !taken.is_empty() {
        return Ok(taken);
    }
    exec.validated_enabled_specs(is_subagent)?
        .into_iter()
        .map(|mut s| {
            merge_extra_env(&mut s, &exec.extra_env);
            filter_spec(s, None, EmitInbox::default(), exec.store_bridge.as_deref(), true)
        })
        .collect::<Result<Vec<_>, String>>()
}

fn install_prepared_plugin(
    exec: &ExecPlugins,
    ctx: &mut Context,
    mut p: PreparedPlugin,
    active_handles: &mut Vec<Arc<PluginChildHandle>>,
) -> (Vec<super::super::WidgetDescriptor>, Vec<super::super::LayoutDescriptor>, Value) {
    inject_bundled_skills(ctx, &p.skill_paths, &p.skills);
    register_lazy_skill_hook(ctx, &p);

    let tb = if p.spec.allowed.allows(Capability::ToolsInvoke) {
        Some(exec.context_tool_bridge.clone())
    } else {
        None
    };
    for t in &p.tools {
        if let Err(e) = register_tool_proxy(ctx, &p, t, tb.clone()) {
            p.denied.push(e);
        }
    }
    for cb in p.callbacks.iter().chain(p.reloadable_callbacks.iter()) {
        register_callback(ctx, &p, cb);
    }

    let allow_sub = p.spec.allow_in_subagent;
    let has_child = p.handle.is_some();
    let keep_source_open = has_child
        && p.spec.allowed.allows(Capability::EventsEmit)
        && (p.spec.emit_allow.is_empty() || p.spec.emit_allow.iter().any(|k| k != "io.stdout"));
    if let Some(h) = p.handle.clone() {
        crate::lock_or_recover(&exec.reload_handle.slots).push(LivePluginSlot {
            spec: p.spec.clone(),
            handle: h.clone(),
            live_config: Arc::new(std::sync::Mutex::new(p.spec.config.clone())),
            live_groups: p.live_groups.clone(),
        });
        active_handles.push(h);
    }
    if has_child || p.callbacks.iter().any(|c| c.mode == CallbackMode::Async) {
        p.inbox.set_router(ctx.emit_router().clone());
        let inbox = p.inbox.clone();
        ctx.source_with_ctx(move |ac, sink, stop| {
            let inbox = inbox.clone();
            let router = ac.emit_router().clone();
            let trusted = crate::ContextTurnExt::trusted(ac);
            let ok = allow_sub || !trusted.contains_key("spawn_id");
            let oneshot_spawn = trusted.get("spawn_scope").is_some_and(|v| !v.is_null());
            async move {
                if !ok {
                    return;
                }
                inbox.attach_with_router(sink, router);
                if keep_source_open && !oneshot_spawn {
                    stop.cancelled().await;
                }
            }
        });
    }

    let summary = json!({
        "name": p.spec.name,
        "version": p.spec.version,
        "granted": p.spec.allowed.as_strings(),
        "denied": p.denied,
        "tools": p.tools.iter().map(|t| &t.name).collect::<Vec<_>>(),
        "callbacks": p.callbacks.len(),
        "skills": p.skills.len() + p.skill_paths.len(),
        "widgets": p.widgets.len(),
        "layouts": p.layouts.len(),
        "tables": p.tables.iter().map(|t| &t.name).collect::<Vec<_>>(),
        "models": p.models.iter().map(|m| &m.name).collect::<Vec<_>>(),
        "child_active": has_child,
    });
    (p.widgets, p.layouts, summary)
}

fn install_oop_reap_hook(ctx: &mut Context, active_handles: Vec<Arc<PluginChildHandle>>) {
    if active_handles.is_empty() {
        return;
    }
    let owner_spawn_id = crate::ContextTurnExt::trusted(ctx)
        .get("spawn_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let handles = Arc::new(active_handles);
    ctx.func(
        Func::on("oop.reap", ["app.shutdown"], move |inp, _| {
            let handles = handles.clone();
            let owner_spawn_id = owner_spawn_id.clone();
            async move {
                if inp.ctx().is_some_and(|c| {
                    let trusted = crate::ContextTurnExt::trusted(c);
                    let foreign_spawn = match owner_spawn_id.as_deref() {
                        None => trusted.contains_key("spawn_id"),
                        Some(owner) => {
                            trusted.get("spawn_id").and_then(Value::as_str) != Some(owner)
                        }
                    };
                    foreign_spawn
                        || trusted.get("persist_oop_plugins").and_then(Value::as_bool)
                            == Some(true)
                        || trusted.get("spawn_scope").is_some_and(|v| !v.is_null())
                }) {
                    return Ok(Output::default());
                }
                for h in handles.iter() {
                    h.shutdown().await;
                }
                Ok(Output::default())
            }
        })
        .with_priority(i32::MAX),
    );
}

impl ExecPlugins {
    pub fn register(self, ctx: &mut Context) {
        if self.installed.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Err(e) = self.register_inner(ctx) {
            ctx.on("oop.config_error", ["turn.start"], move |_, _| {
                let e = e.clone();
                async move { Err(e) }
            });
        }
    }

    fn register_inner(&self, ctx: &mut Context) -> Result<(), String> {
        let is_subagent = self.is_subagent || crate::ContextTurnExt::trusted(ctx).contains_key("spawn_id");
        let prepared = prepare_unprepared_specs(self, is_subagent)?;

        crate::install_host_hooks(ctx);
        let (mut active_handles, mut all_widgets, mut all_layouts, mut plugin_summaries) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());

        for p in prepared {
            if is_subagent && !p.spec.allow_in_subagent {
                continue;
            }
            let (w, l, s) = install_prepared_plugin(self, ctx, p, &mut active_handles);
            all_widgets.extend(w);
            all_layouts.extend(l);
            plugin_summaries.push(s);
        }

        if !active_handles.is_empty() {
            let mut installed = ctx
                .extensions
                .get::<InstalledPluginSpecs>()
                .map(|s| (*s).clone())
                .unwrap_or_default();
            for slot in crate::lock_or_recover(&self.reload_handle.slots).iter() {
                installed.insert_slot(slot.clone());
            }
            ctx.extensions.insert(installed);
        }
        let _ = extend_state_array(ctx, OOP_WIDGETS_KEY, &all_widgets);
        let _ = extend_state_array(ctx, OOP_LAYOUTS_KEY, &all_layouts);
        let _ = extend_state_array(ctx, OOP_PLUGINS_KEY, &plugin_summaries);
        install_oop_reap_hook(ctx, active_handles);
        Ok(())
    }
}

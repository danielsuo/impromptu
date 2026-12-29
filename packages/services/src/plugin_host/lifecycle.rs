//! Status publishing, emit-inbox draining, crash backoff, startup, and teardown for [`PluginHost`].

use super::types::{backoff_delay, host_now_ms};
use super::{ActivePlugin, EmitSink, PluginHost, PluginRunState, PluginRuntimeStatus};
use impromptu_core::agent::model::validate_hello_methods;
use impromptu_core::lock_or_recover;
// ABI-pinned supervisor substrate coupled to `impromptu_core::plugin::HostBridges`.
use impromptu_core::plugin::{
    filter_spec, spawn_register_and_filter, Capability, EmitInbox, HostBridges, PluginChildHandle,
    PluginSpec, PluginStoreBridge, PreparedSpec, ToolCallParams, ToolCallResult, ToolsListParams,
    ToolsListResult, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcRegistry};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Registers `tools/{list,call}` reverse-RPC handlers that enforce `Capability::ToolsInvoke` and
/// reject recursive self-invocation before reporting that no active turn tool bridge is attached.
fn register_unavailable_tool_bridge_ops(
    reg: &mut RpcRegistry,
    spec: &PluginSpec,
) -> Result<(), String> {
    let spec_tl = spec.clone();
    reg.register_rpc(METHOD_TOOLS_LIST, move |_params: ToolsListParams| {
        let spec_t = spec_tl.clone();
        async move {
            if !spec_t.allowed.allows(Capability::ToolsInvoke) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{}' lacks capability 'tools.invoke'", spec_t.name),
                ));
            }
            Err::<ToolsListResult, _>(RpcError::new(
                RpcErrorCode::InternalError,
                "tools/list bridge unavailable",
            ))
        }
    })?;

    let spec_tc = spec.clone();
    reg.register_rpc(METHOD_TOOLS_CALL, move |params: ToolCallParams| {
        let spec_t = spec_tc.clone();
        async move {
            if !spec_t.allowed.allows(Capability::ToolsInvoke) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!("plugin '{}' lacks capability 'tools.invoke'", spec_t.name),
                ));
            }
            let tname = params.name.trim();
            if tname.is_empty() {
                return Err(RpcError::new(RpcErrorCode::InvalidParams, "missing tool 'name'"));
            }
            if spec_t.tools.iter().any(|own| own.name == tname) {
                return Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    format!(
                        "plugin '{}' cannot recursively invoke its own tool '{tname}'",
                        spec_t.name
                    ),
                ));
            }
            Err::<ToolCallResult, _>(RpcError::new(
                RpcErrorCode::InternalError,
                "tools/call bridge unavailable",
            ))
        }
    })
}

fn plugin_host_bridges(store: Option<Arc<dyn PluginStoreBridge>>) -> HostBridges {
    HostBridges {
        store,
        emit_router: None,
        extra_rpcs: Some(Arc::new(register_unavailable_tool_bridge_ops)),
        validate_hello: Some(Arc::new(validate_hello_methods)),
    }
}

fn spawn_emit_drain_task(
    plugin: String,
    inbox: EmitInbox,
    emit_sink: Arc<dyn EmitSink>,
    stop: CancellationToken,
) -> JoinHandle<()> {
    let notify = inbox.notify_handle();
    tokio::spawn(async move {
        loop {
            drain_inbox_to_sink(&plugin, &inbox, emit_sink.as_ref());
            if stop.is_cancelled() {
                break;
            }
            tokio::select! {
                _ = stop.cancelled() => {
                    drain_inbox_to_sink(&plugin, &inbox, emit_sink.as_ref());
                    break;
                }
                _ = notify.notified() => {}
            }
        }
    })
}

fn drain_inbox_to_sink(plugin: &str, inbox: &EmitInbox, emit_sink: &dyn EmitSink) {
    for ev in inbox.drain_pending() {
        if let Err(err) = emit_sink.emit_plugin_event(plugin, ev) {
            eprintln!("[plugin:{plugin}] emit drain error: {err}");
        }
    }
}

async fn finish_active_drain(
    name: &str,
    drain_task: Option<JoinHandle<()>>,
    inbox: &EmitInbox,
    emit_sink: &dyn EmitSink,
) {
    if let Some(t) = drain_task {
        let _ = tokio::time::timeout(Duration::from_millis(200), t).await;
    }
    drain_inbox_to_sink(name, inbox, emit_sink);
}

fn format_setup_join_error(err: tokio::task::JoinError) -> String {
    if err.is_cancelled() {
        return "[setup:error] setup check failed: task was cancelled".to_string();
    }
    match err.try_into_panic() {
        Ok(payload) => {
            let msg = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&'static str>().copied());
            match msg {
                Some(text) => {
                    let safe = impromptu_core::redact::redact_secrets(text);
                    format!("[setup:error] setup check failed: task panicked with message {safe:?}")
                }
                None => "[setup:error] setup check failed: task panicked".to_string(),
            }
        }
        Err(other) => format!("[setup:error] setup check failed: {other}"),
    }
}

pub(super) async fn finish_stop_taken_plugin(
    name: &str,
    act: ActivePlugin,
    reason: &str,
    shutdown_grace: Duration,
    term_grace: Duration,
    emit_sink: &dyn EmitSink,
) {
    if let Some(h) = act.prepared.handle {
        h.shutdown_with_timeouts(reason, shutdown_grace, term_grace).await;
    }
    finish_active_drain(name, act.drain_task, &act.prepared.inbox, emit_sink).await;
}

impl PluginHost {
    pub(super) fn publish_status(&self, status: PluginRuntimeStatus) {
        self.publish_status_inner(status, false);
    }

    /// Publishes `status`, preserving the prior `last_heartbeat_ms` atomically under
    /// `self.0.state` when every other [`PluginRuntimeStatus`] field matches.
    fn publish_status_preserving_heartbeat(&self, status: PluginRuntimeStatus) {
        self.publish_status_inner(status, true);
    }

    fn publish_status_inner(&self, status: PluginRuntimeStatus, preserve_heartbeat: bool) {
        let changed = {
            let mut g = lock_or_recover(&self.0.state);
            if preserve_heartbeat {
                if let Some(prev) = g.statuses.get(&status.name) {
                    if prev.last_heartbeat_ms.is_some() {
                        let mut candidate = status.clone();
                        candidate.last_heartbeat_ms = prev.last_heartbeat_ms;
                        if &candidate == prev {
                            return;
                        }
                    }
                }
            }
            let is_new = g.statuses.get(&status.name) != Some(&status);
            if is_new {
                g.statuses.insert(status.name.clone(), status.clone());
            }
            is_new
        };
        if changed {
            let next_gen = self.0.status_tx.borrow().wrapping_add(1);
            let _ = self.0.status_tx.send(next_gen);
            if let Err(err) = self.0.emit_sink.emit_status(&status) {
                eprintln!(
                    "[plugin-host] status emit error for '{}': {err}",
                    status.name
                );
            }
        }
    }

    pub(super) fn publish_disabled_and_errors(
        &self,
        disabled_names: &[String],
        live_names: &BTreeSet<String>,
        load_errors: &BTreeMap<String, String>,
        lock_held: bool,
    ) {
        for name in disabled_names {
            if live_names.contains(name)
                && (lock_held || !lock_or_recover(&self.0.state).active.contains_key(name))
            {
                self.publish_status(PluginRuntimeStatus::stopped(name, 0, lock_held));
            }
        }
        for (name, err) in load_errors {
            self.publish_status(PluginRuntimeStatus::error(name, 0, 0, err, None, lock_held));
        }
    }

    pub(super) fn clear_removed_statuses(&self, live_names: &BTreeSet<String>) {
        let mut removed = Vec::new();
        {
            let mut g = lock_or_recover(&self.0.state);
            let keys: Vec<String> = g.statuses.keys().cloned().collect();
            for k in keys {
                if !live_names.contains(&k) && !g.active.contains_key(&k) {
                    if let Some(prev) = g.statuses.remove(&k) {
                        removed.push(prev);
                    }
                    g.backoff.remove(&k);
                }
            }
        }
        if !removed.is_empty() {
            for st in &removed {
                self.versions().clear_runtime(&st.name);
            }
            self.bump_status_gen();
            for mut st in removed {
                if st.state != PluginRunState::Stopped {
                    st.state = PluginRunState::Stopped;
                    st.pid = None;
                    st.pgid = None;
                    st.started_at_ms = None;
                    st.last_error = None;
                    let _ = self.0.emit_sink.emit_status(&st);
                }
            }
        }
    }

    pub(super) async fn stop_stale_and_reap_crashed(
        &self,
        desired_enabled: &BTreeMap<String, (PluginSpec, u64)>,
        load_errors: &BTreeMap<String, String>,
        pending_restarts: &BTreeSet<String>,
    ) {
        enum Action {
            Reload(String, Arc<PluginChildHandle>, Box<PluginSpec>, u64),
            Stop(String, &'static str, Option<PluginRuntimeStatus>),
            Crashed(String),
        }

        let actions: Vec<Action> = {
            let g = lock_or_recover(&self.0.state);
            let mut out = Vec::new();
            for (name, act) in &g.active {
                if let Some((want_spec, want_hash)) = desired_enabled.get(name) {
                    if pending_restarts.contains(name) {
                        let st = PluginRuntimeStatus::stopped(name, *want_hash, false);
                        out.push(Action::Stop(name.clone(), "restarted", Some(st)));
                    } else if act.spec_hash != *want_hash {
                        let mut want_spawn =
                            super::types::compute_spawn_hash(want_spec, &self.0.config.extra_env);
                        if let Some(setup_rt) = self.0.setup.get() {
                            want_spawn ^= setup_rt.secret_metadata_hash(want_spec);
                        }
                        let can_live_reload = act.spawn_hash == want_spawn
                            && act
                                .prepared
                                .handle
                                .as_ref()
                                .is_some_and(|h| h.is_alive() && h.supports_config_reload());
                        if let (true, Some(h)) = (can_live_reload, act.prepared.handle.as_ref()) {
                            out.push(Action::Reload(
                                name.clone(),
                                Arc::clone(h),
                                Box::new(want_spec.clone()),
                                *want_hash,
                            ));
                        } else {
                            let st = PluginRuntimeStatus::stopped(name, *want_hash, false);
                            out.push(Action::Stop(name.clone(), "reconfigured", Some(st)));
                        }
                    } else if act.prepared.handle.as_ref().is_some_and(|h| !h.is_alive()) {
                        out.push(Action::Crashed(name.clone()));
                    }
                } else {
                    let st = (!load_errors.contains_key(name))
                        .then(|| PluginRuntimeStatus::stopped(name, 0, false));
                    out.push(Action::Stop(name.clone(), "disabled", st));
                }
            }
            out
        };

        for act in actions {
            match act {
                Action::Reload(name, handle, want_spec, want_hash) => {
                    let params = super::ConfigReloadParams {
                        config: want_spec.config.clone(),
                        group_configs: want_spec.group_configs.clone(),
                    };
                    let timeout = Duration::from_millis(
                        want_spec.handshake_timeout_ms.unwrap_or(5_000).max(1),
                    );
                    match handle.request_config_reload(params, timeout).await {
                        Ok(_) => {
                            let next_status = {
                                let mut g = lock_or_recover(&self.0.state);
                                if let Some(active) = g.active.get_mut(&name) {
                                    active.prepared.spec.config = want_spec.config;
                                    active.prepared.spec.group_configs = want_spec.group_configs;
                                    active.spec_hash = want_hash;
                                }
                                g.statuses.get(&name).cloned().map(|mut st| {
                                    st.spec_hash = want_hash;
                                    st.last_heartbeat_ms = Some(host_now_ms());
                                    st
                                })
                            };
                            if let Some(st) = next_status {
                                self.publish_status(st);
                            }
                        }
                        Err(_) => {
                            let st = PluginRuntimeStatus::stopped(&name, want_hash, false);
                            self.stop_active_plugin(&name, "reconfigured", Some(st)).await;
                        }
                    }
                }
                Action::Stop(name, reason, next_state) => {
                    self.stop_active_plugin(&name, reason, next_state).await;
                }
                Action::Crashed(name) => self.handle_unexpected_exit(&name).await,
            }
        }
    }

    fn take_and_cancel_active(&self, name: &str) -> Option<ActivePlugin> {
        let act = lock_or_recover(&self.0.state).active.remove(name)?;
        if let Some(t) = &act.exit_watch_task {
            t.abort();
        }
        act.drain_stop.cancel();
        Some(act)
    }

    pub(super) fn begin_stop_active_plugin(
        &self,
        name: &str,
    ) -> Option<(ActivePlugin, Arc<dyn EmitSink>)> {
        let act = self.take_and_cancel_active(name)?;
        self.versions().clear_runtime(name);
        let restarts = lock_or_recover(&self.0.state)
            .backoff
            .get(name)
            .map_or(0, |b| b.restarts);
        self.publish_status(PluginRuntimeStatus {
            state: PluginRunState::Stopping,
            pid: act.prepared.handle.as_ref().and_then(|h| h.pid()),
            pgid: act.prepared.handle.as_ref().and_then(|h| h.pgid()),
            started_at_ms: Some(act.started_at_ms),
            last_heartbeat_ms: Some(host_now_ms()),
            restarts,
            ..PluginRuntimeStatus::stopped(name, act.spec_hash, false)
        });
        Some((act, Arc::clone(&self.0.emit_sink)))
    }

    pub(super) async fn stop_active_plugin(
        &self,
        name: &str,
        reason: &str,
        final_status: Option<PluginRuntimeStatus>,
    ) {
        let Some((act, emit_sink)) = self.begin_stop_active_plugin(name) else {
            return;
        };
        finish_stop_taken_plugin(
            name,
            act,
            reason,
            self.0.config.shutdown_grace,
            self.0.config.term_grace,
            emit_sink.as_ref(),
        )
        .await;
        self.versions().clear_runtime(name);

        if let Some(st) = final_status {
            self.publish_status(st);
        }
    }

    async fn handle_unexpected_exit(&self, name: &str) {
        let Some(act) = self.take_and_cancel_active(name) else {
            return;
        };

        let summary = if let Some(h) = act.prepared.handle {
            let _ = h.wait_exited(Duration::from_millis(250)).await;
            let s = h.exit_error_summary();
            h.shutdown_with_timeouts("cleanup", Duration::from_millis(10), self.0.config.term_grace)
                .await;
            s
        } else {
            "plugin exited unexpectedly".to_string()
        };
        finish_active_drain(name, act.drain_task, &act.prepared.inbox, self.0.emit_sink.as_ref())
            .await;

        let ran_stable = act.started_instant.elapsed() >= self.0.config.stable_uptime;
        self.record_crash_and_backoff(name, act.spec_hash, &summary, ran_stable);
    }

    fn record_crash_and_backoff(
        &self,
        name: &str,
        spec_hash: u64,
        summary: &str,
        reset_if_stable: bool,
    ) {
        let (restarts, last_error) = {
            let mut g = lock_or_recover(&self.0.state);
            let entry = g.backoff.entry(name.to_string()).or_default();
            if entry.spec_hash != spec_hash || reset_if_stable {
                entry.restarts = 0;
                entry.latched_error = false;
                entry.spec_hash = spec_hash;
            }
            entry.restarts += 1;
            if entry.restarts <= self.0.config.max_rapid_crashes {
                let delay = backoff_delay(
                    self.0.config.backoff_base,
                    self.0.config.backoff_cap,
                    entry.restarts,
                );
                entry.next_retry_at = Some(Instant::now() + delay);
                entry.latched_error = false;
                let msg = if delay.as_secs() >= 1 {
                    format!("{summary}; retrying in {}s", delay.as_secs())
                } else {
                    format!("{summary}; retrying in {}ms", delay.as_millis())
                };
                (entry.restarts, msg)
            } else {
                entry.next_retry_at = None;
                entry.latched_error = true;
                (
                    entry.restarts,
                    format!(
                        "{summary}; auto-restart paused after {} rapid crashes",
                        self.0.config.max_rapid_crashes
                    ),
                )
            }
        };

        let hb = Some(host_now_ms());
        self.publish_status(PluginRuntimeStatus::error(
            name, spec_hash, restarts, last_error, hb, false,
        ));
    }

    fn pending_restarts_if_ready(&self, name: &str, spec_hash: u64) -> Option<u32> {
        let now = Instant::now();
        let g = lock_or_recover(&self.0.state);
        let Some(b) = g.backoff.get(name) else {
            return Some(0);
        };
        if b.spec_hash == spec_hash
            && (b.latched_error || b.next_retry_at.is_some_and(|at| at > now))
        {
            return None;
        }
        Some(b.restarts)
    }

    pub(super) async fn maybe_start_plugin(
        &self,
        spec: PluginSpec,
        spec_hash: u64,
        cancel: Option<&CancellationToken>,
    ) {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return;
        }
        let Some(restarts) = self.pending_restarts_if_ready(&spec.name, spec_hash) else {
            return;
        };
        let name = spec.name.clone();
        if spec.setup.is_some() {
            if let Some(setup_rt) = self.0.setup.get().cloned() {
                let has_rpc_auth_probe = setup_rt.probe.has_rpc_auth_probe();
                let spec_for_eval = spec.clone();
                let cancel_for_eval = cancel.cloned();
                let mut eval_task = tokio::task::spawn_blocking(move || {
                    let report = crate::plugin_setup::evaluate_plugin_setup_with_cancel(
                        &spec_for_eval,
                        true,
                        setup_rt.secret_store.as_ref(),
                        setup_rt.probe.as_ref(),
                        cancel_for_eval.as_ref(),
                    );
                    if cancel_for_eval
                        .as_ref()
                        .is_some_and(CancellationToken::is_cancelled)
                    {
                        return report;
                    }
                    if let Some(ref st) = setup_rt.inbox_store {
                        let caller = setup_rt.caller();
                        let _ = crate::plugin_setup::sync_plugin_setup_inbox(
                            st.as_ref(),
                            &report,
                            &caller,
                        );
                    }
                    report
                });
                let eval_res = match cancel {
                    Some(tok) => tokio::select! {
                        biased;
                        _ = tok.cancelled() => return,
                        res = &mut eval_task => res,
                    },
                    None => eval_task.await,
                };
                if cancel.is_some_and(CancellationToken::is_cancelled) {
                    return;
                }
                let report = match eval_res {
                    Ok(report) => report,
                    Err(err) => {
                        let msg = format_setup_join_error(err);
                        self.publish_status_preserving_heartbeat(PluginRuntimeStatus::error(
                            &name,
                            spec_hash,
                            restarts,
                            msg,
                            Some(host_now_ms()),
                            false,
                        ));
                        return;
                    }
                };
                // A plugin whose only auth check is `[setup.auth] probe_rpc` (no `probe_cmd`)
                // cannot be verified before it spawns when the host probe has no pre-spawn RPC
                // callback; allow it to start (keeping the Inbox diagnostic synced) so its RPC
                // probe and CLI-managed OAuth sessions (e.g. `agy acp --login`) can run, provided
                // no unrelated required secret is missing.
                let defer_rpc_auth = report.state
                    == crate::plugin_setup::PluginSetupState::NeedsAuth
                    && !has_rpc_auth_probe
                    && spec
                        .setup
                        .as_ref()
                        .and_then(|s| s.auth.as_ref())
                        .is_some_and(|auth| {
                            auth.probe_rpc.is_some()
                                && auth.probe_cmd.is_empty()
                                && !report.secrets.iter().any(|s| {
                                    !s.optional
                                        && !s.present
                                        && !auth.satisfies_secrets.iter().any(|k| k == &s.key)
                                })
                        });
                if report.state != crate::plugin_setup::PluginSetupState::Ready && !defer_rpc_auth {
                    let msg = format!("[setup:{}] {}", report.state.as_str(), report.summary);
                    self.publish_status_preserving_heartbeat(PluginRuntimeStatus::error(
                        &name,
                        spec_hash,
                        restarts,
                        msg,
                        Some(host_now_ms()),
                        false,
                    ));
                    return;
                }
            }
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return;
        }
        self.publish_status(PluginRuntimeStatus {
            state: PluginRunState::Starting,
            restarts,
            last_heartbeat_ms: Some(host_now_ms()),
            ..PluginRuntimeStatus::stopped(&name, spec_hash, false)
        });

        if let Err(err) = self.0.desired.ensure_tables(&spec) {
            self.record_crash_and_backoff(&name, spec_hash, &err, false);
            return;
        }
        if spec.cmd.is_empty() {
            self.start_static_plugin(spec, spec_hash, restarts);
        } else {
            self.spawn_and_register_child(spec, spec_hash, restarts)
                .await;
        }
    }

    fn activate_prepared(
        &self,
        prep: PreparedSpec,
        spec_hash: u64,
        restarts: u32,
        tasks: Option<(CancellationToken, JoinHandle<()>, JoinHandle<()>)>,
    ) {
        let name = prep.spec.name.clone();
        let pid = prep.handle.as_ref().and_then(|h| h.pid());
        let pgid = prep.handle.as_ref().and_then(|h| h.pgid());
        let started_at_ms = host_now_ms();
        let (drain_stop, drain_task, exit_watch_task) = match tasks {
            Some((s, d, e)) => (s, Some(d), Some(e)),
            None => (CancellationToken::new(), None, None),
        };
        let mut spawn_hash =
            super::types::compute_spawn_hash(&prep.spec, &self.0.config.extra_env);
        if let Some(setup_rt) = self.0.setup.get() {
            spawn_hash ^= setup_rt.secret_metadata_hash(&prep.spec);
        }
        lock_or_recover(&self.0.state).active.insert(
            name.clone(),
            ActivePlugin {
                prepared: prep,
                spawn_hash,
                spec_hash,
                started_at_ms,
                started_instant: Instant::now(),
                drain_stop,
                drain_task,
                exit_watch_task,
            },
        );
        self.publish_status(PluginRuntimeStatus {
            state: PluginRunState::Running,
            pid,
            pgid,
            started_at_ms: Some(started_at_ms),
            last_heartbeat_ms: Some(started_at_ms),
            restarts,
            ..PluginRuntimeStatus::stopped(name, spec_hash, false)
        });
    }

    fn start_static_plugin(&self, spec: PluginSpec, spec_hash: u64, restarts: u32) {
        let name = spec.name.clone();
        let inbox = EmitInbox::default();
        match filter_spec(spec, None, inbox, self.0.store_bridge.as_deref(), false) {
            Ok(prep) => self.activate_prepared(prep, spec_hash, restarts, None),
            Err(err) => self.record_crash_and_backoff(&name, spec_hash, &err, false),
        }
    }

    async fn spawn_and_register_child(&self, mut spec: PluginSpec, spec_hash: u64, restarts: u32) {
        let name = spec.name.clone();
        let inbox = EmitInbox::default();
        for (k, v) in &self.0.config.extra_env {
            spec.env.insert(k.clone(), v.clone());
        }
        if let (Some(setup_rt), Some(setup_decl)) = (self.0.setup.get(), spec.setup.clone()) {
            match setup_rt
                .secret_store
                .resolve_scoped_env_for_plugin(&name, &setup_decl)
            {
                Ok(resolved) => spec.scoped_secrets = resolved,
                Err(err) => {
                    let safe = impromptu_core::redact::redact_secrets(&err);
                    return self.record_crash_and_backoff(&name, spec_hash, &safe, false);
                }
            }
        }
        let mut bridges = plugin_host_bridges(self.0.store_bridge.clone());
        let notify_map = lock_or_recover(&self.0.notify_handlers).clone();
        let rpc_map = lock_or_recover(&self.0.host_rpc_handlers).clone();
        if !notify_map.is_empty() || !rpc_map.is_empty() {
            let prev = bridges.extra_rpcs.take();
            bridges.extra_rpcs = Some(std::sync::Arc::new(move |reg, s| {
                if let Some(ref p) = prev {
                    p(reg, s)?;
                }
                for (method, cb) in &notify_map {
                    let cb = std::sync::Arc::clone(cb);
                    let plugin_name = s.name.clone();
                    reg.register_notify(method.clone(), move |params: serde_json::Value| {
                        let cb = std::sync::Arc::clone(&cb);
                        let pn = plugin_name.clone();
                        async move {
                            cb(pn, params).await;
                            Ok(())
                        }
                    })?;
                }
                for (method, cb) in &rpc_map {
                    let cb = std::sync::Arc::clone(cb);
                    let plugin_name = s.name.clone();
                    reg.register_rpc(method.clone(), move |params: serde_json::Value| {
                        let cb = std::sync::Arc::clone(&cb);
                        let pn = plugin_name.clone();
                        async move {
                            cb(pn, params).await.map_err(|msg| {
                                impromptu_core::rpc::RpcError::new(
                                    impromptu_core::rpc::RpcErrorCode::InternalError,
                                    msg,
                                )
                            })
                        }
                    })?;
                }
                Ok(())
            }));
        }
        let timeouts = Some((self.0.config.shutdown_grace, self.0.config.term_grace));
        let prep = match spawn_register_and_filter(
            spec,
            &self.0.config.agent_id,
            inbox.clone(),
            bridges,
            timeouts,
            |s| self.0.desired.ensure_tables(s),
        )
        .await
        {
            Ok(p) => p,
            Err(err) => return self.record_crash_and_backoff(&name, spec_hash, &err, false),
        };
        let Some(handle) = prep.handle.clone() else {
            return self.record_crash_and_backoff(&name, spec_hash, "missing plugin handle", false);
        };
        let drain_stop = CancellationToken::new();
        let drain = spawn_emit_drain_task(name, inbox, self.0.emit_sink.clone(), drain_stop.clone());
        let wake = self.0.wake.clone();
        let watch = tokio::spawn(async move {
            handle.wait_until_exited().await;
            wake.notify_one();
        });
        self.activate_prepared(prep, spec_hash, restarts, Some((drain_stop, drain, watch)));
    }
}

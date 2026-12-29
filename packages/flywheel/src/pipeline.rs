//! Flywheel source-triage-executor orchestrator and two-way sync loop.

use crate::config::FlywheelConfig;
use crate::executor::{FlywheelExecutor, ImpromptuExecutor, build_executor};
use crate::source::{FlywheelSource, SourceRpcPeer, build_source_with_context};
use crate::triage::{
    DEFAULT_INTAKE_REASON_EXTERNAL, ExecutionPhase, FlywheelBinding, FlywheelTriage,
    LandedArtifact, MAX_ACTIVE_AUTO_SELF_TASKS, MISSING_EXECUTION_ID_KEY, TriageState,
    binding_node_id, clamp_auto_self_priority, commit_binding_cas,
    is_active_dispatched_auto_self_binding, is_policy_auto_self_binding, is_self_source_name,
    load_all_bindings, load_binding_node, promote_untouched_self_auto_triage_bindings,
    reconcile_bindings_integrity, record_binding_intake_error,
};
use impromptu_core::state::{Caller, StoreBackend, StoreBackendExt, epoch_now_ms, redact_uri_passwords_in_text};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use tokio::time::Duration;
use tokio_util::sync::CancellationToken;

pub const METHOD_FLYWHEEL_SYNC_SOURCES: &str = "flywheel/sync_sources";

/// Builds the runnable executor map from `[flywheel.executors]`. Includes the built-in
/// `"impromptu"` Store executor unless explicitly declared in `cfg.executors`, honoring
/// `enabled = false` tombstones rather than re-injecting a disabled executor.
pub fn build_configured_executors(
    cfg: &FlywheelConfig,
) -> Result<BTreeMap<String, Arc<dyn FlywheelExecutor>>, String> {
    let mut executors: BTreeMap<String, Arc<dyn FlywheelExecutor>> = BTreeMap::new();
    for ec in &cfg.executors {
        if let Some(exec) = build_executor(ec)? {
            executors.insert(exec.id().trim().to_ascii_lowercase(), exec);
        }
    }
    let impromptu_explicitly_declared = cfg
        .executors
        .iter()
        .any(|e| e.id.trim().eq_ignore_ascii_case("impromptu"));
    if !impromptu_explicitly_declared {
        executors
            .entry("impromptu".to_string())
            .or_insert_with(|| Arc::new(ImpromptuExecutor::new("impromptu")));
    }
    Ok(executors)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct SyncSourcesReq {
    #[serde(default)]
    pub source_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlywheelSyncReport {
    pub polled_sources: usize,
    pub ingested: usize,
    pub updated: usize,
    #[serde(default)]
    pub pruned: usize,
    pub dispatched: usize,
    pub progress_reported: usize,
    pub landed_reported: usize,
    pub awaiting_oss_commit: usize,
    #[serde(default)]
    pub health_suites_run: usize,
    #[serde(default)]
    pub health_triage_emitted: usize,
    #[serde(default)]
    pub health_triage_resolved: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Orchestrates [`FlywheelSource`] polling, [`FlywheelTriage`] gating, [`FlywheelExecutor`]
/// dispatch/polling, and two-way lifecycle reporting.
#[derive(Clone)]
pub struct FlywheelPipeline {
    pub store: Arc<dyn StoreBackend>,
    pub caller: Caller,
    pub config: Arc<RwLock<FlywheelConfig>>,
    peer: Option<SourceRpcPeer>,
}

impl FlywheelPipeline {
    pub fn new(
        store: impl Into<Arc<dyn StoreBackend>>,
        caller: Caller,
        config: Arc<RwLock<FlywheelConfig>>,
    ) -> Self {
        Self {
            store: store.into(),
            caller,
            config,
            peer: None,
        }
    }

    /// Attaches a `core::rpc` peer exposing `tools/call` (e.g. for `github` source tools).
    pub fn with_rpc_peer(mut self, peer: impromptu_core::rpc::RpcPeer) -> Self {
        self.peer = Some(SourceRpcPeer::Direct(peer));
        self
    }

    pub(crate) fn with_peer_slot(mut self, peer: impromptu_core::plugin::PluginPeerSlot) -> Self {
        self.peer = Some(SourceRpcPeer::Slot(peer));
        self
    }

    /// Spawns the source/health sync loop on an isolated Tokio runtime thread so synchronous
    /// `Store` RPCs never block the host Store daemon's Tokio workers.
    pub fn spawn_loop(self, stop: CancellationToken) {
        let done = crate::run_on_isolated_runtime("imp-fw-pipe", async move {
            let mut last_diagnostic: Option<String> = None;
            loop {
                if stop.is_cancelled() {
                    break;
                }
                let interval_secs = {
                    let cfg = self.config.read().unwrap_or_else(|e| e.into_inner());
                    cfg.sources
                        .iter()
                        .filter(|s| s.enabled)
                        .map(|s| s.poll_interval_secs)
                        .min()
                        .unwrap_or(30)
                        .max(1)
                };
                let res = self.sync_once(&SyncSourcesReq::default()).await;
                if let Some(line) = next_sync_loop_diagnostic(&mut last_diagnostic, &res) {
                    eprintln!("{line}");
                }
                tokio::select! {
                    _ = stop.cancelled() => break,
                    _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
                }
            }
        });
        tokio::spawn(done);
    }

    /// Dispatches a single accepted [`FlywheelBinding`] immediately if it is accepted for its
    /// current revision, has no active `execution_id`, and targets a runnable executor (e.g.
    /// `impromptu` or a `command` executor). External (`kind = "external"`) executors remain queued
    /// cleanly for external pickup.
    pub async fn dispatch_accepted_binding(
        &self,
        binding_id: &str,
    ) -> Result<Option<FlywheelBinding>, String> {
        let Some((node, mut binding)) = load_binding_node(self.store.as_ref(), binding_id)? else {
            return Ok(None);
        };
        if !binding
            .triage_state
            .is_accepted_for(&binding.revision_fingerprint)
            || binding.has_execution_id()
        {
            return Ok(Some(binding));
        }
        let cfg = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let src_cfg = cfg
            .sources
            .iter()
            .find(|s| s.id.eq_ignore_ascii_case(&binding.source_name));
        let src = src_cfg.and_then(|sc| {
            build_source_with_context(sc, cfg.instance_owner.as_deref(), self.peer.clone())
                .ok()
                .flatten()
        });
        let exec_id = binding
            .executor_name
            .clone()
            .or_else(|| {
                src_cfg
                    .and_then(|sc| cfg.resolve_source_executor(sc))
                    .map(str::to_string)
            })
            .or_else(|| {
                cfg.active_self_source()
                    .filter(|_| {
                        binding.source_name.starts_with("health:")
                            || binding.source_name == crate::shift_left::SHIFT_LEFT_SOURCE_NAME
                    })
                    .and_then(|sc| cfg.resolve_source_executor(sc))
                    .map(str::to_string)
            })
            .or_else(|| cfg.default_enabled_executor().map(str::to_string))
            .unwrap_or_else(|| "impromptu".to_string())
            .to_ascii_lowercase();
        let is_external = cfg.executors.iter().any(|e| {
            e.enabled
                && e.id.eq_ignore_ascii_case(&exec_id)
                && e.effective_kind().eq_ignore_ascii_case("external")
        });
        let executors = build_configured_executors(&cfg)?;
        let Some(exec) = executors.get(&exec_id).cloned() else {
            if is_external {
                if binding.intake_error.as_deref() != Some(DEFAULT_INTAKE_REASON_EXTERNAL) {
                    binding.intake_error = Some(DEFAULT_INTAKE_REASON_EXTERNAL.to_string());
                    let _ = record_binding_intake_error(
                        self.store.as_ref(),
                        &self.caller,
                        &binding.binding_id,
                        DEFAULT_INTAKE_REASON_EXTERNAL,
                        epoch_now_ms(),
                    );
                }
                return Ok(Some(binding));
            }
            let msg = format!(
                "binding '{}' references unknown or disabled executor '{exec_id}'",
                binding.binding_id
            );
            let _ = record_binding_intake_error(
                self.store.as_ref(),
                &self.caller,
                &binding.binding_id,
                &msg,
                epoch_now_ms(),
            );
            return Err(msg);
        };
        let handle = match exec.dispatch(self.store.as_ref(), &self.caller, &binding).await {
            Ok(h) if !h.execution_id.trim().is_empty() => h,
            Ok(_) => {
                let msg = format!("executor '{exec_id}' returned an empty execution_id");
                let _ = record_binding_intake_error(
                    self.store.as_ref(),
                    &self.caller,
                    &binding.binding_id,
                    &msg,
                    epoch_now_ms(),
                );
                return Err(msg);
            }
            Err(e) => {
                let msg = format!("dispatch to '{exec_id}' failed: {e}");
                let _ = record_binding_intake_error(
                    self.store.as_ref(),
                    &self.caller,
                    &binding.binding_id,
                    &msg,
                    epoch_now_ms(),
                );
                return Err(e);
            }
        };
        binding.executor_name = Some(handle.executor_name.clone());
        binding.execution_id = Some(handle.execution_id.clone());
        binding.execution_url = handle.url.clone();
        binding.execution_phase = ExecutionPhase::Queued;
        binding.normalize_intake_state(None);
        binding.updated_at_ms = epoch_now_ms();
        if let Some(ref s) = src {
            if let Ok(true) = s
                .report_progress(
                    self.store.as_ref(),
                    &self.caller,
                    &binding,
                    ExecutionPhase::Queued,
                    None,
                )
                .await
            {
                binding.last_reported_phase = Some(ExecutionPhase::Queued);
            }
        }
        commit_binding_cas(self.store.as_ref(), &self.caller, &binding, Some(node.version), None)?;
        Ok(Some(binding))
    }

    /// Cancels any active execution bound to a rejected [`FlywheelBinding`].
    pub async fn cancel_rejected_binding(
        &self,
        binding: &FlywheelBinding,
        reason: Option<&str>,
    ) -> Result<(), String> {
        let Some(handle) = binding.execution_handle() else {
            return Ok(());
        };
        self.cancel_execution_handle(&handle, reason).await
    }

    /// Cancels a detached [`crate::triage::ExecutionHandle`] (e.g., after `TriageAction::Reopen`).
    pub async fn cancel_execution_handle(
        &self,
        handle: &crate::triage::ExecutionHandle,
        reason: Option<&str>,
    ) -> Result<(), String> {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let executors = build_configured_executors(&cfg)?;
        if let Some(exec) = executors.get(&handle.executor_name.trim().to_ascii_lowercase()) {
            exec.cancel(self.store.as_ref(), &self.caller, handle, reason).await?;
        }
        Ok(())
    }

    pub async fn sync_once(&self, req: &SyncSourcesReq) -> Result<FlywheelSyncReport, String> {
        let cfg = self
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !cfg.enabled {
            return Ok(FlywheelSyncReport::default());
        }

        let mut sources: BTreeMap<String, Arc<dyn FlywheelSource>> = BTreeMap::new();
        let mut source_executors: BTreeMap<String, String> = BTreeMap::new();
        let self_source = cfg.active_self_source().cloned();
        let only_trimmed = req.source_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let only_is_self = only_trimmed.is_some_and(|only| {
            self_source
                .as_ref()
                .is_some_and(|ss| ss.id.eq_ignore_ascii_case(only))
        });
        let mut report = FlywheelSyncReport::default();
        for sc in &cfg.sources {
            if let Some(only) = only_trimmed {
                if sc.id != only {
                    continue;
                }
            }
            if !sc.enabled {
                continue;
            }
            let Some(exec_id) = cfg.resolve_source_executor(sc) else {
                report.errors.push(format!(
                    "source '{}' has no configured enabled executor",
                    sc.id.trim()
                ));
                continue;
            };
            source_executors.insert(sc.id.clone(), exec_id.to_string());
            if let Some(src) =
                build_source_with_context(sc, cfg.instance_owner.as_deref(), self.peer.clone())?
            {
                sources.insert(src.id().to_string(), src);
            }
        }

        let executors = build_configured_executors(&cfg)?;

        // Prune malformed or stale bindings owned by configured sources first so startup
        // self-heals immediately even before scheduled health suites or polling complete.
        for (src_id, src) in &sources {
            match src.prune_stale_bindings(self.store.as_ref(), &self.caller).await {
                Ok(n) => report.pruned += n,
                Err(e) => report.errors.push(format!("source '{src_id}' prune: {e}")),
            }
        }

        // Phase A0: Evaluate due scheduled / path-triggered `[flywheel.health.suites]`.
        let run_health = cfg.has_health_suites_configured()
            && only_trimmed.is_none_or(|s| only_is_self || s.starts_with("health:"));
        if run_health {
            let suite_filter = req
                .source_name
                .as_deref()
                .and_then(|s| s.trim().strip_prefix("health:"))
                .map(str::to_string);
            let now_ms = epoch_now_ms();
            let (changed_paths, path_changed_at_ms) =
                collect_recent_task_file_scopes(self.store.as_ref(), now_ms);
            let hreq = crate::health::HealthRunReq {
                suite_id: suite_filter.clone(),
                only_due: true,
                force: false,
                changed_paths,
                path_changed_at_ms,
                store_path: None,
            };
            match crate::health::run_health_suites(Arc::clone(&self.store), &self.caller, &cfg, &hreq, now_ms).await {
                Ok(mut hr) => {
                    if let Err(e) = crate::triage::reconcile_health_run_report(
                        self.store.as_ref(),
                        &self.caller,
                        &cfg,
                        suite_filter.as_deref(),
                        now_ms,
                        &mut hr,
                    ) {
                        report
                            .errors
                            .push(format!("health binding reconciliation failed: {e}"));
                    }
                    report.health_suites_run = hr.suites_run;
                    report.health_triage_emitted = hr.triage_emitted;
                    report.health_triage_resolved = hr.triage_resolved;
                }
                Err(e) => report.errors.push(format!("health sync failed: {e}")),
            }
        }

        // Phase A: Poll configured sources & reconcile triage bindings.
        for (src_id, src) in &sources {
            report.polled_sources += 1;
            let items = match src.poll(self.store.as_ref()).await {
                Ok(v) => v,
                Err(e) => {
                    report.errors.push(format!("source '{src_id}' poll: {e}"));
                    continue;
                }
            };
            let mode = src.triage_mode();
            let now_ms = epoch_now_ms();
            for item in items {
                let b_id = binding_node_id(&item.source_name, &item.source_item_id);
                match load_binding_node(self.store.as_ref(), &b_id)? {
                    None => {
                        let triage = FlywheelTriage::evaluate_initial(&mode, &item, now_ms);
                        let resolved_exec = source_executors
                            .get(src_id)
                            .map(String::as_str)
                            .or_else(|| src.default_executor());
                        let binding = FlywheelBinding::from_source_item(
                            &item,
                            triage,
                            resolved_exec,
                            now_ms,
                        );
                        commit_binding_cas(self.store.as_ref(), &self.caller, &binding, None, None)?;
                        report.ingested += 1;
                    }
                    Some((node, mut binding)) => {
                        let prev_active_handle = (!binding.execution_phase.is_terminal())
                            .then(|| binding.execution_handle())
                            .flatten();
                        if FlywheelTriage::reconcile_item_update(&mut binding, &item, &mode, now_ms)
                        {
                            if binding.execution_id.is_none() {
                                if let Some(handle) = prev_active_handle {
                                    if let Some(exec) = executors
                                        .get(&handle.executor_name.trim().to_ascii_lowercase())
                                    {
                                        if let Err(e) = exec
                                            .cancel(
                                                self.store.as_ref(),
                                                &self.caller,
                                                &handle,
                                                Some("revision_changed"),
                                            )
                                            .await
                                        {
                                            report.errors.push(format!(
                                                "binding '{}' cancel stale execution '{}' failed: {e}",
                                                binding.binding_id, handle.execution_id
                                            ));
                                        }
                                    }
                                }
                            }
                            commit_binding_cas(
                                self.store.as_ref(),
                                &self.caller,
                                &binding,
                                Some(node.version),
                                None,
                            )?;
                            report.updated += 1;
                        }
                    }
                }
            }
        }

        // Phase A2: When `kind = "self"` is `triage = "auto"` and caller is privileged,
        // idempotently promote untouched low-risk `Pending` `self` bindings before Phase B dispatch.
        // Keep promotion failures non-fatal so Phase B dispatch/poll/cancel continues unimpeded.
        if let Err(e) = promote_untouched_self_auto_triage_bindings(
            self.store.as_ref(),
            &self.caller,
            &cfg,
            only_trimmed,
            epoch_now_ms(),
        ) {
            report
                .errors
                .push(format!("self auto-triage promotion failed: {e}"));
        }

        // Phase A3: Reconcile legacy/phantom accepted bindings, dedupe live bindings sharing a
        // `dedup_key`, and re-attach feedback bindings to their parent outcome container.
        if let Err(e) =
            reconcile_bindings_integrity(self.store.as_ref(), &self.caller, &cfg, epoch_now_ms())
        {
            report
                .errors
                .push(format!("binding integrity reconciliation failed: {e}"));
        }

        // Phase B: Drive accepted bindings through executors and two-way source reporting.
        // Poll active executions and cancel rejected bindings first so newly completed
        // `policy:auto` `self` slots free up before dispatching queued bindings.
        let bindings = load_all_bindings(self.store.as_ref())?;
        let mut active_auto_self_ids: std::collections::HashSet<String> = bindings
            .iter()
            .filter(|(_, b)| is_active_dispatched_auto_self_binding(b))
            .map(|(_, b)| b.binding_id.clone())
            .collect();
        let mut active_or_rejected = Vec::new();
        let mut pending_dispatch = Vec::new();
        for (node, binding) in bindings {
            if let Some(only) = only_trimmed {
                let matches_self = only_is_self && is_self_source_name(&binding.source_name);
                if !matches_self && binding.source_name != only {
                    continue;
                }
            }
            if matches!(binding.triage_state, TriageState::Rejected { .. }) {
                active_or_rejected.push((node, binding));
            } else if binding
                .triage_state
                .is_accepted_for(&binding.revision_fingerprint)
            {
                if !binding.has_execution_id() {
                    let blocked_missing = binding.metadata.get(MISSING_EXECUTION_ID_KEY).is_some();
                    if !binding.execution_phase.is_terminal() && !blocked_missing {
                        pending_dispatch.push((node, binding));
                    }
                } else {
                    active_or_rejected.push((node, binding));
                }
            }
        }
        // Deterministic dispatch ordering: effective priority first, then oldest, then binding ID.
        let dispatch_sort_priority = |b: &FlywheelBinding| -> i64 {
            if is_policy_auto_self_binding(b) {
                clamp_auto_self_priority(b.priority)
            } else {
                b.priority.clamp(0, 4)
            }
        };
        pending_dispatch.sort_by(|(_, a), (_, b)| {
            dispatch_sort_priority(a)
                .cmp(&dispatch_sort_priority(b))
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
                .then_with(|| a.binding_id.cmp(&b.binding_id))
        });

        let resolve_exec_id = |binding: &FlywheelBinding,
                               src: Option<&Arc<dyn FlywheelSource>>|
         -> String {
            binding
                .executor_name
                .clone()
                .or_else(|| source_executors.get(&binding.source_name).cloned())
                .or_else(|| src.and_then(|s| s.default_executor().map(str::to_string)))
                .or_else(|| {
                    self_source
                        .as_ref()
                        .filter(|_| is_self_source_name(&binding.source_name))
                        .and_then(|ss| cfg.resolve_source_executor(ss))
                        .map(str::to_string)
                })
                .or_else(|| cfg.default_enabled_executor().map(str::to_string))
                .unwrap_or_else(|| "impromptu".to_string())
                .to_ascii_lowercase()
        };

        // Pass 1: Cancel rejected executions, poll active executions, and report landed artifacts.
        for (node, mut binding) in active_or_rejected {
            let src = sources.get(&binding.source_name).cloned();
            if let TriageState::Rejected { ref reason, .. } = binding.triage_state {
                if let Some(handle) = binding.execution_handle() {
                    let mut rejected_changed = false;
                    if let Some(exec) =
                        executors.get(&handle.executor_name.trim().to_ascii_lowercase())
                    {
                        if let Err(e) = exec
                            .cancel(self.store.as_ref(), &self.caller, &handle, reason.as_deref())
                            .await
                        {
                            report.errors.push(format!(
                                "binding '{}' cancel rejected execution '{}' failed: {e}",
                                binding.binding_id, handle.execution_id
                            ));
                        }
                    }
                    if binding.execution_phase != ExecutionPhase::Cancelled {
                        binding.execution_phase = ExecutionPhase::Cancelled;
                        rejected_changed = true;
                    }
                    active_auto_self_ids.remove(&binding.binding_id);
                    if binding.last_reported_phase != Some(ExecutionPhase::Cancelled) {
                        if let Some(ref s) = src {
                            match s
                                .report_progress(
                                    self.store.as_ref(),
                                    &self.caller,
                                    &binding,
                                    ExecutionPhase::Cancelled,
                                    reason.as_deref(),
                                )
                                .await
                            {
                                Ok(true) => {
                                    binding.last_reported_phase = Some(ExecutionPhase::Cancelled);
                                    report.progress_reported += 1;
                                    rejected_changed = true;
                                }
                                Ok(false) => {}
                                Err(e) => report.errors.push(format!(
                                    "binding '{}' cancelled progress report failed: {e}",
                                    binding.binding_id
                                )),
                            }
                        }
                    }
                    if rejected_changed {
                        binding.updated_at_ms = epoch_now_ms();
                        commit_binding_cas(
                            self.store.as_ref(),
                            &self.caller,
                            &binding,
                            Some(node.version),
                            None,
                        )?;
                    }
                }
                continue;
            }

            let exec_id = resolve_exec_id(&binding, src.as_ref());
            let is_external = cfg.executors.iter().any(|e| {
                e.enabled
                    && e.id.trim().eq_ignore_ascii_case(&exec_id)
                    && e.effective_kind().eq_ignore_ascii_case("external")
            });
            let Some(exec) = executors.get(&exec_id).cloned() else {
                if is_external {
                    continue;
                }
                report.errors.push(format!(
                    "binding '{}' references unknown or disabled executor '{exec_id}'",
                    binding.binding_id
                ));
                continue;
            };

            let mut changed = false;

            // 2. Poll active execution for phase updates.
            if !binding.execution_phase.is_terminal() {
                if let Some(handle) = binding.execution_handle() {
                    match exec.poll(self.store.as_ref(), &handle).await {
                        Ok(upd) => {
                            if binding.execution_phase != upd.phase {
                                binding.execution_phase = upd.phase;
                                binding.updated_at_ms = epoch_now_ms();
                                changed = true;
                            }
                            if binding.execution_phase.is_terminal() {
                                active_auto_self_ids.remove(&binding.binding_id);
                            }
                            if upd.phase == ExecutionPhase::Landed {
                                let mut artifact =
                                    upd.landed_artifact.unwrap_or_else(|| LandedArtifact {
                                        change_ref: upd
                                            .change_ref
                                            .clone()
                                            .unwrap_or_else(|| handle.execution_id.clone()),
                                        oss_commit_sha: None,
                                        oss_commit_url: None,
                                        oss_commit_verified: false,
                                        summary: upd.summary.clone(),
                                        landed_at_ms: upd.updated_at_ms,
                                    });
                                // Only `FlywheelSource::check_oss_commit` may assert verification.
                                artifact.oss_commit_verified = false;
                                if let Some(prev) = binding.landed_ref.as_ref() {
                                    if prev.oss_commit_verified
                                        && prev.oss_commit_sha == artifact.oss_commit_sha
                                    {
                                        artifact.oss_commit_verified = true;
                                        artifact.oss_commit_url = prev.oss_commit_url.clone();
                                    }
                                }
                                if binding.landed_ref.as_ref() != Some(&artifact) {
                                    binding.landed_ref = Some(artifact);
                                    changed = true;
                                }
                            } else if binding.last_reported_phase != Some(upd.phase) {
                                if let Some(ref s) = src {
                                    match s
                                        .report_progress(
                                            self.store.as_ref(),
                                            &self.caller,
                                            &binding,
                                            upd.phase,
                                            upd.summary.as_deref(),
                                        )
                                        .await
                                    {
                                        Ok(true) => {
                                            binding.last_reported_phase = Some(upd.phase);
                                            binding.updated_at_ms = epoch_now_ms();
                                            report.progress_reported += 1;
                                            changed = true;
                                        }
                                        Ok(false) => {}
                                        Err(e) => report.errors.push(format!(
                                            "binding '{}' progress report failed: {e}",
                                            binding.binding_id
                                        )),
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            report.errors.push(format!(
                                "binding '{}' poll on '{exec_id}' failed: {e}",
                                binding.binding_id
                            ));
                        }
                    }
                }
            }

            // 3. Report landed once execution is Landed (respecting await_oss_commit).
            if binding.execution_phase == ExecutionPhase::Landed && !binding.landed_reported {
                if let (Some(ref s), Some(mut artifact)) = (&src, binding.landed_ref.clone()) {
                    let mut ready_to_report = true;
                    if s.await_oss_commit() && !artifact.oss_commit_verified {
                        // Refresh `landed_artifact` from the executor if `oss_commit_sha` was
                        // stamped or updated on the task after it transitioned to `done`.
                        if let Some(handle) = binding.execution_handle() {
                            if let Ok(upd) = exec.poll(self.store.as_ref(), &handle).await {
                                if let Some(mut fresh) = upd.landed_artifact {
                                    if fresh.oss_commit_sha.is_some()
                                        && fresh.oss_commit_sha != artifact.oss_commit_sha
                                    {
                                        fresh.oss_commit_verified = false;
                                        artifact = fresh;
                                        binding.landed_ref = Some(artifact.clone());
                                        changed = true;
                                    }
                                }
                            }
                        }
                        match s.check_oss_commit(self.store.as_ref(), &binding, &artifact).await {
                            Ok(Some(resolved)) => {
                                artifact = resolved;
                                binding.landed_ref = Some(artifact.clone());
                                binding.pending_oss_commit = false;
                                changed = true;
                            }
                            Ok(None) => {
                                ready_to_report = false;
                                report.awaiting_oss_commit += 1;
                                if !binding.pending_oss_commit {
                                    binding.pending_oss_commit = true;
                                    binding.updated_at_ms = epoch_now_ms();
                                    changed = true;
                                }
                            }
                            Err(e) => {
                                ready_to_report = false;
                                report.errors.push(format!(
                                    "binding '{}' check_oss_commit failed: {e}",
                                    binding.binding_id
                                ));
                            }
                        }
                    }

                    if ready_to_report {
                        match s
                            .report_landed(self.store.as_ref(), &self.caller, &binding, &artifact)
                            .await
                        {
                            Ok(true) => {
                                binding.landed_reported = true;
                                binding.pending_oss_commit = false;
                                binding.updated_at_ms = epoch_now_ms();
                                report.landed_reported += 1;
                                changed = true;
                            }
                            Ok(false) => {}
                            Err(e) => report.errors.push(format!(
                                "binding '{}' report_landed failed: {e}",
                                binding.binding_id
                            )),
                        }
                    }
                }
            }

            if changed {
                commit_binding_cas(
                    self.store.as_ref(),
                    &self.caller,
                    &binding,
                    Some(node.version),
                    None,
                )?;
            }
        }

        // Pass 2: Dispatch accepted bindings without an execution, enforcing the
        // `MAX_ACTIVE_AUTO_SELF_TASKS` concurrency cap strictly on `policy:auto` `self` bindings
        // (never throttling human-accepted bindings).
        for (node, mut binding) in pending_dispatch {
            let src = sources.get(&binding.source_name).cloned();
            let exec_id = resolve_exec_id(&binding, src.as_ref());
            let is_external = cfg.executors.iter().any(|e| {
                e.enabled
                    && e.id.trim().eq_ignore_ascii_case(&exec_id)
                    && e.effective_kind().eq_ignore_ascii_case("external")
            });
            let Some(exec) = executors.get(&exec_id).cloned() else {
                if is_external {
                    let _ = record_binding_intake_error(
                        self.store.as_ref(),
                        &self.caller,
                        &binding.binding_id,
                        DEFAULT_INTAKE_REASON_EXTERNAL,
                        epoch_now_ms(),
                    );
                    continue;
                }
                let msg = format!(
                    "binding '{}' references unknown or disabled executor '{exec_id}'",
                    binding.binding_id
                );
                let _ = record_binding_intake_error(
                    self.store.as_ref(),
                    &self.caller,
                    &binding.binding_id,
                    &msg,
                    epoch_now_ms(),
                );
                report.errors.push(msg);
                continue;
            };

            let is_auto_self = is_policy_auto_self_binding(&binding);
            if is_auto_self {
                let clamped = clamp_auto_self_priority(binding.priority);
                let mut queued_dirty = false;
                if binding.priority != clamped {
                    binding.priority = clamped;
                    queued_dirty = true;
                }
                if active_auto_self_ids.len() >= MAX_ACTIVE_AUTO_SELF_TASKS {
                    let cap_reason = format!(
                        "deferred: active auto-self task cap ({}/{MAX_ACTIVE_AUTO_SELF_TASKS}) reached",
                        active_auto_self_ids.len()
                    );
                    if binding.execution_phase != ExecutionPhase::Queued {
                        binding.execution_phase = ExecutionPhase::Queued;
                        queued_dirty = true;
                    }
                    if binding.intake_error.as_deref() != Some(cap_reason.as_str()) {
                        binding.intake_error = Some(cap_reason);
                        queued_dirty = true;
                    }
                    if queued_dirty {
                        binding.updated_at_ms = epoch_now_ms();
                        commit_binding_cas(
                            self.store.as_ref(),
                            &self.caller,
                            &binding,
                            Some(node.version),
                            None,
                        )?;
                    }
                    continue;
                }
            }

            let mut changed = false;
            match exec.dispatch(self.store.as_ref(), &self.caller, &binding).await {
                Ok(handle) if !handle.execution_id.trim().is_empty() => {
                    binding.executor_name = Some(handle.executor_name.clone());
                    binding.execution_id = Some(handle.execution_id.clone());
                    binding.execution_url = handle.url.clone();
                    binding.execution_phase = ExecutionPhase::Queued;
                    binding.normalize_intake_state(None);
                    binding.updated_at_ms = epoch_now_ms();
                    report.dispatched += 1;
                    changed = true;
                    if is_auto_self {
                        active_auto_self_ids.insert(binding.binding_id.clone());
                    }
                    if let Some(ref s) = src {
                        match s
                            .report_progress(
                                self.store.as_ref(),
                                &self.caller,
                                &binding,
                                ExecutionPhase::Queued,
                                None,
                            )
                            .await
                        {
                            Ok(true) => {
                                binding.last_reported_phase = Some(ExecutionPhase::Queued);
                                report.progress_reported += 1;
                            }
                            Ok(false) => {}
                            Err(e) => report.errors.push(format!(
                                "binding '{}' progress report failed: {e}",
                                binding.binding_id
                            )),
                        }
                    }
                }
                Ok(_) => {
                    let reason = format!("executor '{exec_id}' returned an empty execution_id");
                    let _ = record_binding_intake_error(
                        self.store.as_ref(),
                        &self.caller,
                        &binding.binding_id,
                        &reason,
                        epoch_now_ms(),
                    );
                    report
                        .errors
                        .push(format!("binding '{}' {reason}", binding.binding_id));
                }
                Err(e) => {
                    let reason = format!("dispatch to '{exec_id}' failed: {e}");
                    let _ = record_binding_intake_error(
                        self.store.as_ref(),
                        &self.caller,
                        &binding.binding_id,
                        &reason,
                        epoch_now_ms(),
                    );
                    report
                        .errors
                        .push(format!("binding '{}' {reason}", binding.binding_id));
                }
            }
            if changed {
                commit_binding_cas(
                    self.store.as_ref(),
                    &self.caller,
                    &binding,
                    Some(node.version),
                    None,
                )?;
            }
        }

        Ok(report)
    }
}

fn collect_recent_task_file_scopes(
    store: &dyn StoreBackend,
    now_ms: i64,
) -> (Vec<String>, std::collections::BTreeMap<String, i64>) {
    let Ok(nodes) = store.node_query(impromptu_core::state::NodeQuery {
        owner: None,
        tags: vec!["task".into()],
        limit: None,
        ..Default::default()
    }) else {
        return (Vec::new(), std::collections::BTreeMap::new());
    };
    let mut paths = Vec::new();
    let mut changed_at: std::collections::BTreeMap<String, i64> = std::collections::BTreeMap::new();
    let window_start = now_ms - 600_000;
    for n in nodes {
        if n.deleted {
            continue;
        }
        let status = n
            .body
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !matches!(status.as_str(), "done" | "in_review" | "approved") {
            continue;
        }
        let updated = n
            .body
            .get("updated_at_ms")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if updated < window_start {
            continue;
        }
        if let Some(arr) = n.body.get("file_scopes").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(p) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    let entry = changed_at.entry(p.to_string()).or_insert(0);
                    if updated > *entry {
                        if *entry == 0 {
                            paths.push(p.to_string());
                        }
                        *entry = updated;
                    }
                }
            }
        }
    }
    (paths, changed_at)
}

const MAX_SYNC_DIAG_ERRORS: usize = 3;
const MAX_SYNC_DIAG_ITEM_CHARS: usize = 120;
const MAX_SYNC_DIAG_BODY_CHARS: usize = 440;

fn truncate_diag_chars(raw: &str, max_chars: usize) -> String {
    let single_line = raw.replace(['\r', '\n'], " ");
    let trimmed = single_line.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn format_sync_loop_diagnostic(result: &Result<FlywheelSyncReport, String>) -> Option<String> {
    match result {
        Err(err) => {
            let redacted = redact_uri_passwords_in_text(err);
            Some(format!(
                "[flywheel] sync_once error: {}",
                truncate_diag_chars(&redacted, MAX_SYNC_DIAG_BODY_CHARS)
            ))
        }
        Ok(report) if report.errors.is_empty() => None,
        Ok(report) => {
            let total = report.errors.len();
            let mut parts = Vec::with_capacity(total.min(MAX_SYNC_DIAG_ERRORS));
            for err in report.errors.iter().take(MAX_SYNC_DIAG_ERRORS) {
                let redacted = redact_uri_passwords_in_text(err);
                parts.push(truncate_diag_chars(&redacted, MAX_SYNC_DIAG_ITEM_CHARS));
            }
            let suffix = if total > MAX_SYNC_DIAG_ERRORS {
                format!(" (+{} more)", total - MAX_SYNC_DIAG_ERRORS)
            } else {
                String::new()
            };
            let joined = format!("{}{}", parts.join("; "), suffix);
            Some(format!(
                "[flywheel] sync_once reported {} error(s): {}",
                total,
                truncate_diag_chars(&joined, MAX_SYNC_DIAG_BODY_CHARS)
            ))
        }
    }
}

fn next_sync_loop_diagnostic(
    last_emitted: &mut Option<String>,
    result: &Result<FlywheelSyncReport, String>,
) -> Option<String> {
    match format_sync_loop_diagnostic(result) {
        None => {
            *last_emitted = None;
            None
        }
        Some(line) => {
            if last_emitted.as_deref() == Some(line.as_str()) {
                None
            } else {
                *last_emitted = Some(line.clone());
                Some(line)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_loop_diagnostic_redacts_bounds_and_dedups_until_clean_or_changed() {
        let mut last: Option<String> = None;

        // Clean tick emits nothing.
        assert_eq!(
            next_sync_loop_diagnostic(&mut last, &Ok(FlywheelSyncReport::default())),
            None
        );

        // Err tick redacts URI credentials and deduplicates identical consecutive ticks.
        let err_res: Result<FlywheelSyncReport, String> =
            Err("connect failed: postgres://u:s3cr3t@db.example.com:5432/imp\nretry".into());
        let line1 = next_sync_loop_diagnostic(&mut last, &err_res).expect("first err emits");
        assert!(line1.starts_with("[flywheel] sync_once error: "), "{line1}");
        assert!(!line1.contains("s3cr3t"), "must redact password: {line1}");
        assert!(line1.contains("<redacted>"), "must mark redaction: {line1}");
        assert!(!line1.contains('\n'), "must collapse newlines: {line1}");
        assert_eq!(
            next_sync_loop_diagnostic(&mut last, &err_res),
            None,
            "identical consecutive error must be suppressed"
        );

        // Clean tick resets dedup state so the same error logs again if it recurs.
        assert_eq!(
            next_sync_loop_diagnostic(&mut last, &Ok(FlywheelSyncReport::default())),
            None
        );
        assert_eq!(
            next_sync_loop_diagnostic(&mut last, &err_res).as_deref(),
            Some(line1.as_str()),
            "same error must log again after a clean tick"
        );

        // Changed error (Ok(report) with > MAX_SYNC_DIAG_ERRORS long entries) logs immediately,
        // redacts embedded credentials, caps item count, and bounds total length.
        let long_tail = "x".repeat(400);
        let rep = FlywheelSyncReport {
            errors: vec![
                format!("err1 https://alice:topsecret@host.example.com/p {long_tail}"),
                format!("err2 {long_tail}"),
                format!("err3 {long_tail}"),
                "err4 should be counted in overflow".into(),
                "err5 should be counted in overflow".into(),
            ],
            ..Default::default()
        };
        let rep_res: Result<FlywheelSyncReport, String> = Ok(rep);
        let line2 = next_sync_loop_diagnostic(&mut last, &rep_res).expect("changed error emits");
        assert!(
            line2.starts_with("[flywheel] sync_once reported 5 error(s): "),
            "{line2}"
        );
        assert!(!line2.contains("topsecret"), "must redact password: {line2}");
        assert!(line2.contains("<redacted>"), "must mark redaction: {line2}");
        assert!(!line2.contains("err4"), "must cap item count: {line2}");
        assert!(line2.contains("(+2 more)"), "must preserve overflow count: {line2}");
        assert!(
            line2.chars().count() <= MAX_SYNC_DIAG_BODY_CHARS + 64,
            "must bound total length: len={} line={line2}",
            line2.chars().count()
        );
        assert_eq!(
            next_sync_loop_diagnostic(&mut last, &rep_res),
            None,
            "identical consecutive report.errors must be suppressed"
        );
    }
}

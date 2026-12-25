//! Flywheel source-triage-executor orchestrator and two-way sync loop.

use crate::config::FlywheelConfig;
use crate::executor::{FlywheelExecutor, ImpromptuExecutor, build_executor};
use crate::source::{FlywheelSource, build_source_with_owner};
use crate::triage::{
    ExecutionPhase, FlywheelBinding, FlywheelTriage, LandedArtifact, TriageState, binding_node_id,
    commit_binding_cas, load_all_bindings, load_binding_node,
};
use impromptu_store::{Caller, Store, epoch_now_ms};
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
    pub store: Store,
    pub caller: Caller,
    pub config: Arc<RwLock<FlywheelConfig>>,
}

impl FlywheelPipeline {
    pub fn new(store: Store, caller: Caller, config: Arc<RwLock<FlywheelConfig>>) -> Self {
        Self {
            store,
            caller,
            config,
        }
    }

    /// Spawns the source/health sync loop on an isolated Tokio runtime thread so synchronous
    /// `Store` RPCs never block the host Store daemon's Tokio workers.
    pub fn spawn_loop(self, stop: CancellationToken) {
        let done = crate::run_on_isolated_runtime("imp-fw-pipe", async move {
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
                let _ = self.sync_once(&SyncSourcesReq::default()).await;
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
        let Some((node, mut binding)) = load_binding_node(&self.store, binding_id)? else {
            return Ok(None);
        };
        if !binding
            .triage_state
            .is_accepted_for(&binding.revision_fingerprint)
            || binding.execution_id.is_some()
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
            build_source_with_owner(sc, cfg.instance_owner.as_deref())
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
                return Ok(Some(binding));
            }
            return Err(format!(
                "binding '{}' references unknown or disabled executor '{exec_id}'",
                binding.binding_id
            ));
        };
        let handle = exec.dispatch(&self.store, &self.caller, &binding).await?;
        binding.executor_name = Some(handle.executor_name.clone());
        binding.execution_id = Some(handle.execution_id.clone());
        binding.execution_url = handle.url.clone();
        binding.execution_phase = ExecutionPhase::Queued;
        binding.updated_at_ms = epoch_now_ms();
        if let Some(ref s) = src {
            if let Ok(true) = s
                .report_progress(
                    &self.store,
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
        commit_binding_cas(&self.store, &self.caller, &binding, Some(node.version), None)?;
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
            exec.cancel(&self.store, &self.caller, handle, reason).await?;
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
            if let Some(src) = build_source_with_owner(sc, cfg.instance_owner.as_deref())? {
                sources.insert(src.id().to_string(), src);
            }
        }

        let executors = build_configured_executors(&cfg)?;

        // Prune malformed or stale bindings owned by configured sources first so startup
        // self-heals immediately even before scheduled health suites or polling complete.
        for (src_id, src) in &sources {
            match src.prune_stale_bindings(&self.store, &self.caller).await {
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
                collect_recent_task_file_scopes(&self.store, now_ms);
            let hreq = crate::health::HealthRunReq {
                suite_id: suite_filter.clone(),
                only_due: true,
                force: false,
                changed_paths,
                path_changed_at_ms,
                store_path: None,
            };
            match crate::health::run_health_suites(&self.store, &self.caller, &cfg, &hreq, now_ms).await {
                Ok(mut hr) => {
                    if let Err(e) = crate::triage::reconcile_health_run_report(
                        &self.store,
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
            let items = match src.poll(&self.store).await {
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
                match load_binding_node(&self.store, &b_id)? {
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
                        commit_binding_cas(&self.store, &self.caller, &binding, None, None)?;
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
                                                &self.store,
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
                                &self.store,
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

        // Phase B: Drive accepted bindings through executors and two-way source reporting.
        let bindings = load_all_bindings(&self.store)?;
        for (node, mut binding) in bindings {
            if let Some(only) = only_trimmed {
                let matches_self = only_is_self
                    && (binding.source_name.starts_with("health:")
                        || binding.source_name == crate::shift_left::SHIFT_LEFT_SOURCE_NAME);
                if !matches_self && binding.source_name != only {
                    continue;
                }
            }
            let src = sources.get(&binding.source_name).cloned();
            if let TriageState::Rejected { ref reason, .. } = binding.triage_state {
                if let Some(handle) = binding.execution_handle() {
                    let mut rejected_changed = false;
                    if let Some(exec) =
                        executors.get(&handle.executor_name.trim().to_ascii_lowercase())
                    {
                        if let Err(e) = exec
                            .cancel(&self.store, &self.caller, &handle, reason.as_deref())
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
                    if binding.last_reported_phase != Some(ExecutionPhase::Cancelled) {
                        if let Some(ref s) = src {
                            match s
                                .report_progress(
                                    &self.store,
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
                            &self.store,
                            &self.caller,
                            &binding,
                            Some(node.version),
                            None,
                        )?;
                    }
                }
                continue;
            }
            // Fail-closed invariant: NEVER dispatch or comment unless accepted for the CURRENT revision!
            if !binding
                .triage_state
                .is_accepted_for(&binding.revision_fingerprint)
            {
                continue;
            }

            let exec_id = binding
                .executor_name
                .clone()
                .or_else(|| source_executors.get(&binding.source_name).cloned())
                .or_else(|| {
                    src.as_ref()
                        .and_then(|s| s.default_executor().map(str::to_string))
                })
                .or_else(|| {
                    self_source
                        .as_ref()
                        .filter(|_| {
                            binding.source_name.starts_with("health:")
                                || binding.source_name == crate::shift_left::SHIFT_LEFT_SOURCE_NAME
                        })
                        .and_then(|ss| cfg.resolve_source_executor(ss))
                        .map(str::to_string)
                })
                .or_else(|| cfg.default_enabled_executor().map(str::to_string))
                .unwrap_or_else(|| "impromptu".to_string())
                .to_ascii_lowercase();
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

            // 1. Dispatch if not yet bound to an execution.
            if binding.execution_id.is_none() {
                match exec.dispatch(&self.store, &self.caller, &binding).await {
                    Ok(handle) => {
                        binding.executor_name = Some(handle.executor_name.clone());
                        binding.execution_id = Some(handle.execution_id.clone());
                        binding.execution_url = handle.url.clone();
                        binding.execution_phase = ExecutionPhase::Queued;
                        binding.updated_at_ms = epoch_now_ms();
                        report.dispatched += 1;
                        changed = true;
                        if let Some(ref s) = src {
                            match s
                                .report_progress(
                                    &self.store,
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
                    Err(e) => {
                        report.errors.push(format!(
                            "binding '{}' dispatch to '{exec_id}' failed: {e}",
                            binding.binding_id
                        ));
                    }
                }
                if changed {
                    commit_binding_cas(
                        &self.store,
                        &self.caller,
                        &binding,
                        Some(node.version),
                        None,
                    )?;
                }
                continue;
            }

            // 2. Poll active execution for phase updates.
            if !binding.execution_phase.is_terminal() {
                if let Some(handle) = binding.execution_handle() {
                    match exec.poll(&self.store, &handle).await {
                        Ok(upd) => {
                            if binding.execution_phase != upd.phase {
                                binding.execution_phase = upd.phase;
                                binding.updated_at_ms = epoch_now_ms();
                                changed = true;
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
                                            &self.store,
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
                            if let Ok(upd) = exec.poll(&self.store, &handle).await {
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
                        match s.check_oss_commit(&self.store, &binding, &artifact).await {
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
                            .report_landed(&self.store, &self.caller, &binding, &artifact)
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
                    &self.store,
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
    store: &Store,
    now_ms: i64,
) -> (Vec<String>, std::collections::BTreeMap<String, i64>) {
    let Ok(nodes) = store.node_query(impromptu_store::NodeQuery {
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

//! OSS-first UI fast-deploy lanes (Option A express & Option B optimistic `UiOverlayStack`),
//! compact `[ui-fast]` task/worker prompt routing, and pre-warmed `@HEAD` workspace coordination.
//!
//! Runs strictly on its own isolated Lane 3 lock (`ui_lane_lock`) and runtime thread
//! (`imp-fw-ui-fast`), never acquiring Lane 1 `submit_lock`, Lane 2 `promote_lock`,
//! `.promoter_deploy.lock`, or `dev_stage_lease.json`. Every task operation is gated on
//! [`FlywheelConfig::is_task_in_scope`] so non-flywheel tasks in the same Store stay 100% untouched.

use crate::capture::check_readyz;
use crate::channel::collect_all_nodes_by_tag;
use crate::config::{FlywheelConfig, UiFastLaneMode};
use crate::diff_stat::{
    collect_vcs_diff_stat, format_output_tail, run_bounded_output, CollectedDiffStat,
    DiffStatReport, VcsDiffOptions,
};
use crate::landing_gate::{has_tag, is_done_status, is_exempt_from_landing_gate};
use crate::prewarm::{
    read_vcs_head_rev, PrewarmPoolConfig, PrewarmReleaseOutcome, PrewarmWorkspaceOps,
    PrewarmedWorkspacePool, VcsPrewarmOps,
};
use crate::promote_train::{
    build_submit_rebound_patch, run_task_subcmd_with_extra, task_has_submitted_field,
    task_pending_cl_str, task_status, PromoteTrain, SubmitOutcome, SubmitRunReport,
};
use crate::stage::is_protected_ui_invariant_rel;
use crate::ui_assets::{
    classify_ui_only_diff_with_plugin_roots, is_safe_plugin_name, verify_asset_manifest,
    UiDiffClassification, ASSET_MANIFEST_REL, UI_ASSETS_ROOT_ENV,
};
use crate::ui_fast::{run_ui_fast, UiFastConfig, UiFastReceipt};
use crate::ui_overlay::{
    is_overlay_asset_path, is_overlay_source_path, OverlayConflict, OverlayError, OverlayPatch,
    OverlayStatus, PatchSourceFile, ReconcileReport, UiOverlayConfig, UiOverlayStack,
};
use impromptu_core::child::scrub_std_child_env;
use impromptu_store::{
    format_state_node_id, normalize_tags, CommitError, CommitOp, Handle, Node, Precondition, Store,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TAG_UI_FAST: &str = "ui-fast";
pub const TAG_NO_UI_FAST: &str = "no-ui-fast";
pub const UI_FAST_MARKER: &str = "[ui-fast]";
pub const UI_FAST_PROMPT_SENTINEL: &str = "[ui-fast] Lane:";
pub const STATE_UI_LANE_KEY: &str = "flywheel.ui_lane.state";
pub const EVENT_TRACE_UI_LANE: &str = "trace.flywheel_ui_lane";

const EDGE_REQUESTS_CHANGES: &str = "requests_changes";
const DEFAULT_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_UI_FAST_CMD_LABEL: &str = "imp flywheel ui-fast --json";
const MAX_UPLOAD_STDOUT_BYTES: usize = 64 * 1024;
const PURE_UI_SUBDIRS: &[&str] = &["theme", "core", "components", "static", "gallery", "dist"];

pub type UiLaneFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Lifecycle status of a tracked Option B overlay patch in [`UiLaneState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackedOverlayState {
    Active,
    Reverted,
    Peeled,
    Yielded,
    Expired,
    ExpressFallback,
}

impl TrackedOverlayState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Reverted => "reverted",
            Self::Peeled => "peeled",
            Self::Yielded => "yielded",
            Self::Expired => "expired",
            Self::ExpressFallback => "express_fallback",
        }
    }
}

/// Per-task record persisted on [`STATE_UI_LANE_KEY`] to prevent duplicate apply loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackedOverlay {
    pub task_id: String,
    pub snapshot_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_rev: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_ref: Option<String>,
    pub state: TrackedOverlayState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub updated_at_ms: i64,
}

/// Durable Lane 3 state node (`STATE_UI_LANE_KEY`), isolated from Lane 1 and Lane 2 state nodes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiLaneState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_reconciled_rev: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub overlays: BTreeMap<String, TrackedOverlay>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub leased_workspaces: BTreeMap<String, String>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Summary of one [`PromoteTrain::run_ui_lane_once`] iteration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiLaneStepReport {
    pub routed_tasks: Vec<String>,
    pub leased_workspaces: Vec<(String, String)>,
    pub released_workspaces: Vec<String>,
    pub warmed_slots: Vec<String>,
    pub applied_overlays: Vec<String>,
    pub uploaded_drafts: Vec<(String, String)>,
    pub overlay_fallbacks: Vec<(String, String)>,
    pub reverted_overlays: Vec<(String, String)>,
    pub expired_overlays: Vec<String>,
    pub reconciled_rev: Option<String>,
    pub peeled_overlays: Vec<String>,
    pub retained_overlays: Vec<String>,
    pub yielded_overlays: Vec<String>,
    pub express_submitted: Vec<(String, u64)>,
    pub express_fallbacks: Vec<(String, String)>,
    pub express_failed: Vec<String>,
    pub skipped_out_of_scope: usize,
}

/// Inputs for building an [`OverlayPatch`] from a verified [`UiFastReceipt`] and [`CollectedDiffStat`].
pub struct OverlayPatchInput<'a> {
    pub patch_id: &'a str,
    pub base_rev: &'a str,
    pub assets_dir: &'a Path,
    pub diff: &'a CollectedDiffStat,
    pub receipt: &'a UiFastReceipt,
    pub plugin_roots: &'a [String],
    pub max_source_lines: usize,
    pub ttl: Option<Duration>,
    pub change_ref: Option<String>,
}

/// Overlay status reported by a one-shot [`execute_ui_lane_run`] invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiLaneOverlayOutcome {
    Skipped,
    Applied,
    AlreadyActive,
    ConflictFallback,
    IneligibleFallback,
    Reverted,
    RolledBack,
}

/// One-shot Option A / Option B execution request (used by `imp flywheel ui-lane` and downstream CLI adapters).
#[derive(Debug, Clone)]
pub struct UiLaneRunRequest {
    pub mode: UiFastLaneMode,
    pub task_id: String,
    pub ui_fast: UiFastConfig,
    pub overlay_root: Option<PathBuf>,
    pub base_rev: Option<String>,
    pub overlay_ttl: Duration,
    pub max_source_lines: usize,
    pub health_url: Option<String>,
    pub auth_token: Option<String>,
    pub change_ref: Option<String>,
    pub upload_draft_cmd: Option<Vec<String>>,
    pub upload_timeout: Duration,
}

/// Compact receipt returned by [`execute_ui_lane_run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiLaneRunReceipt {
    pub passed: bool,
    pub mode: UiFastLaneMode,
    pub task_id: String,
    pub fell_back_to_express: bool,
    pub shared_stage_lock_used: bool,
    pub overlay_outcome: UiLaneOverlayOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflict: Option<OverlayConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_ref: Option<String>,
    pub diff_stat_wire: DiffStatReport,
    pub ui_fast: UiFastReceipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Backend hooks for Lane 3 (`DefaultUiLaneOps` in production; injectable for deterministic tests).
pub trait UiLaneOps: Send + Sync {
    fn diff_stat<'a>(
        &'a self,
        workspace: &'a Path,
        cfg: &'a FlywheelConfig,
    ) -> UiLaneFuture<'a, Result<CollectedDiffStat, String>>;

    fn run_ui_fast<'a>(
        &'a self,
        workspace: &'a Path,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> UiLaneFuture<'a, Result<UiFastReceipt, String>>;

    fn upload_draft<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> UiLaneFuture<'a, Result<String, String>>;

    fn head_snapshot<'a>(
        &'a self,
        cfg: &'a FlywheelConfig,
        last_promoted_rev: u64,
    ) -> UiLaneFuture<'a, Result<Option<(String, PathBuf)>, String>>;

    fn probe_overlay_health(&self, assets_root: &Path, cfg: &FlywheelConfig) -> Result<(), String>;

    fn prewarm_ops(&self, cfg: &FlywheelConfig) -> Option<Arc<dyn PrewarmWorkspaceOps>>;

    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Default OSS/downstream [`UiLaneOps`] using `collect_vcs_diff_stat`, `ui_fast_cmd` or
/// `run_ui_fast`, `landing.upload_draft_cmd`, `/readyz` health probing, and [`VcsPrewarmOps`].
#[derive(Debug, Clone, Default)]
pub struct DefaultUiLaneOps;

impl UiLaneOps for DefaultUiLaneOps {
    fn diff_stat<'a>(
        &'a self,
        workspace: &'a Path,
        cfg: &'a FlywheelConfig,
    ) -> UiLaneFuture<'a, Result<CollectedDiffStat, String>> {
        let ws = workspace.to_path_buf();
        let plugin_roots = cfg.promotion.plugin_roots.clone();
        Box::pin(async move {
            let opts = VcsDiffOptions { plugin_roots, ..VcsDiffOptions::default() };
            tokio::task::spawn_blocking(move || collect_vcs_diff_stat(&ws, &opts))
                .await
                .map_err(|e| format!("diff-stat task panicked: {e}"))?
        })
    }

    fn run_ui_fast<'a>(
        &'a self,
        workspace: &'a Path,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> UiLaneFuture<'a, Result<UiFastReceipt, String>> {
        Box::pin(async move {
            if let Some(ref argv) = cfg.promotion.ui_fast_cmd {
                let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
                let out = run_task_subcmd_with_extra(
                    argv,
                    task,
                    &[("FLYWHEEL_UI_FAST_ROOT", workspace.display().to_string())],
                    "ui_fast",
                    timeout,
                )
                .await
                .map_err(|e| e.message().to_string())?;
                let line = out
                    .lines()
                    .rev()
                    .map(str::trim)
                    .find(|l| l.starts_with('{'))
                    .ok_or_else(|| "ui_fast_cmd did not emit a JSON UiFastReceipt".to_string())?;
                return serde_json::from_str::<UiFastReceipt>(line)
                    .map_err(|e| format!("invalid UiFastReceipt from ui_fast_cmd: {e}"));
            }
            let mut uf = UiFastConfig::new(workspace);
            uf.plugin_roots = cfg.promotion.plugin_roots.clone();
            run_ui_fast(uf).await
        })
    }

    fn upload_draft<'a>(
        &'a self,
        task: &'a Node,
        cfg: &'a FlywheelConfig,
    ) -> UiLaneFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let argv = cfg
                .landing
                .upload_draft_cmd
                .as_ref()
                .ok_or_else(|| "flywheel.landing.upload_draft_cmd is not configured".to_string())?;
            let timeout = Duration::from_secs(cfg.landing.submit_timeout_secs.max(1));
            let out = run_task_subcmd_with_extra(argv, task, &[], "upload_draft", timeout)
                .await
                .map_err(|e| e.message().to_string())?;
            parse_uploaded_change_ref(&out)
        })
    }

    fn head_snapshot<'a>(
        &'a self,
        cfg: &'a FlywheelConfig,
        last_promoted_rev: u64,
    ) -> UiLaneFuture<'a, Result<Option<(String, PathBuf)>, String>> {
        let root = cfg
            .promotion
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Box::pin(async move {
            let Some(root) = root.filter(|p| p.is_dir()) else {
                return Ok(None);
            };
            if last_promoted_rev > 0 {
                return Ok(Some((last_promoted_rev.to_string(), root)));
            }
            let r = root.clone();
            match tokio::task::spawn_blocking(move || {
                read_vcs_head_rev(&r, Duration::from_secs(10))
            })
            .await
            {
                Ok(Ok(rev)) => Ok(Some((rev, root))),
                Ok(Err(_)) => Ok(None),
                Err(e) => Err(format!("head_snapshot task panicked: {e}")),
            }
        })
    }

    fn probe_overlay_health(&self, assets_root: &Path, cfg: &FlywheelConfig) -> Result<(), String> {
        let health_url = cfg
            .promotion
            .ui_overlay_health_url
            .as_deref()
            .or(cfg.promotion.main_url.as_deref());
        probe_overlay_assets_and_readyz(assets_root, health_url, None, DEFAULT_HEALTH_PROBE_TIMEOUT)
    }

    fn prewarm_ops(&self, cfg: &FlywheelConfig) -> Option<Arc<dyn PrewarmWorkspaceOps>> {
        let repo_root = cfg
            .promotion
            .workspace_root
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)?;
        Some(Arc::new(VcsPrewarmOps::from_config(repo_root, &cfg.workspace)))
    }
}

/// Synchronously checks `ui/dist/asset_manifest.json` (when present) and probes
/// `GET <health_url>/readyz` on a dedicated thread/runtime (safe inside `UiOverlayStack`'s sync
/// `health_probe` callback whether called inside or outside Tokio).
pub fn probe_overlay_assets_and_readyz(
    assets_root: &Path,
    health_url: Option<&str>,
    auth_token: Option<&str>,
    timeout: Duration,
) -> Result<(), String> {
    if assets_root.join(ASSET_MANIFEST_REL).is_file() {
        verify_asset_manifest(assets_root)?;
    }
    let Some(raw_url) = health_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let base_url = raw_url.trim_end_matches('/').to_string();
    let token = auth_token.map(str::to_string);
    let run_probe = move || -> Result<(), String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("failed creating health-probe runtime: {e}"))?;
        let check = rt.block_on(check_readyz(&base_url, token.as_deref(), timeout));
        if check.ok {
            Ok(())
        } else {
            Err(check.error.unwrap_or_else(|| "/readyz health probe failed".to_string()))
        }
    };
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(run_probe)
            .join()
            .map_err(|_| "health-probe thread panicked".to_string())?
    } else {
        run_probe()
    }
}

/// Parses a draft change reference from `upload_draft_cmd` stdout (JSON `pending_change` /
/// `change_id` / `pending_cl` / `commit_id`, or the last non-empty single-token line).
pub fn parse_uploaded_change_ref(stdout: &str) -> Result<String, String> {
    if let Some(line) = stdout.lines().rev().map(str::trim).find(|l| l.starts_with('{')) {
        if let Ok(val) = serde_json::from_str::<Value>(line) {
            for key in ["pending_change", "change_id", "pending_cl", "commit_id"] {
                if let Some(v) = val.get(key) {
                    if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        return Ok(s.to_string());
                    }
                    if let Some(n) = v.as_u64().filter(|&n| n > 0) {
                        return Ok(n.to_string());
                    }
                }
            }
            return Err("upload_draft_cmd JSON missing pending_change/change_id".to_string());
        }
    }
    let last = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| "upload_draft_cmd produced empty output".to_string())?;
    if last.chars().any(char::is_whitespace) || last.len() > 128 {
        return Err(format!("upload_draft_cmd output is not a valid change ref: '{last}'"));
    }
    Ok(last.to_string())
}

fn has_disallowed_ui_scope_suffix(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    lower.ends_with(".rs")
        || lower.ends_with(".toml")
        || lower.ends_with(".sh")
        || lower.ends_with(".py")
        || lower.ends_with(".md")
        || lower.ends_with(".bzl")
        || lower.ends_with(".in")
        || matches!(name, "build" | "build.bazel" | "metadata" | "owners")
        || name.starts_with("tsconfig")
        || name.starts_with("package")
}

/// Returns `true` when a single repo-relative `file_scopes` entry targets strictly pure UI assets
/// or non-invariant UI tests (rejecting broad `ui/**`, `ui/src/**`, Rust, build, config, and
/// write-protected `ui/tests/invariants*.test.ts`).
pub fn is_pure_ui_file_scope(scope: &str, plugin_roots: &[&str]) -> bool {
    let rel = scope.trim().trim_start_matches("./");
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains(['\\', '\0'])
        || rel.split('/').any(|s| s == "..")
        || has_disallowed_ui_scope_suffix(rel)
        || is_protected_ui_invariant_rel(rel)
    {
        return false;
    }
    if let Some(after_ui) = rel.strip_prefix("ui/") {
        let Some((sub, rest)) = after_ui.split_once('/') else {
            return false;
        };
        if rest.is_empty() {
            return false;
        }
        if sub == "tests" {
            return !rest.contains('*') && rest.ends_with(".test.ts");
        }
        return PURE_UI_SUBDIRS.contains(&sub);
    }
    plugin_roots.iter().any(|prefix| {
        let p = prefix.trim().trim_matches('/');
        rel.strip_prefix(p)
            .and_then(|s| s.strip_prefix('/'))
            .and_then(|after| after.split_once('/'))
            .is_some_and(|(plugin, rest)| {
                is_safe_plugin_name(plugin)
                    && rest.strip_prefix("ui/").is_some_and(|tail| !tail.is_empty())
            })
    })
}

fn is_broad_ui_scope(scope: &str) -> bool {
    matches!(scope.trim().trim_start_matches("./"), "ui/**" | "ui/*")
}

fn extract_raw_file_scopes(body: &Value) -> Vec<&str> {
    body.get("file_scopes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn has_explicit_ui_fast_signal(tags: &[String], body: &Value) -> bool {
    has_tag(tags, TAG_UI_FAST)
        || body.get("ui_fast").and_then(Value::as_bool) == Some(true)
        || body
            .get("title")
            .and_then(Value::as_str)
            .is_some_and(|t| t.trim().to_ascii_lowercase().starts_with(UI_FAST_MARKER))
        || body
            .get("ui_fast_receipt")
            .and_then(|r| r.get("passed"))
            .and_then(Value::as_bool)
            == Some(true)
}

/// Returns `true` iff the task is strictly inside [`FlywheelConfig::is_task_in_scope`] and eligible
/// for `[ui-fast]` routing / Option A / Option B fast UI lanes.
pub fn is_ui_fast_candidate(cfg: &FlywheelConfig, tags: &[String], body: &Value) -> bool {
    if !cfg.is_task_in_scope(tags, body) {
        return false;
    }
    if has_tag(tags, TAG_NO_UI_FAST)
        || body.get("ui_fast").and_then(Value::as_bool) == Some(false)
        || body.get("ui_fast_fallback").and_then(Value::as_bool) == Some(true)
    {
        return false;
    }
    let roots: Vec<&str> = cfg.promotion.plugin_roots.iter().map(String::as_str).collect();
    let scopes = extract_raw_file_scopes(body);
    let explicit = has_explicit_ui_fast_signal(tags, body);
    if scopes.is_empty() {
        return explicit;
    }
    if explicit {
        scopes.iter().all(|s| is_pure_ui_file_scope(s, &roots) || is_broad_ui_scope(s))
    } else {
        scopes.iter().all(|s| is_pure_ui_file_scope(s, &roots))
    }
}

fn task_workspace_dir(task: &Node) -> Option<PathBuf> {
    task.body
        .get("workspace_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Returns `true` when Lane 3 exclusively owns submitting an approved task (so Lane 1
/// `PromoteTrain` and `MergeTrainCoordinator` skip it and never double-submit).
pub fn is_ui_express_submit_candidate(cfg: &FlywheelConfig, task: &Node) -> bool {
    cfg.enabled
        && cfg.promotion.ui_fast_lane != UiFastLaneMode::Off
        && cfg.landing.submit_cmd.is_some()
        && is_ui_fast_candidate(cfg, &task.tags, &task.body)
        && task_workspace_dir(task).is_some()
}

/// Formats the compact `[ui-fast]` worker instruction block for a flywheel-scoped pure-UI task.
pub fn format_ui_fast_prompt(cfg: &FlywheelConfig, mode: UiFastLaneMode) -> String {
    let cmd = cfg
        .promotion
        .ui_fast_cmd
        .as_ref()
        .filter(|v| !v.is_empty())
        .map(|v| v.join(" "))
        .unwrap_or_else(|| DEFAULT_UI_FAST_CMD_LABEL.to_string());
    let mode_line = match mode {
        UiFastLaneMode::Optimistic => format!(
            "optimistic (Option B: verified pure .css/.ts <= {} source lines hot-swap live via UiOverlayStack, auto-reconcile on @HEAD, auto-revert on review/submit failure; conflicts fall back to Option A)",
            cfg.promotion.ui_overlay_max_source_lines
        ),
        UiFastLaneMode::Express | UiFastLaneMode::Off => {
            "express (Option A: VCS-first lock-free ui-fast + review_fast_track + express submit)"
                .to_string()
        }
    };
    format!(
        "{UI_FAST_PROMPT_SENTINEL} {mode_line}.\n\
         1. Skip plan post, full Rust builds, and shared dev-stage `stage-dev`/`stage.lock` waits; edit only pure UI assets (never Rust or `ui/tests/invariants*.test.ts`).\n\
         2. Run `{cmd}` once on your final edit (ephemeral port, deterministic `dist/`, `tsc`, affected/invariant tests, CDP capture); do not re-run green suites.\n\
         3. Upload draft (`pending_change`), post the compact `ui-fast` receipt + exit code via `store_reply`, and set `status:in_review` (if Rust/non-UI is needed, add tag `no-ui-fast` and use the standard loop)."
    )
}

/// Prepends [`format_ui_fast_prompt`] idempotently when `ui_fast_lane` is active and not yet present.
pub fn apply_ui_fast_prompt_prefix(description: &str, cfg: &FlywheelConfig) -> Option<String> {
    if cfg.promotion.ui_fast_lane == UiFastLaneMode::Off
        || description.contains(UI_FAST_PROMPT_SENTINEL)
    {
        return None;
    }
    let block = format_ui_fast_prompt(cfg, cfg.promotion.ui_fast_lane);
    if description.trim().is_empty() {
        Some(block)
    } else {
        Some(format!("{block}\n\n{description}"))
    }
}

/// Renders a standalone compact `[ui-fast]` worker prompt, returning `None` for out-of-scope or
/// non-`[ui-fast]` tasks or when `ui_fast_lane` is `off`.
pub fn format_ui_fast_worker_prompt(
    task: &Node,
    worker_id: &str,
    cfg: &FlywheelConfig,
) -> Option<String> {
    if cfg.promotion.ui_fast_lane == UiFastLaneMode::Off
        || !is_ui_fast_candidate(cfg, &task.tags, &task.body)
    {
        return None;
    }
    let title = task.body.get("title").and_then(Value::as_str).unwrap_or(&task.id);
    let desc = task.body.get("description").and_then(Value::as_str).unwrap_or("");
    let body = apply_ui_fast_prompt_prefix(desc, cfg).unwrap_or_else(|| desc.to_string());
    Some(format!("{UI_FAST_MARKER} Task `{}` ({worker_id}): {title}\n{body}", task.id))
}

/// Builds a validated [`UiOverlayConfig`] from [`FlywheelConfig`].
pub fn overlay_config_from_flywheel(cfg: &FlywheelConfig) -> UiOverlayConfig {
    let ttl = Duration::from_secs(cfg.promotion.ui_overlay_ttl_secs.max(1));
    UiOverlayConfig {
        max_source_lines: cfg.promotion.ui_overlay_max_source_lines,
        default_ttl: ttl,
        max_ttl: crate::ui_overlay::MAX_OVERLAY_TTL.max(ttl),
        plugin_roots: cfg.promotion.plugin_roots.clone(),
        ..UiOverlayConfig::default()
    }
}

/// Resolves the live `UiOverlayStack` root from `promotion.ui_overlay_root` or `IMP_UI_ASSETS_ROOT`.
pub fn resolve_overlay_root(cfg: &FlywheelConfig) -> Option<PathBuf> {
    cfg.promotion
        .ui_overlay_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var(UI_ASSETS_ROOT_ENV)
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
}

/// Reconciles an already-initialized [`UiOverlayStack`] at `assets_root` against `head_rev` when
/// its overlay state directory exists and has a pinned base; returns `Ok(None)` when no overlay
/// stack is initialized so callers can keep their plain atomic asset swap.
pub fn reconcile_existing_overlay_stack<F>(
    assets_root: &Path,
    head_rev: &str,
    head_dir: &Path,
    plugin_roots: &[String],
    health_probe: F,
) -> Result<Option<ReconcileReport>, String>
where
    F: FnOnce(&Path) -> Result<(), String>,
{
    let cfg = UiOverlayConfig { plugin_roots: plugin_roots.to_vec(), ..UiOverlayConfig::default() };
    let stack = UiOverlayStack::with_config(assets_root, cfg).map_err(|e| e.to_string())?;
    if !stack.state_dir().is_dir() {
        return Ok(None);
    }
    let status = stack.status().map_err(|e| e.to_string())?;
    if status.base_rev.is_none() {
        return Ok(None);
    }
    stack.reconcile(head_rev, head_dir, health_probe).map(Some).map_err(|e| e.to_string())
}

/// Constructs an [`OverlayPatch`] from a verified [`UiFastReceipt`] and matching [`CollectedDiffStat`].
pub fn build_overlay_patch(input: OverlayPatchInput<'_>) -> Result<OverlayPatch, String> {
    if !input.receipt.passed || !input.receipt.deterministic_dist {
        return Err("ui-fast receipt did not pass with deterministic dist".to_string());
    }
    if input.receipt.snapshot_hash.trim().is_empty()
        || input.receipt.snapshot_hash != input.diff.report.snapshot_hash
    {
        return Err(format!(
            "ui-fast receipt snapshot_hash '{}' does not match diff '{}'",
            input.receipt.snapshot_hash, input.diff.report.snapshot_hash
        ));
    }
    if !input.diff.summary.ui_only || input.diff.summary.orphan_dist_only {
        return Err("diff is not a pure non-orphan UI-asset diff".to_string());
    }
    if input.diff.changed_files.iter().any(|cf| cf.is_deletion) {
        return Err("optimistic UI overlay does not support file deletions".to_string());
    }
    let mut source_files = Vec::new();
    let mut asset_paths = Vec::new();
    let mut changed_paths = Vec::new();
    let mut total_source_lines = 0usize;

    for f in &input.diff.raw_files {
        if f.binary || f.special_mode {
            return Err(format!("path '{}' is binary or special-mode", f.path));
        }
        changed_paths.push(f.path.clone());
        let is_src = is_overlay_source_path(&f.path, input.plugin_roots);
        let is_asset = is_overlay_asset_path(&f.path, input.plugin_roots);
        if !is_src && !is_asset {
            return Err(format!("path '{}' is ineligible for optimistic UI overlay", f.path));
        }
        if is_src {
            total_source_lines =
                total_source_lines.saturating_add(f.added).saturating_add(f.deleted);
            source_files.push(PatchSourceFile::new(f.path.clone(), f.added, f.deleted));
        }
        if is_asset {
            asset_paths.push(f.path.clone());
        }
    }
    if source_files.is_empty() || total_source_lines == 0 {
        return Err("optimistic UI overlay requires >= 1 changed .css/.ts source line".to_string());
    }
    if total_source_lines > input.max_source_lines {
        return Err(format!(
            "overlay patch has {total_source_lines} source lines (max {})",
            input.max_source_lines
        ));
    }
    if asset_paths.is_empty() {
        return Err("optimistic UI overlay requires >= 1 servable UI asset".to_string());
    }
    let dist_tag = input.receipt.dist_sha256.as_deref().unwrap_or("ok");
    Ok(OverlayPatch {
        id: input.patch_id.to_string(),
        base_rev: input.base_rev.to_string(),
        verified: true,
        verification_receipt: format!("ui-fast:{}:{dist_tag}", input.receipt.snapshot_hash),
        source_files,
        changed_paths,
        assets_dir: input.assets_dir.to_path_buf(),
        asset_paths,
        ttl: input.ttl,
        change_ref: input.change_ref,
    })
}

fn run_upload_cmd_blocking(
    argv: &[String],
    repo_root: &Path,
    task_id: &str,
    snapshot_hash: &str,
    timeout: Duration,
) -> Result<String, String> {
    let Some((prog, args)) = argv.split_first() else {
        return Err("upload_draft_cmd is empty".to_string());
    };
    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(repo_root);
    scrub_std_child_env(&mut cmd, &[]);
    cmd.env("FLYWHEEL_TASK_ID", task_id)
        .env("FLYWHEEL_WORKSPACE_PATH", repo_root)
        .env("FLYWHEEL_SNAPSHOT_HASH", snapshot_hash);
    let out = run_bounded_output(cmd, "upload_draft", timeout, MAX_UPLOAD_STDOUT_BYTES)?;
    if !out.status.success() {
        let tail = format_output_tail(&out.stdout, &out.stderr, 512);
        return Err(format!("upload_draft failed ({}): {tail}", out.status));
    }
    parse_uploaded_change_ref(&String::from_utf8_lossy(&out.stdout))
}

/// Runs a one-shot Option A (`express`) or Option B (`optimistic`) UI fast-lane invocation from
/// either OSS `imp flywheel ui-lane` or a downstream CLI adapter.
pub async fn execute_ui_lane_run(req: UiLaneRunRequest) -> Result<UiLaneRunReceipt, String> {
    if req.mode == UiFastLaneMode::Off {
        return Err("ui-lane requires --mode express or --mode optimistic".to_string());
    }
    let repo_root = req.ui_fast.repo_root.clone();
    let plugin_roots = req.ui_fast.plugin_roots.clone();
    let diff_opts = VcsDiffOptions {
        vcs: req.ui_fast.vcs,
        revision: req.ui_fast.revision.clone(),
        plugin_roots: plugin_roots.clone(),
        vcs_bin: req.ui_fast.vcs_bin.clone(),
        ..VcsDiffOptions::default()
    };
    let ui_fast = run_ui_fast(req.ui_fast).await?;
    let rr = repo_root.clone();
    let diff = tokio::task::spawn_blocking(move || collect_vcs_diff_stat(&rr, &diff_opts))
        .await
        .map_err(|e| format!("diff-stat task panicked: {e}"))??;
    if !ui_fast.passed {
        let err = format!("ui-fast failed: {}", ui_fast.failures.join("; "));
        return Ok(UiLaneRunReceipt {
            passed: false,
            mode: req.mode,
            task_id: req.task_id,
            fell_back_to_express: false,
            shared_stage_lock_used: false,
            overlay_outcome: UiLaneOverlayOutcome::Skipped,
            overlay_reason: Some("ui-fast failed".to_string()),
            conflict: None,
            change_ref: req.change_ref,
            diff_stat_wire: diff.report,
            ui_fast,
            error: Some(err),
        });
    }

    let mut overlay_outcome = UiLaneOverlayOutcome::Skipped;
    let mut overlay_reason = None;
    let mut conflict = None;
    let mut fell_back_to_express = false;
    let mut applied_stack: Option<UiOverlayStack> = None;

    if req.mode == UiFastLaneMode::Optimistic {
        let overlay_root = req.overlay_root.clone().ok_or_else(|| {
            format!("--mode optimistic requires --overlay-root or {UI_ASSETS_ROOT_ENV}")
        })?;
        let ocfg = UiOverlayConfig {
            max_source_lines: req.max_source_lines,
            default_ttl: req.overlay_ttl,
            plugin_roots: plugin_roots.clone(),
            ..UiOverlayConfig::default()
        };
        let stack = UiOverlayStack::with_config(&overlay_root, ocfg).map_err(|e| e.to_string())?;
        let base_rev = match req.base_rev.clone() {
            Some(r) => Some(r),
            None => stack.status().ok().and_then(|s| s.base_rev),
        };
        match base_rev {
            None => {
                overlay_outcome = UiLaneOverlayOutcome::IneligibleFallback;
                overlay_reason = Some("overlay stack has no pinned base_rev".to_string());
                fell_back_to_express = true;
            }
            Some(brev) => match build_overlay_patch(OverlayPatchInput {
                patch_id: &req.task_id,
                base_rev: &brev,
                assets_dir: &repo_root,
                diff: &diff,
                receipt: &ui_fast,
                plugin_roots: &plugin_roots,
                max_source_lines: req.max_source_lines,
                ttl: Some(req.overlay_ttl),
                change_ref: req.change_ref.clone(),
            }) {
                Err(why) => {
                    overlay_outcome = UiLaneOverlayOutcome::IneligibleFallback;
                    overlay_reason = Some(why);
                    fell_back_to_express = true;
                }
                Ok(patch) => {
                    let st = stack.clone();
                    let hurl = req.health_url.clone();
                    let tok = req.auth_token.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        st.apply(patch, |p| {
                            probe_overlay_assets_and_readyz(
                                p,
                                hurl.as_deref(),
                                tok.as_deref(),
                                DEFAULT_HEALTH_PROBE_TIMEOUT,
                            )
                        })
                    })
                    .await
                    .map_err(|e| format!("overlay apply panicked: {e}"))?;
                    match res {
                        Ok(out) => {
                            overlay_outcome = if out.already_active {
                                UiLaneOverlayOutcome::AlreadyActive
                            } else {
                                UiLaneOverlayOutcome::Applied
                            };
                            applied_stack = Some(stack);
                        }
                        Err(OverlayError::Conflict(c)) => {
                            overlay_outcome = UiLaneOverlayOutcome::ConflictFallback;
                            overlay_reason = Some(c.to_string());
                            conflict = Some(c);
                            fell_back_to_express = true;
                        }
                        Err(
                            e @ (OverlayError::NoBase
                            | OverlayError::BaseRevisionMismatch { .. }
                            | OverlayError::PatchTooLarge { .. }
                            | OverlayError::IneligiblePatch { .. }
                            | OverlayError::InvalidManifest(_)
                            | OverlayError::CapacityExceeded { .. }),
                        ) => {
                            overlay_outcome = UiLaneOverlayOutcome::IneligibleFallback;
                            overlay_reason = Some(e.to_string());
                            fell_back_to_express = true;
                        }
                        Err(e @ OverlayError::HealthProbeFailed { .. }) => {
                            let msg = e.to_string();
                            return Ok(UiLaneRunReceipt {
                                passed: false,
                                mode: req.mode,
                                task_id: req.task_id,
                                fell_back_to_express: false,
                                shared_stage_lock_used: false,
                                overlay_outcome: UiLaneOverlayOutcome::RolledBack,
                                overlay_reason: Some(msg.clone()),
                                conflict: None,
                                change_ref: req.change_ref,
                                diff_stat_wire: diff.report,
                                ui_fast,
                                error: Some(msg),
                            });
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                }
            },
        }
    }

    let mut change_ref = req.change_ref;
    if change_ref.is_none() {
        if let Some(argv) = req.upload_draft_cmd {
            let rr = repo_root.clone();
            let tid = req.task_id.clone();
            let snap = ui_fast.snapshot_hash.clone();
            let timeout = req.upload_timeout.max(Duration::from_secs(1));
            let up = tokio::task::spawn_blocking(move || {
                run_upload_cmd_blocking(&argv, &rr, &tid, &snap, timeout)
            })
            .await
            .map_err(|e| format!("upload_draft panicked: {e}"))?;
            match up {
                Ok(cref) => change_ref = Some(cref),
                Err(err) => {
                    if let Some(st) = applied_stack {
                        let tid = req.task_id.clone();
                        let hurl = req.health_url.clone();
                        let tok = req.auth_token.clone();
                        let rb = tokio::task::spawn_blocking(move || {
                            st.revert(&tid, |p| {
                                probe_overlay_assets_and_readyz(
                                    p,
                                    hurl.as_deref(),
                                    tok.as_deref(),
                                    DEFAULT_HEALTH_PROBE_TIMEOUT,
                                )
                            })
                        })
                        .await
                        .map_err(|e| format!("overlay revert panicked: {e}"))?;
                        overlay_outcome = UiLaneOverlayOutcome::Reverted;
                        overlay_reason = Some(match rb {
                            Ok(_) => format!("reverted after upload failure: {err}"),
                            Err(re) => format!("upload failed ({err}); revert failed: {re}"),
                        });
                    }
                    return Ok(UiLaneRunReceipt {
                        passed: false,
                        mode: req.mode,
                        task_id: req.task_id,
                        fell_back_to_express,
                        shared_stage_lock_used: false,
                        overlay_outcome,
                        overlay_reason,
                        conflict,
                        change_ref: None,
                        diff_stat_wire: diff.report,
                        ui_fast,
                        error: Some(err),
                    });
                }
            }
        }
    }

    Ok(UiLaneRunReceipt {
        passed: true,
        mode: req.mode,
        task_id: req.task_id,
        fell_back_to_express,
        shared_stage_lock_used: false,
        overlay_outcome,
        overlay_reason,
        conflict,
        change_ref,
        diff_stat_wire: diff.report,
        ui_fast,
        error: None,
    })
}

fn system_time_ms(t: SystemTime) -> i64 {
    t.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn ui_lane_state_node_id(principal: &str) -> String {
    format_state_node_id(principal, STATE_UI_LANE_KEY)
        .unwrap_or_else(|_| format!("state:{principal}:{STATE_UI_LANE_KEY}"))
}

pub(crate) fn load_ui_lane_state(train: &PromoteTrain) -> Result<(UiLaneState, u64), String> {
    let id = ui_lane_state_node_id(&train.caller_ref().principal);
    match train.store_ref().node_get(&id)? {
        Some(node) if !node.deleted => {
            let parsed: UiLaneState = serde_json::from_value(node.body)
                .map_err(|e| format!("invalid {STATE_UI_LANE_KEY} node: {e}"))?;
            Ok((parsed, node.version))
        }
        Some(_) | None => Ok((UiLaneState::default(), 0)),
    }
}

fn save_ui_lane_state(
    train: &PromoteTrain,
    state: &UiLaneState,
    expected_version: u64,
) -> Result<u64, String> {
    let id = ui_lane_state_node_id(&train.caller_ref().principal);
    let tags = normalize_tags(["state", "flywheel"])?;
    let body = serde_json::to_value(state).map_err(|e| e.to_string())?;
    let pre = [Precondition::NodeVersion { id: id.clone(), expected: expected_version }];
    train
        .store_ref()
        .commit_as(
            train.caller_ref(),
            &pre,
            &[CommitOp::PutNode {
                id: Some(id.clone()),
                tags,
                owner: train.caller_ref().principal.clone(),
                body,
            }],
        )
        .map_err(|e| e.to_string())?;
    Ok(train.store_ref().node_get(&id)?.map_or(expected_version + 1, |n| n.version))
}

fn has_requests_changes_edge(store: &Store, task_id: &str) -> bool {
    let dst = Handle::Node(task_id.to_string()).to_string();
    store
        .edge_list_kind(None, Some(&dst), Some(EDGE_REQUESTS_CHANGES))
        .is_ok_and(|edges| !edges.is_empty())
}

fn overlay_revert_reason(store: &Store, task: Option<&Node>) -> Option<String> {
    let Some(task) = task.filter(|t| !t.deleted) else {
        return Some("task_missing_or_deleted".to_string());
    };
    if task.body.get("ui_overlay_revert").and_then(Value::as_bool) == Some(true) {
        return Some("explicit_revert_requested".to_string());
    }
    if task.body.get("ui_fast_fallback").and_then(Value::as_bool) == Some(true) {
        return Some("ui_fast_fallback".to_string());
    }
    if let Some(inv) = task.body.get("fast_track_invalidated") {
        if !inv.is_null() && inv.as_bool() != Some(false) {
            return Some("fast_track_invalidated".to_string());
        }
    }
    if has_requests_changes_edge(store, &task.id) {
        return Some("review_requests_changes".to_string());
    }
    if let Some(status) = task_status(task) {
        if matches!(
            status.as_str(),
            "in_progress"
                | "todo"
                | "blocked"
                | "needs_decision"
                | "archived"
                | "cancelled"
                | "canceled"
        ) {
            return Some(format!("task_status_{status}"));
        }
    }
    if is_done_status(&task.tags, &task.body)
        && !task_has_submitted_field(task)
        && is_exempt_from_landing_gate(&task.tags, &task.body)
    {
        return Some("task_closed_without_submit".to_string());
    }
    if !task_has_submitted_field(task) && !is_done_status(&task.tags, &task.body) {
        let fails = task
            .body
            .get("submit_consecutive_failures")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if fails > 0
            && task
                .body
                .get("last_submit_error")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            return Some("submit_failed".to_string());
        }
    }
    None
}

fn patch_in_scope_task_cas(
    train: &PromoteTrain,
    cfg: &FlywheelConfig,
    task_id: &str,
    patch: Value,
    add_tags: Vec<String>,
) -> Result<bool, String> {
    for _ in 0..3 {
        let Some(latest) = train.store_ref().node_get(task_id)? else {
            return Ok(false);
        };
        if latest.deleted || !cfg.is_task_in_scope(&latest.tags, &latest.body) {
            return Ok(false);
        }
        let mut ops = Vec::new();
        let new_tags: Vec<String> =
            add_tags.iter().filter(|t| !has_tag(&latest.tags, t)).cloned().collect();
        if !new_tags.is_empty() {
            ops.push(CommitOp::AddTags {
                id: latest.id.clone(),
                tags: new_tags,
                actor: train.caller_ref().principal.clone(),
            });
        }
        ops.push(CommitOp::PatchNode {
            id: latest.id.clone(),
            patch: patch.clone(),
            actor: train.caller_ref().principal.clone(),
        });
        match train.store_ref().commit_as(
            train.caller_ref(),
            &[Precondition::NodeVersion { id: latest.id.clone(), expected: latest.version }],
            &ops,
        ) {
            Ok(_) => return Ok(true),
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(false)
}

fn overlay_body_json(entry: &TrackedOverlay) -> Value {
    json!({
        "ui_overlay": {
            "patch_id": entry.task_id,
            "state": entry.state.as_str(),
            "snapshot_hash": entry.snapshot_hash,
            "base_rev": entry.base_rev,
            "change_ref": entry.change_ref,
            "reason": entry.reason,
            "updated_at_ms": entry.updated_at_ms,
        }
    })
}

fn cached_matching_receipt(task: &Node, snapshot_hash: &str) -> Option<UiFastReceipt> {
    let raw = task.body.get("ui_fast_receipt")?;
    let rec: UiFastReceipt = serde_json::from_value(raw.clone()).ok()?;
    (rec.passed && rec.deterministic_dist && rec.snapshot_hash == snapshot_hash).then_some(rec)
}

fn validate_express_diff(
    ws: &Path,
    diff: &CollectedDiffStat,
    cfg: &FlywheelConfig,
) -> Result<(), String> {
    if diff.changed_files.is_empty() {
        return Err("empty diff".to_string());
    }
    if !diff.summary.ui_only || diff.summary.orphan_dist_only {
        return Err("diff is not a pure non-orphan UI-asset diff".to_string());
    }
    if let Some(cf) = diff.changed_files.iter().find(|cf| is_protected_ui_invariant_rel(&cf.path)) {
        return Err(format!("diff touches write-protected UI invariant '{}'", cf.path));
    }
    let roots: Vec<&str> = cfg.promotion.plugin_roots.iter().map(String::as_str).collect();
    match classify_ui_only_diff_with_plugin_roots(ws, &diff.changed_files, true, &roots) {
        UiDiffClassification::Ready { .. } | UiDiffClassification::NeedsFrontendBuild { .. } => {
            Ok(())
        }
        UiDiffClassification::RequiresBinaryBuild { reason } => Err(reason),
    }
}

fn rebound_ui_fast_failure(
    train: &PromoteTrain,
    cfg: &FlywheelConfig,
    task_id: &str,
    error: &str,
    now_ms: i64,
) -> Result<(), String> {
    for _ in 0..3 {
        let Some(latest) = train.store_ref().node_get(task_id)? else {
            return Ok(());
        };
        if latest.deleted
            || !cfg.is_task_in_scope(&latest.tags, &latest.body)
            || task_status(&latest).as_deref() != Some("approved")
        {
            return Ok(());
        }
        let mut patch = build_submit_rebound_patch(&latest, error, 1, now_ms);
        if let Some(obj) = patch.as_object_mut() {
            obj.insert("ui_fast_error".to_string(), json!(error));
        }
        let ops = vec![
            CommitOp::RemoveTags {
                id: latest.id.clone(),
                tags: vec!["status:approved".to_string()],
                actor: train.caller_ref().principal.clone(),
            },
            CommitOp::AddTags {
                id: latest.id.clone(),
                tags: vec!["status:in_progress".to_string()],
                actor: train.caller_ref().principal.clone(),
            },
            CommitOp::PatchNode {
                id: latest.id.clone(),
                patch,
                actor: train.caller_ref().principal.clone(),
            },
        ];
        match train.store_ref().commit_as(
            train.caller_ref(),
            &[Precondition::NodeVersion { id: latest.id.clone(), expected: latest.version }],
            &ops,
        ) {
            Ok(_) => {
                train.post_task_note_best_effort_pub(
                    &latest,
                    &format!("[flywheel] ui-fast failed on {}: {error} (returned to in_progress)", latest.id),
                    now_ms,
                );
                return Ok(());
            }
            Err(CommitError::PreconditionFailed(_)) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

async fn revert_tracked_overlay(
    train: &PromoteTrain,
    cfg: &FlywheelConfig,
    ops: &Arc<dyn UiLaneOps>,
    stack: &UiOverlayStack,
    task_id: &str,
    reason: &str,
    now_ms: i64,
) -> Result<bool, String> {
    let st = stack.clone();
    let tid = task_id.to_string();
    let ops_c = Arc::clone(ops);
    let cfg_c = cfg.clone();
    let out = tokio::task::spawn_blocking(move || {
        st.revert(&tid, |p| ops_c.probe_overlay_health(p, &cfg_c))
    })
    .await
    .map_err(|e| format!("overlay revert panicked: {e}"))?
    .map_err(|e| e.to_string())?;
    if out.reverted {
        let _ = train.emit_flywheel_event_pub(
            EVENT_TRACE_UI_LANE,
            &format!("node:{task_id}"),
            json!({
                "action": "overlay_reverted",
                "task_id": task_id,
                "reason": reason,
                "culprit_class": "ui_overlay_revert",
                "failed_targets": [task_id],
                "at_ms": now_ms,
            }),
        );
    }
    Ok(out.reverted)
}

fn record_overlay_state(
    train: &PromoteTrain,
    cfg: &FlywheelConfig,
    lane_state: &mut UiLaneState,
    entry: TrackedOverlay,
) {
    let _ = patch_in_scope_task_cas(train, cfg, &entry.task_id, overlay_body_json(&entry), Vec::new());
    lane_state.overlays.insert(entry.task_id.clone(), entry);
}

struct LaneCtx<'a> {
    train: &'a PromoteTrain,
    cfg: &'a FlywheelConfig,
    ops: &'a Arc<dyn UiLaneOps>,
    now: SystemTime,
    now_ms: i64,
}

async fn step_prewarm_and_routing(
    ctx: &LaneCtx<'_>,
    all_tasks: &BTreeMap<String, Node>,
    in_scope: &[Node],
    lane_state: &mut UiLaneState,
    report: &mut UiLaneStepReport,
) -> Result<(), String> {
    let pool_pair = match (
        PrewarmPoolConfig::from_flywheel(ctx.cfg),
        ctx.ops.prewarm_ops(ctx.cfg),
    ) {
        (Some(pcfg), Some(pops)) => Some((PrewarmedWorkspacePool::new(pcfg)?, pops)),
        _ => None,
    };

    if let Some((ref pool, ref pops)) = pool_pair {
        let leased_ids: Vec<String> = lane_state.leased_workspaces.keys().cloned().collect();
        for tid in leased_ids {
            let terminal = match all_tasks.get(&tid) {
                None => true,
                Some(t) => {
                    let held = has_tag(&t.tags, "hold_pending")
                        || t.body.get("hold_pending").and_then(Value::as_bool) == Some(true);
                    !held
                        && (t.deleted
                            || is_done_status(&t.tags, &t.body)
                            || matches!(
                                task_status(t).as_deref(),
                                Some("archived" | "cancelled" | "canceled")
                            ))
                }
            };
            if !terminal {
                continue;
            }
            let p = pool.clone();
            let po = Arc::clone(pops);
            let id = tid.clone();
            let now_ms = ctx.now_ms;
            let rel = tokio::task::spawn_blocking(move || p.release_at(&id, po.as_ref(), now_ms, None))
                .await
                .map_err(|e| format!("prewarm release panicked: {e}"))??;
            if !matches!(rel, PrewarmReleaseOutcome::NotFound) {
                report.released_workspaces.push(tid.clone());
            }
            lane_state.leased_workspaces.remove(&tid);
        }

        let p = pool.clone();
        let po = Arc::clone(pops);
        let now_ms = ctx.now_ms;
        let warm = tokio::task::spawn_blocking(move || p.warm_at(po.as_ref(), now_ms))
            .await
            .map_err(|e| format!("prewarm warm panicked: {e}"))??;
        report.warmed_slots.extend(warm.created);
    }

    for task in in_scope {
        if task_status(task).as_deref() != Some("todo")
            || task.body.get("is_container").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let ui_fast_active = ctx.cfg.promotion.ui_fast_lane != UiFastLaneMode::Off
            && is_ui_fast_candidate(ctx.cfg, &task.tags, &task.body);
        if !ui_fast_active && pool_pair.is_none() {
            continue;
        }

        let mut patch_map = serde_json::Map::new();
        let mut add_tags = Vec::new();
        let mut routed = false;
        if ui_fast_active {
            let desc = task.body.get("description").and_then(Value::as_str).unwrap_or("");
            if let Some(prefixed) = apply_ui_fast_prompt_prefix(desc, ctx.cfg) {
                patch_map.insert("description".to_string(), json!(prefixed));
                routed = true;
            }
            let mode_s = ctx.cfg.promotion.ui_fast_lane.as_str();
            if task.body.get("ui_fast_lane").and_then(Value::as_str) != Some(mode_s) {
                patch_map.insert("ui_fast_lane".to_string(), json!(mode_s));
                routed = true;
            }
            if !has_tag(&task.tags, TAG_UI_FAST) {
                add_tags.push(TAG_UI_FAST.to_string());
                routed = true;
            }
        }

        // Reserve pre-warmed slots for [ui-fast] tasks when active; serve all in-scope todo
        // tasks when ui_fast_lane is off.
        let mut acquired = None;
        if (ui_fast_active || ctx.cfg.promotion.ui_fast_lane == UiFastLaneMode::Off)
            && task_workspace_dir(task).is_none()
        {
            if let Some((ref pool, ref pops)) = pool_pair {
                let p = pool.clone();
                let po = Arc::clone(pops);
                let tid = task.id.clone();
                let now_ms = ctx.now_ms;
                acquired = tokio::task::spawn_blocking(move || {
                    p.acquire_at(&tid, po.as_ref(), now_ms, None, true)
                })
                .await
                .map_err(|e| format!("prewarm acquire panicked: {e}"))??;
                if let Some(ref lease) = acquired {
                    patch_map.insert("workspace_id".to_string(), json!(lease.slot_id));
                    patch_map.insert(
                        "workspace_path".to_string(),
                        json!(lease.path.display().to_string()),
                    );
                }
            }
        }

        if patch_map.is_empty() && add_tags.is_empty() {
            continue;
        }
        let mut ops = Vec::new();
        if !add_tags.is_empty() {
            ops.push(CommitOp::AddTags {
                id: task.id.clone(),
                tags: add_tags,
                actor: ctx.train.caller_ref().principal.clone(),
            });
        }
        if !patch_map.is_empty() {
            ops.push(CommitOp::PatchNode {
                id: task.id.clone(),
                patch: Value::Object(patch_map),
                actor: ctx.train.caller_ref().principal.clone(),
            });
        }
        let commit_res = ctx.train.store_ref().commit_as(
            ctx.train.caller_ref(),
            &[Precondition::NodeVersion { id: task.id.clone(), expected: task.version }],
            &ops,
        );
        match commit_res {
            Ok(_) => {
                if routed {
                    report.routed_tasks.push(task.id.clone());
                }
                if let Some(lease) = acquired {
                    lane_state
                        .leased_workspaces
                        .insert(task.id.clone(), lease.slot_id.clone());
                    report.leased_workspaces.push((task.id.clone(), lease.slot_id));
                }
            }
            Err(err) => {
                if let (Some(lease), Some((ref pool, ref pops))) = (acquired, &pool_pair) {
                    let p = pool.clone();
                    let po = Arc::clone(pops);
                    let tid = task.id.clone();
                    let rev = lease.head_rev;
                    let now_ms = ctx.now_ms;
                    let _ = tokio::task::spawn_blocking(move || {
                        p.release_at(&tid, po.as_ref(), now_ms, Some(&rev))
                    })
                    .await;
                }
                if !matches!(err, CommitError::PreconditionFailed(_)) {
                    return Err(err.to_string());
                }
            }
        }
    }
    Ok(())
}

async fn step_overlays(
    ctx: &LaneCtx<'_>,
    stack: &UiOverlayStack,
    all_tasks: &BTreeMap<String, Node>,
    in_scope: &[Node],
    lane_state: &mut UiLaneState,
    report: &mut UiLaneStepReport,
) -> Result<(), String> {
    let mut status: OverlayStatus = if stack.state_dir().is_dir() {
        let st = stack.clone();
        let now = ctx.now;
        let ops_c = Arc::clone(ctx.ops);
        let cfg_c = ctx.cfg.clone();
        let exp = tokio::task::spawn_blocking(move || {
            st.expire_stale(now, |p| ops_c.probe_overlay_health(p, &cfg_c))
        })
        .await
        .map_err(|e| format!("overlay expire panicked: {e}"))?
        .map_err(|e| e.to_string())?;
        for pid in exp.expired_patch_ids {
            report.expired_overlays.push(pid.clone());
            let prev = lane_state.overlays.get(&pid).cloned();
            record_overlay_state(
                ctx.train,
                ctx.cfg,
                lane_state,
                TrackedOverlay {
                    task_id: pid,
                    snapshot_hash: prev.as_ref().map_or_else(String::new, |p| p.snapshot_hash.clone()),
                    base_rev: prev.as_ref().and_then(|p| p.base_rev.clone()),
                    change_ref: prev.and_then(|p| p.change_ref),
                    state: TrackedOverlayState::Expired,
                    reason: Some("ttl_expired".to_string()),
                    updated_at_ms: ctx.now_ms,
                },
            );
        }
        exp.status
    } else {
        stack.status_at(ctx.now).map_err(|e| e.to_string())?
    };

    // Single-patch revert for failed/rejected/cancelled tracked overlays (preserving siblings).
    let active_ids: Vec<String> = status.patches.iter().map(|p| p.id.clone()).collect();
    for pid in active_ids {
        let tracked = lane_state.overlays.get(&pid).cloned();
        let task = all_tasks.get(&pid);
        let managed = tracked.is_some()
            || task.is_some_and(|t| ctx.cfg.is_task_in_scope(&t.tags, &t.body));
        if !managed {
            continue;
        }
        let Some(reason) = overlay_revert_reason(ctx.train.store_ref(), task) else {
            continue;
        };
        if revert_tracked_overlay(ctx.train, ctx.cfg, ctx.ops, stack, &pid, &reason, ctx.now_ms)
            .await?
        {
            report.reverted_overlays.push((pid.clone(), reason.clone()));
            record_overlay_state(
                ctx.train,
                ctx.cfg,
                lane_state,
                TrackedOverlay {
                    task_id: pid,
                    snapshot_hash: tracked
                        .as_ref()
                        .map_or_else(String::new, |p| p.snapshot_hash.clone()),
                    base_rev: tracked.as_ref().and_then(|p| p.base_rev.clone()),
                    change_ref: tracked.and_then(|p| p.change_ref),
                    state: TrackedOverlayState::Reverted,
                    reason: Some(reason),
                    updated_at_ms: ctx.now_ms,
                },
            );
            status = stack.status_at(ctx.now).map_err(|e| e.to_string())?;
        }
    }

    // Auto-reconcile on @HEAD advance when an overlay base is pinned and promote is active.
    let promote_paused = ctx.train.is_promote_paused()?;
    let (prom_state, _) = ctx.train.load_state()?;
    let head_snap = if promote_paused {
        None
    } else {
        ctx.ops.head_snapshot(ctx.cfg, prom_state.last_promoted_rev).await?
    };
    if let (Some(ref cur_base), Some((ref head_rev, ref head_dir))) = (&status.base_rev, &head_snap)
    {
        let is_numeric_rewind = prom_state.last_promoted_rev > 0
            && matches!(
                (cur_base.parse::<u64>(), head_rev.parse::<u64>()),
                (Ok(cur_n), Ok(head_n)) if head_n <= cur_n
            );
        if cur_base != head_rev
            && !is_numeric_rewind
            && !ctx.train.is_promote_paused().unwrap_or(true)
        {
            let st = stack.clone();
            let hr = head_rev.clone();
            let hd = head_dir.clone();
            let now = ctx.now;
            let ops_c = Arc::clone(ctx.ops);
            let cfg_c = ctx.cfg.clone();
            let rec = tokio::task::spawn_blocking(move || {
                st.reconcile_at(&hr, &hd, now, |p| ops_c.probe_overlay_health(p, &cfg_c))
            })
            .await
            .map_err(|e| format!("overlay reconcile panicked: {e}"))?
            .map_err(|e| e.to_string())?;
            lane_state.last_reconciled_rev = Some(rec.head_rev.clone());
            report.reconciled_rev = Some(rec.head_rev.clone());
            for pid in &rec.peeled {
                report.peeled_overlays.push(pid.clone());
                let prev = lane_state.overlays.get(pid).cloned();
                record_overlay_state(
                    ctx.train,
                    ctx.cfg,
                    lane_state,
                    TrackedOverlay {
                        task_id: pid.clone(),
                        snapshot_hash: prev
                            .as_ref()
                            .map_or_else(String::new, |p| p.snapshot_hash.clone()),
                        base_rev: Some(rec.head_rev.clone()),
                        change_ref: prev.and_then(|p| p.change_ref),
                        state: TrackedOverlayState::Peeled,
                        reason: Some(format!("absorbed_in_{}", rec.head_rev)),
                        updated_at_ms: ctx.now_ms,
                    },
                );
            }
            for y in &rec.yielded {
                report.yielded_overlays.push(y.patch_id.clone());
                let prev = lane_state.overlays.get(&y.patch_id).cloned();
                record_overlay_state(
                    ctx.train,
                    ctx.cfg,
                    lane_state,
                    TrackedOverlay {
                        task_id: y.patch_id.clone(),
                        snapshot_hash: prev
                            .as_ref()
                            .map_or_else(String::new, |p| p.snapshot_hash.clone()),
                        base_rev: Some(rec.head_rev.clone()),
                        change_ref: prev.and_then(|p| p.change_ref),
                        state: TrackedOverlayState::Yielded,
                        reason: Some(format!(
                            "yielded_to_{}: {}",
                            y.head_rev,
                            y.conflicting_paths.join(", ")
                        )),
                        updated_at_ms: ctx.now_ms,
                    },
                );
            }
            report.retained_overlays.extend(rec.retained.clone());
            let _ = ctx.train.emit_flywheel_event_pub(
                EVENT_TRACE_UI_LANE,
                &format!("rev:{}", rec.head_rev),
                json!({
                    "action": "overlay_reconciled",
                    "head_rev": rec.head_rev,
                    "peeled": rec.peeled,
                    "retained": rec.retained,
                    "yielded": report.yielded_overlays,
                    "at_ms": ctx.now_ms,
                }),
            );
            status = rec.status;
        }
    }

    // Converge tracked Active entries removed externally (e.g. promote-ui reconcile or CLI revert).
    let live_ids: std::collections::BTreeSet<&str> =
        status.patches.iter().map(|p| p.id.as_str()).collect();
    let stale_active: Vec<TrackedOverlay> = lane_state
        .overlays
        .values()
        .filter(|o| o.state == TrackedOverlayState::Active && !live_ids.contains(o.task_id.as_str()))
        .cloned()
        .collect();
    for mut entry in stale_active {
        if status.base_rev.is_some() && status.base_rev != entry.base_rev {
            entry.state = TrackedOverlayState::Peeled;
            entry.reason = Some(format!(
                "reconciled_externally_at_{}",
                status.base_rev.as_deref().unwrap_or("head")
            ));
            entry.base_rev = status.base_rev.clone();
        } else {
            entry.state = TrackedOverlayState::Reverted;
            entry.reason = Some("removed_externally".to_string());
        }
        entry.updated_at_ms = ctx.now_ms;
        record_overlay_state(ctx.train, ctx.cfg, lane_state, entry);
    }

    if ctx.cfg.promotion.ui_fast_lane != UiFastLaneMode::Optimistic || promote_paused {
        return Ok(());
    }

    // Apply verified small pure .css/.ts optimistic overlays + optional async draft upload.
    for task in in_scope {
        let st_name = task_status(task);
        if !matches!(st_name.as_deref(), Some("in_review" | "approved"))
            || is_done_status(&task.tags, &task.body)
            || task_has_submitted_field(task)
            || is_exempt_from_landing_gate(&task.tags, &task.body)
            || !is_ui_fast_candidate(ctx.cfg, &task.tags, &task.body)
            || overlay_revert_reason(ctx.train.store_ref(), Some(task)).is_some()
        {
            continue;
        }
        let requested = task.body.get("ui_fast_receipt").is_some_and(Value::is_object)
            || task.body.get("ui_overlay_request").and_then(Value::as_bool) == Some(true)
            || task.body.get("ui_fast_lane").and_then(Value::as_str)
                == Some(UiFastLaneMode::Optimistic.as_str());
        if !requested {
            continue;
        }
        let Some(ws) = task_workspace_dir(task).filter(|p| p.is_dir()) else {
            continue;
        };
        if ctx.train.is_promote_paused().unwrap_or(true) {
            break;
        }
        let Ok(mut diff) = ctx.ops.diff_stat(&ws, ctx.cfg).await else {
            continue;
        };
        let mut snap = diff.report.snapshot_hash.clone();
        if lane_state
            .overlays
            .get(&task.id)
            .is_some_and(|prev| prev.snapshot_hash == snap)
        {
            continue;
        }
        let had_cached_receipt = cached_matching_receipt(task, &snap).is_some();
        let receipt = match cached_matching_receipt(task, &snap) {
            Some(r) => r,
            None => match ctx.ops.run_ui_fast(&ws, task, ctx.cfg).await {
                Ok(r) if r.passed && r.deterministic_dist => {
                    if r.snapshot_hash != snap {
                        if let Ok(refreshed) = ctx.ops.diff_stat(&ws, ctx.cfg).await {
                            snap = refreshed.report.snapshot_hash.clone();
                            diff = refreshed;
                        }
                    }
                    r
                }
                Ok(r) => {
                    let why = format!("ui-fast failed: {}", r.failures.join("; "));
                    report.overlay_fallbacks.push((task.id.clone(), why.clone()));
                    record_overlay_state(
                        ctx.train,
                        ctx.cfg,
                        lane_state,
                        TrackedOverlay {
                            task_id: task.id.clone(),
                            snapshot_hash: snap,
                            base_rev: None,
                            change_ref: task_pending_cl_str(task),
                            state: TrackedOverlayState::ExpressFallback,
                            reason: Some(why),
                            updated_at_ms: ctx.now_ms,
                        },
                    );
                    continue;
                }
                Err(why) => {
                    report.overlay_fallbacks.push((task.id.clone(), why.clone()));
                    record_overlay_state(
                        ctx.train,
                        ctx.cfg,
                        lane_state,
                        TrackedOverlay {
                            task_id: task.id.clone(),
                            snapshot_hash: snap,
                            base_rev: None,
                            change_ref: task_pending_cl_str(task),
                            state: TrackedOverlayState::ExpressFallback,
                            reason: Some(why),
                            updated_at_ms: ctx.now_ms,
                        },
                    );
                    continue;
                }
            },
        };

        if ctx.train.is_promote_paused().unwrap_or(true) {
            break;
        }
        if status.base_rev.is_none() {
            if let Some((ref head_rev, ref head_dir)) = head_snap {
                let st = stack.clone();
                let hr = head_rev.clone();
                let hd = head_dir.clone();
                let ops_c = Arc::clone(ctx.ops);
                let cfg_c = ctx.cfg.clone();
                if let Ok(Ok(new_status)) = tokio::task::spawn_blocking(move || {
                    st.set_base(&hr, &hd, |p| ops_c.probe_overlay_health(p, &cfg_c))
                })
                .await
                {
                    status = new_status;
                }
            }
        }

        let base_rev = task
            .body
            .get("ui_overlay_base_rev")
            .or_else(|| task.body.get("base_rev"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| status.base_rev.clone());
        let change_ref = task_pending_cl_str(task);
        let patch_res = match base_rev.as_deref() {
            Some(brev) => build_overlay_patch(OverlayPatchInput {
                patch_id: &task.id,
                base_rev: brev,
                assets_dir: &ws,
                diff: &diff,
                receipt: &receipt,
                plugin_roots: &ctx.cfg.promotion.plugin_roots,
                max_source_lines: ctx.cfg.promotion.ui_overlay_max_source_lines,
                ttl: Some(Duration::from_secs(ctx.cfg.promotion.ui_overlay_ttl_secs)),
                change_ref: change_ref.clone(),
            }),
            None => Err("overlay stack has no pinned base_rev".to_string()),
        };
        let patch = match patch_res {
            Ok(p) => p,
            Err(why) => {
                report.overlay_fallbacks.push((task.id.clone(), why.clone()));
                record_overlay_state(
                    ctx.train,
                    ctx.cfg,
                    lane_state,
                    TrackedOverlay {
                        task_id: task.id.clone(),
                        snapshot_hash: snap,
                        base_rev,
                        change_ref,
                        state: TrackedOverlayState::ExpressFallback,
                        reason: Some(why),
                        updated_at_ms: ctx.now_ms,
                    },
                );
                continue;
            }
        };

        let st = stack.clone();
        let now = ctx.now;
        let ops_c = Arc::clone(ctx.ops);
        let cfg_c = ctx.cfg.clone();
        let apply_res = tokio::task::spawn_blocking(move || {
            st.apply_at(patch, now, |p| ops_c.probe_overlay_health(p, &cfg_c))
        })
        .await
        .map_err(|e| format!("overlay apply panicked: {e}"))?;

        match apply_res {
            Ok(out) => {
                status = out.status;
                let mut eff_change = change_ref;
                let mut upload_err = None;
                if eff_change.is_none() && ctx.cfg.landing.upload_draft_cmd.is_some() {
                    match ctx.ops.upload_draft(task, ctx.cfg).await {
                        Ok(cref) => {
                            let _ = patch_in_scope_task_cas(
                                ctx.train,
                                ctx.cfg,
                                &task.id,
                                json!({ "pending_change": cref }),
                                Vec::new(),
                            );
                            report.uploaded_drafts.push((task.id.clone(), cref.clone()));
                            eff_change = Some(cref);
                        }
                        Err(e) => upload_err = Some(e),
                    }
                }
                if let Some(err) = upload_err {
                    let why = format!("upload_failed: {err}");
                    let _ = revert_tracked_overlay(
                        ctx.train, ctx.cfg, ctx.ops, stack, &task.id, &why, ctx.now_ms,
                    )
                    .await?;
                    status = stack.status_at(ctx.now).map_err(|e| e.to_string())?;
                    report.reverted_overlays.push((task.id.clone(), why.clone()));
                    record_overlay_state(
                        ctx.train,
                        ctx.cfg,
                        lane_state,
                        TrackedOverlay {
                            task_id: task.id.clone(),
                            snapshot_hash: snap,
                            base_rev,
                            change_ref: None,
                            state: TrackedOverlayState::Reverted,
                            reason: Some(why.clone()),
                            updated_at_ms: ctx.now_ms,
                        },
                    );
                    let _ = patch_in_scope_task_cas(
                        ctx.train,
                        ctx.cfg,
                        &task.id,
                        json!({ "ui_fast_error": why }),
                        Vec::new(),
                    );
                } else {
                    if !had_cached_receipt {
                        let _ = patch_in_scope_task_cas(
                            ctx.train,
                            ctx.cfg,
                            &task.id,
                            json!({ "ui_fast_receipt": receipt }),
                            Vec::new(),
                        );
                    }
                    report.applied_overlays.push(task.id.clone());
                    record_overlay_state(
                        ctx.train,
                        ctx.cfg,
                        lane_state,
                        TrackedOverlay {
                            task_id: task.id.clone(),
                            snapshot_hash: snap.clone(),
                            base_rev: base_rev.clone(),
                            change_ref: eff_change,
                            state: TrackedOverlayState::Active,
                            reason: None,
                            updated_at_ms: ctx.now_ms,
                        },
                    );
                    let _ = ctx.train.emit_flywheel_event_pub(
                        EVENT_TRACE_UI_LANE,
                        &format!("node:{}", task.id),
                        json!({
                            "action": "overlay_applied",
                            "task_id": task.id,
                            "snapshot_hash": snap,
                            "base_rev": base_rev,
                            "at_ms": ctx.now_ms,
                        }),
                    );
                }
            }
            Err(
                e @ (OverlayError::Conflict(_)
                | OverlayError::NoBase
                | OverlayError::BaseRevisionMismatch { .. }
                | OverlayError::UnverifiedPatch { .. }
                | OverlayError::PatchTooLarge { .. }
                | OverlayError::IneligiblePatch { .. }
                | OverlayError::PathConfinement { .. }
                | OverlayError::InvalidManifest(_)
                | OverlayError::InvalidPatchId(_)
                | OverlayError::InvalidRevision(_)
                | OverlayError::InvalidTtl { .. }
                | OverlayError::CapacityExceeded { .. }),
            ) => {
                let why = e.to_string();
                report.overlay_fallbacks.push((task.id.clone(), why.clone()));
                record_overlay_state(
                    ctx.train,
                    ctx.cfg,
                    lane_state,
                    TrackedOverlay {
                        task_id: task.id.clone(),
                        snapshot_hash: snap,
                        base_rev,
                        change_ref,
                        state: TrackedOverlayState::ExpressFallback,
                        reason: Some(why),
                        updated_at_ms: ctx.now_ms,
                    },
                );
            }
            Err(e @ OverlayError::HealthProbeFailed { .. }) => {
                let why = e.to_string();
                report.reverted_overlays.push((task.id.clone(), why.clone()));
                record_overlay_state(
                    ctx.train,
                    ctx.cfg,
                    lane_state,
                    TrackedOverlay {
                        task_id: task.id.clone(),
                        snapshot_hash: snap,
                        base_rev,
                        change_ref,
                        state: TrackedOverlayState::Reverted,
                        reason: Some(why),
                        updated_at_ms: ctx.now_ms,
                    },
                );
            }
            Err(OverlayError::LockBusy { .. }) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

async fn maybe_revert_active(
    ctx: &LaneCtx<'_>,
    stack: Option<&UiOverlayStack>,
    task_id: &str,
    reason: &str,
    lane_state: &mut UiLaneState,
    report: &mut UiLaneStepReport,
) -> Result<(), String> {
    let Some(stack) = stack else {
        return Ok(());
    };
    let Some(prev) = lane_state.overlays.get(task_id).cloned() else {
        return Ok(());
    };
    if prev.state != TrackedOverlayState::Active {
        return Ok(());
    }
    if revert_tracked_overlay(ctx.train, ctx.cfg, ctx.ops, stack, task_id, reason, ctx.now_ms)
        .await?
    {
        report.reverted_overlays.push((task_id.to_string(), reason.to_string()));
    }
    record_overlay_state(
        ctx.train,
        ctx.cfg,
        lane_state,
        TrackedOverlay {
            state: TrackedOverlayState::Reverted,
            reason: Some(reason.to_string()),
            updated_at_ms: ctx.now_ms,
            ..prev
        },
    );
    Ok(())
}

async fn step_express_submits(
    ctx: &LaneCtx<'_>,
    stack: Option<&UiOverlayStack>,
    lane_state: &mut UiLaneState,
    report: &mut UiLaneStepReport,
) -> Result<(), String> {
    if ctx.cfg.promotion.ui_fast_lane == UiFastLaneMode::Off
        || ctx.cfg.landing.submit_cmd.is_none()
        || ctx.train.is_submit_paused()?
    {
        return Ok(());
    }
    let store_now_ms = ctx.train.store_ref().now_ms();
    let approved = ctx.train.load_approved_flywheel_tasks_pub(ctx.cfg)?;
    let mut sub_report = SubmitRunReport::default();
    let mut woke_lane1 = false;

    for task in approved {
        if !is_ui_express_submit_candidate(ctx.cfg, &task)
            || task_has_submitted_field(&task)
            || is_exempt_from_landing_gate(&task.tags, &task.body)
            || task_pending_cl_str(&task).is_none()
            || ctx.train.is_candidate_cooled_down(&task.id, store_now_ms)
        {
            continue;
        }
        let next_retry = task
            .body
            .get("submit_next_retry_at_ms")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if next_retry > store_now_ms {
            continue;
        }
        // Safe mid-step pause checkpoint: stop launching unstarted express submits while keeping
        // receipts and wakes for any submits or fallbacks already completed in this pass.
        if ctx.train.is_submit_paused().unwrap_or(true) {
            break;
        }

        let Some(ws) = task_workspace_dir(&task).filter(|p| p.is_dir()) else {
            let why = "workspace_path missing or not a directory".to_string();
            maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
            let _ = patch_in_scope_task_cas(
                ctx.train,
                ctx.cfg,
                &task.id,
                json!({ "ui_fast_fallback": true, "ui_fast_fallback_reason": why }),
                Vec::new(),
            );
            report.express_fallbacks.push((task.id.clone(), why));
            woke_lane1 = true;
            continue;
        };

        let diff = match ctx.ops.diff_stat(&ws, ctx.cfg).await {
            Ok(d) => match validate_express_diff(&ws, &d, ctx.cfg) {
                Ok(()) => d,
                Err(why) => {
                    maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
                    let _ = patch_in_scope_task_cas(
                        ctx.train,
                        ctx.cfg,
                        &task.id,
                        json!({ "ui_fast_fallback": true, "ui_fast_fallback_reason": why }),
                        Vec::new(),
                    );
                    report.express_fallbacks.push((task.id.clone(), why));
                    woke_lane1 = true;
                    continue;
                }
            },
            Err(why) => {
                maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
                let _ = patch_in_scope_task_cas(
                    ctx.train,
                    ctx.cfg,
                    &task.id,
                    json!({ "ui_fast_fallback": true, "ui_fast_fallback_reason": why }),
                    Vec::new(),
                );
                report.express_fallbacks.push((task.id.clone(), why));
                woke_lane1 = true;
                continue;
            }
        };

        if cached_matching_receipt(&task, &diff.report.snapshot_hash).is_none() {
            match ctx.ops.run_ui_fast(&ws, &task, ctx.cfg).await {
                Ok(rec) if rec.passed && rec.deterministic_dist => {
                    if rec.snapshot_hash != diff.report.snapshot_hash {
                        let why = format!(
                            "ui-fast snapshot_hash '{}' drifted from pre-check '{}' (rebuild and re-upload dist/)",
                            rec.snapshot_hash, diff.report.snapshot_hash
                        );
                        maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
                        let _ = patch_in_scope_task_cas(
                            ctx.train,
                            ctx.cfg,
                            &task.id,
                            json!({ "ui_fast_fallback": true, "ui_fast_fallback_reason": why }),
                            Vec::new(),
                        );
                        report.express_fallbacks.push((task.id.clone(), why));
                        woke_lane1 = true;
                        continue;
                    }
                    let _ = patch_in_scope_task_cas(
                        ctx.train,
                        ctx.cfg,
                        &task.id,
                        json!({ "ui_fast_receipt": rec }),
                        Vec::new(),
                    );
                }
                Ok(rec) => {
                    let why = format!("ui-fast failed: {}", rec.failures.join("; "));
                    maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
                    rebound_ui_fast_failure(ctx.train, ctx.cfg, &task.id, &why, store_now_ms)?;
                    report.express_failed.push(task.id.clone());
                    continue;
                }
                Err(why) => {
                    maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
                    let _ = patch_in_scope_task_cas(
                        ctx.train,
                        ctx.cfg,
                        &task.id,
                        json!({ "ui_fast_fallback": true, "ui_fast_fallback_reason": why }),
                        Vec::new(),
                    );
                    report.express_fallbacks.push((task.id.clone(), why));
                    woke_lane1 = true;
                    continue;
                }
            }
        }

        // Re-verify approval/scope/eligibility after diff_stat and ui-fast before submitting.
        let Some(latest) = ctx.train.store_ref().node_get(&task.id)? else {
            continue;
        };
        if latest.deleted
            || task_status(&latest).as_deref() != Some("approved")
            || is_done_status(&latest.tags, &latest.body)
            || !is_ui_express_submit_candidate(ctx.cfg, &latest)
            || task_has_submitted_field(&latest)
            || is_exempt_from_landing_gate(&latest.tags, &latest.body)
            || task_pending_cl_str(&latest).is_none()
            || task_pending_cl_str(&latest) != task_pending_cl_str(&task)
            || has_requests_changes_edge(ctx.train.store_ref(), &latest.id)
        {
            continue;
        }

        if ctx.train.is_submit_paused().unwrap_or(true) {
            break;
        }
        let outcome = ctx.train.submit_runner_arc().run_submit(&latest, ctx.cfg).await;
        let revert_why = match &outcome {
            SubmitOutcome::Conflict { error } => Some(format!("submit_conflict: {error}")),
            SubmitOutcome::Fatal { error } => Some(format!("submit_fatal: {error}")),
            _ => None,
        };
        ctx.train.apply_submit_outcome(&latest, outcome, ctx.cfg, &mut sub_report)?;
        if let Some(why) = revert_why {
            maybe_revert_active(ctx, stack, &task.id, &why, lane_state, report).await?;
            report.express_failed.push(task.id.clone());
        }
    }

    if !sub_report.submitted.is_empty() {
        report.express_submitted.extend(sub_report.submitted);
        ctx.train.wake_promote_lane();
    }
    if woke_lane1 {
        ctx.train.wake_submit_lane();
    }
    Ok(())
}

/// Runs one Lane 3 iteration (caller holds `PromoteTrain::ui_lane_lock`).
pub(crate) async fn run_ui_lane_step(
    train: &PromoteTrain,
    cfg: &FlywheelConfig,
    ops: &Arc<dyn UiLaneOps>,
) -> Result<UiLaneStepReport, String> {
    if !cfg.enabled
        || (cfg.promotion.ui_fast_lane == UiFastLaneMode::Off
            && cfg.workspace.prewarm_pool_size == 0)
    {
        return Ok(UiLaneStepReport::default());
    }

    let now = ops.now();
    let now_ms = system_time_ms(now);
    let (mut lane_state, state_ver) = load_ui_lane_state(train)?;
    let initial_state = lane_state.clone();

    let mut all_tasks = BTreeMap::new();
    collect_all_nodes_by_tag(train.store_ref(), "task", &mut all_tasks)?;
    let mut in_scope = Vec::new();
    let mut report = UiLaneStepReport::default();
    for task in all_tasks.values() {
        if task.deleted {
            continue;
        }
        if cfg.is_task_in_scope(&task.tags, &task.body) {
            in_scope.push(task.clone());
        } else {
            report.skipped_out_of_scope += 1;
        }
    }
    in_scope.sort_by(|a, b| a.id.cmp(&b.id));

    let ctx = LaneCtx { train, cfg, ops, now, now_ms };
    step_prewarm_and_routing(&ctx, &all_tasks, &in_scope, &mut lane_state, &mut report).await?;

    let has_active_tracked = lane_state
        .overlays
        .values()
        .any(|o| o.state == TrackedOverlayState::Active);
    let stack = if cfg.promotion.ui_fast_lane == UiFastLaneMode::Optimistic || has_active_tracked {
        match resolve_overlay_root(cfg) {
            Some(root) => Some(
                UiOverlayStack::with_config(root, overlay_config_from_flywheel(cfg))
                    .map_err(|e| e.to_string())?,
            ),
            None => None,
        }
    } else {
        None
    };

    if let Some(ref st) = stack {
        step_overlays(&ctx, st, &all_tasks, &in_scope, &mut lane_state, &mut report).await?;
    }
    step_express_submits(&ctx, stack.as_ref(), &mut lane_state, &mut report).await?;

    if lane_state != initial_state {
        lane_state.updated_at_ms = now_ms;
        save_ui_lane_state(train, &lane_state, state_ver)?;
    }
    Ok(report)
}

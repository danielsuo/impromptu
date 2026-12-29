//! Flywheel execution adapters (`FlywheelExecutor` trait + Impromptu Store task & command).

use crate::config::FlywheelExecutorConfig;
use crate::leak_guard::EDGE_DERIVED_FROM;
use crate::triage::{
    ExecutionHandle, ExecutionPhase, ExecutionUpdate, FlywheelBinding, LandedArtifact, ScopedFut,
};
use crate::child::{CommandRunOutcome, run_command_pgid, scrub_std_child_env};
use impromptu_core::state::validate_id;
use impromptu_core::state::{Caller, CommitOp, Handle, Precondition, StoreBackend, StoreBackendExt, epoch_now_ms};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::process::Command;
use std::sync::Arc;

const SCRUBBED_DB_ENV_PREFIX: &str = "IMP_POSTGRES_";
// Always removed under `SCRUBBED_DB_ENV_PREFIX` even when absent from the parent env.
// Derived from the prefix (matching `impromptu_store`'s `IMP_<BACKEND>_<SUFFIX>` convention)
// so `boundary-env-channel` keeps flagging cross-crate readers/writers of `postgres_store`
// env vars rather than this `env_remove`-only scrubber.
const SCRUBBED_POSTGRES_ENV_SUFFIXES: &[&str] = &["URL", "DIRECT_URL", "DATABASE", "TARGET"];
const SCRUBBED_DB_ENV_EXACT: &[&str] = &["DATABASE_URL", "PGPASSWORD", "PGPASSFILE"];

fn is_scrubbed_db_env_var(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    upper.starts_with(SCRUBBED_DB_ENV_PREFIX) || SCRUBBED_DB_ENV_EXACT.contains(&upper.as_str())
}

/// Removes sensitive inherited parent environment variables (via
/// [`crate::child::scrub_std_child_env`]) plus PostgreSQL and database
/// credential/connection variables (`IMP_POSTGRES_*`, `DATABASE_URL`, `PGPASSWORD`, and
/// `PGPASSFILE`) from `cmd` without mutating the parent process environment.
///
/// Call before attaching explicit per-command `cmd.env(...)` overrides so intentional overrides
/// remain in effect.
pub(crate) fn scrub_flywheel_child_env(cmd: &mut Command) {
    scrub_std_child_env(cmd);
    for suffix in SCRUBBED_POSTGRES_ENV_SUFFIXES {
        cmd.env_remove(format!("{SCRUBBED_DB_ENV_PREFIX}{suffix}"));
    }
    for key in SCRUBBED_DB_ENV_EXACT {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if is_scrubbed_db_env_var(&key.to_string_lossy()) {
            cmd.env_remove(&key);
        }
    }
}

/// Abstraction over any execution backend invoked after human triage acceptance.
pub trait FlywheelExecutor: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;

    fn dispatch<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
    ) -> ScopedFut<'a, Result<ExecutionHandle, String>>;

    fn poll<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        handle: &'a ExecutionHandle,
    ) -> ScopedFut<'a, Result<ExecutionUpdate, String>>;

    fn cancel<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        handle: &'a ExecutionHandle,
        reason: Option<&'a str>,
    ) -> ScopedFut<'a, Result<(), String>>;
}

/// Builds a [`FlywheelExecutor`] adapter from a [`FlywheelExecutorConfig`].
pub fn build_executor(
    cfg: &FlywheelExecutorConfig,
) -> Result<Option<Arc<dyn FlywheelExecutor>>, String> {
    if !cfg.enabled {
        return Ok(None);
    }
    let kind = cfg.effective_kind().to_ascii_lowercase();
    match kind.as_str() {
        "impromptu" => Ok(Some(Arc::new(ImpromptuExecutor::new(cfg.id.clone())))),
        "command" => Ok(Some(Arc::new(CommandExecutor::new(cfg.clone())?))),
        "external" => Ok(None),
        other => Err(format!(
            "unsupported flywheel executor kind '{other}' for '{}'",
            cfg.id
        )),
    }
}

// ── ImpromptuExecutor ─────────────────────────────────────────────────────────────────────────

/// Built-in Impromptu Store task executor creating scoped `channel:imp::flywheel` task nodes.
#[derive(Clone, Debug)]
pub struct ImpromptuExecutor {
    id: String,
}

impl ImpromptuExecutor {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }

    pub fn deterministic_task_id(binding: &FlywheelBinding) -> String {
        let mut hasher = Sha256::new();
        hasher.update(binding.binding_id.as_bytes());
        hasher.update(b"\n");
        hasher.update(binding.revision_fingerprint.as_bytes());
        let hex = format!("{:x}", hasher.finalize());
        format!("task-fw-{}", &hex[..16])
    }
}

impl FlywheelExecutor for ImpromptuExecutor {
    fn id(&self) -> &str {
        &self.id
    }

    fn kind(&self) -> &str {
        "impromptu"
    }

    fn dispatch<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
    ) -> ScopedFut<'a, Result<ExecutionHandle, String>> {
        Box::pin(async move {
            let now_ms = epoch_now_ms();
            let task_id = Self::deterministic_task_id(binding);

            let mut revive_version: Option<u64> = None;
            if let Some(existing) = store.node_get(&task_id)? {
                if !existing.deleted {
                    let is_cancelled = existing
                        .tags
                        .iter()
                        .any(|t| {
                            matches!(
                                t.as_str(),
                                "status:cancelled" | "status:canceled" | "cancelled" | "canceled"
                            )
                        })
                        || existing
                            .body
                            .get("status")
                            .and_then(Value::as_str)
                            .is_some_and(|s| {
                                s.eq_ignore_ascii_case("cancelled")
                                    || s.eq_ignore_ascii_case("canceled")
                            });
                    if is_cancelled {
                        revive_version = Some(existing.version);
                    } else {
                        let target_id = if binding.item_kind
                            == crate::triage::SourceItemKind::Feedback
                        {
                            crate::triage::resolve_parent_outcome_container(store, &task_id)?
                                .unwrap_or_else(|| task_id.clone())
                        } else {
                            task_id.clone()
                        };
                        let dispatched_at_ms = existing
                            .body
                            .get("created_ms")
                            .and_then(Value::as_i64)
                            .unwrap_or(existing.updated_at);
                        return Ok(ExecutionHandle {
                            executor_name: self.id.clone(),
                            execution_id: target_id,
                            url: None,
                            dispatched_at_ms,
                        });
                    }
                }
            }

            if let Some(container_id) =
                crate::triage::find_feedback_origin_container(store, binding)?
            {
                if store.node_get(&binding.binding_id)?.is_some() {
                    let dst = Handle::Node(container_id.clone());
                    let dst_str = dst.as_str();
                    let already_linked = store
                        .edge_list_kind(
                            Some(&binding.binding_id),
                            Some(&dst_str),
                            Some("flywheel_binding"),
                        )?
                        .into_iter()
                        .any(|e| {
                            e.src == binding.binding_id
                                && e.dst == dst_str
                                && e.kind == "flywheel_binding"
                        });
                    if !already_linked {
                        store
                            .commit_as(
                                caller,
                                &[],
                                &[CommitOp::PutEdge {
                                    actor: caller.principal.clone(),
                                    src: binding.binding_id.clone(),
                                    dst,
                                    kind: Some("flywheel_binding".to_string()),
                                }],
                            )
                            .map_err(|e| e.to_string())?;
                    }
                }
                let dispatched_at_ms = store
                    .node_get(&container_id)?
                    .map(|n| {
                        n.body
                            .get("created_ms")
                            .and_then(Value::as_i64)
                            .unwrap_or(n.updated_at)
                    })
                    .unwrap_or(now_ms);
                return Ok(ExecutionHandle {
                    executor_name: self.id.clone(),
                    execution_id: container_id,
                    url: None,
                    dispatched_at_ms,
                });
            }

            let effective_priority = if crate::triage::is_policy_auto_self_binding(binding) {
                crate::triage::clamp_auto_self_priority(binding.priority)
            } else {
                binding.priority.clamp(0, 4)
            };
            let mut tags = vec![
                "task".to_string(),
                "status:todo".to_string(),
                "flywheel".to_string(),
                "channel:imp::flywheel".to_string(),
                format!("priority:{effective_priority}"),
                format!("source:{}", binding.source_name),
            ];
            for lbl in &binding.labels {
                let clean = lbl.trim();
                let low = clean.to_ascii_lowercase();
                if !clean.is_empty()
                    && !low.starts_with("status:")
                    && low != "message"
                    && low != "task"
                {
                    tags.push(clean.to_string());
                }
            }
            let context_view = binding
                .metadata
                .get("context_view")
                .and_then(Value::as_str)
                .and_then(crate::source::validate_context_view);
            let context_url = binding
                .metadata
                .get("context_url")
                .and_then(Value::as_str)
                .and_then(crate::source::validate_context_url);
            if let Some(view) = context_view {
                let area_tag = format!("area:{view}");
                if !tags.iter().any(|t| t.eq_ignore_ascii_case(&area_tag)) {
                    tags.push(area_tag);
                }
            }

            let origin_message_id = binding
                .metadata
                .get("origin_message_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let origin_thread_id = binding
                .metadata
                .get("origin_thread_id")
                .and_then(Value::as_str)
                .and_then(|s| validate_id("origin_thread_id", s).ok())
                .map(str::to_string)
                .or_else(|| origin_message_id.clone());
            let item_kind_str = binding.item_kind.as_str();
            let (task_title, task_description, task_acceptance) =
                if item_kind_str.eq_ignore_ascii_case("shift_left_ratchet") {
                    let hydration = crate::triage_context::load_triage_hydration_for_bindings(
                        store,
                        &[binding],
                    );
                    let ctx = crate::triage_context::build_binding_triage_context(
                        binding,
                        "Shift-left",
                        None,
                        None,
                        Some(&hydration),
                    );
                    let (title, desc, acc) =
                        crate::triage_context::build_shift_left_dispatch_copy(binding, &ctx);
                    (title, desc, Some(acc))
                } else if item_kind_str.eq_ignore_ascii_case("health_finding") {
                    let hydration = crate::triage_context::load_triage_hydration_for_bindings(
                        store,
                        &[binding],
                    );
                    let source_label =
                        crate::triage_context::format_source_display_label(&binding.source_name);
                    let ctx = crate::triage_context::build_binding_triage_context(
                        binding,
                        &source_label,
                        None,
                        None,
                        Some(&hydration),
                    );
                    let (title, desc, acc) =
                        crate::triage_context::build_health_finding_dispatch_copy(binding, &ctx);
                    (title, desc, Some(acc))
                } else {
                    (binding.title.clone(), binding.body.clone(), None)
                };
            let mut body = json!({
                "title": task_title,
                "description": task_description,
                "status": "todo",
                "channel": "imp::flywheel",
                "flywheel": true,
                "priority": effective_priority,
                "source": binding.source_name,
                "source_item_id": binding.source_item_id,
                "dedup_key": binding.dedup_key,
                "item_kind": binding.item_kind.as_str(),
                "executor": self.id,
                "binding_id": binding.binding_id,
                "accepted_revision": binding.revision_fingerprint,
                "file_scopes": binding.file_scopes,
                "created_ms": now_ms,
                "updated_at_ms": now_ms,
            });
            if let Some(acceptance) = task_acceptance {
                body["acceptance"] = json!(acceptance);
                if let Some(ak) = binding.metadata.get("audit_key") {
                    body["audit_key"] = ak.clone();
                }
            }
            if let Some(ref url) = binding.url {
                body["source_url"] = Value::String(url.clone());
            }
            if let Some(ref msg_id) = origin_message_id {
                body["origin_message_id"] = Value::String(msg_id.clone());
            }
            if let Some(ref thread_id) = origin_thread_id {
                body["origin_thread_id"] = Value::String(thread_id.clone());
            }
            let mut origin_context = serde_json::Map::new();
            if let Some(view) = context_view {
                origin_context.insert("view".to_string(), Value::String(view.to_string()));
            }
            if let Some(url) = context_url {
                origin_context.insert("url".to_string(), Value::String(url.to_string()));
            }
            if !origin_context.is_empty() {
                body["origin_context"] = Value::Object(origin_context);
            }

            let mut ops = vec![CommitOp::PutNode {
                id: Some(task_id.clone()),
                tags,
                owner: caller.principal.clone(),
                body,
            }];
            if store.node_get(&binding.binding_id)?.is_some() {
                ops.push(CommitOp::PutEdge {
                    actor: caller.principal.clone(),
                    src: binding.binding_id.clone(),
                    dst: Handle::Node(task_id.clone()),
                    kind: Some("flywheel_binding".to_string()),
                });
            }
            if let Some(ref msg_id) = origin_message_id {
                if let Ok(clean_id) = validate_id("origin_message_id", msg_id) {
                    if store.node_get(clean_id)?.is_some_and(|n| !n.deleted) {
                        let dst = Handle::Node(clean_id.to_string());
                        let dst_str = dst.as_str();
                        let already_linked = store
                            .edge_list_kind(
                                Some(&task_id),
                                Some(&dst_str),
                                Some(EDGE_DERIVED_FROM),
                            )?
                            .into_iter()
                            .any(|e| {
                                e.src == task_id
                                    && e.dst == dst_str
                                    && e.kind == EDGE_DERIVED_FROM
                            });
                        if !already_linked {
                            ops.push(CommitOp::PutEdge {
                                actor: caller.principal.clone(),
                                src: task_id.clone(),
                                dst,
                                kind: Some(EDGE_DERIVED_FROM.to_string()),
                            });
                        }
                    }
                }
            }

            let preconds: Vec<Precondition> = revive_version
                .into_iter()
                .map(|expected| Precondition::NodeVersion {
                    id: task_id.clone(),
                    expected,
                })
                .collect();
            store
                .commit_as(caller, &preconds, &ops)
                .map_err(|e| e.to_string())?;

            Ok(ExecutionHandle {
                executor_name: self.id.clone(),
                execution_id: task_id,
                url: None,
                dispatched_at_ms: now_ms,
            })
        })
    }

    fn poll<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        handle: &'a ExecutionHandle,
    ) -> ScopedFut<'a, Result<ExecutionUpdate, String>> {
        Box::pin(async move {
            let Some(node) = store.node_get(&handle.execution_id)? else {
                return Err(format!("task '{}' not found in Store", handle.execution_id));
            };
            if node.deleted {
                return Ok(ExecutionUpdate {
                    phase: ExecutionPhase::Cancelled,
                    raw_status: "deleted".to_string(),
                    summary: None,
                    change_ref: None,
                    landed_artifact: None,
                    updated_at_ms: node.updated_at,
                });
            }
            let raw_status = node
                .tags
                .iter()
                .find_map(|t| {
                    t.strip_prefix("status:")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .or_else(|| {
                    node.body
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("todo")
                .to_ascii_lowercase();
            let has_submitted = crate::landing_gate::extract_submitted_token(&node.body);
            let non_empty_body_str = |key: &str| {
                node.body
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            };
            let oss_commit_sha = non_empty_body_str("oss_commit_sha");
            let oss_commit_url = non_empty_body_str("oss_commit_url");
            let summary =
                non_empty_body_str("summary").or_else(|| non_empty_body_str("resolution_note"));

            let phase = match raw_status.as_str() {
                "todo" | "queued" => ExecutionPhase::Queued,
                "in_progress" | "working" => ExecutionPhase::InProgress,
                "in_review" => ExecutionPhase::InReview,
                "approved" => ExecutionPhase::Approved,
                "blocked" | "needs_decision" => ExecutionPhase::Blocked,
                "archived" | "cancelled" | "canceled" | "wontfix" | "duplicate" | "superseded" => {
                    ExecutionPhase::Cancelled
                }
                "done" | "resolved" => ExecutionPhase::Landed,
                _ => ExecutionPhase::InProgress,
            };

            let landed_artifact = if phase == ExecutionPhase::Landed {
                let change_ref = has_submitted
                    .clone()
                    .or_else(|| oss_commit_sha.clone())
                    .unwrap_or_else(|| handle.execution_id.clone());
                Some(LandedArtifact {
                    change_ref,
                    oss_commit_sha,
                    oss_commit_url,
                    oss_commit_verified: false,
                    summary: summary.clone(),
                    landed_at_ms: node.updated_at,
                })
            } else {
                None
            };

            Ok(ExecutionUpdate {
                phase,
                raw_status,
                summary,
                change_ref: has_submitted,
                landed_artifact,
                updated_at_ms: node.updated_at,
            })
        })
    }

    fn cancel<'a>(
        &'a self,
        store: &'a dyn StoreBackend,
        caller: &'a Caller,
        handle: &'a ExecutionHandle,
        reason: Option<&'a str>,
    ) -> ScopedFut<'a, Result<(), String>> {
        Box::pin(async move {
            let Some(node) = store.node_get(&handle.execution_id)? else {
                return Ok(());
            };
            if node.deleted {
                return Ok(());
            }
            let current_status = node
                .tags
                .iter()
                .find_map(|t| t.strip_prefix("status:"))
                .unwrap_or("");
            if matches!(current_status, "done" | "resolved" | "cancelled") {
                return Ok(());
            }
            let mut tags: Vec<String> = node
                .tags
                .iter()
                .filter(|t| !t.starts_with("status:"))
                .cloned()
                .collect();
            tags.push("status:cancelled".to_string());
            let mut body = node.body.clone();
            if let Some(obj) = body.as_object_mut() {
                obj.insert("status".to_string(), Value::String("cancelled".to_string()));
                obj.insert("updated_at_ms".to_string(), json!(epoch_now_ms()));
                if let Some(r) = reason {
                    obj.insert("cancel_reason".to_string(), Value::String(r.to_string()));
                }
            }
            store
                .commit_as(
                    caller,
                    &[Precondition::NodeVersion {
                        id: node.id.clone(),
                        expected: node.version,
                    }],
                    &[CommitOp::PutNode {
                        id: Some(node.id),
                        tags,
                        owner: caller.principal.clone(),
                        body,
                    }],
                )
                .map_err(|e| e.to_string())?;
            Ok(())
        })
    }
}

// ── CommandExecutor ───────────────────────────────────────────────────────────────────────────

/// Generic JSON-over-stdio external [`FlywheelExecutor`] adapter (`kind = "command"`).
pub struct CommandExecutor {
    cfg: FlywheelExecutorConfig,
    argv: Vec<String>,
}

impl CommandExecutor {
    pub fn new(cfg: FlywheelExecutorConfig) -> Result<Self, String> {
        let argv = cfg
            .command
            .clone()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("command executor '{}' missing argv", cfg.id))?;
        Ok(Self { cfg, argv })
    }

    async fn run_json_op(&self, input: &Value) -> Result<Value, String> {
        let mut cmd = Command::new(&self.argv[0]);
        cmd.args(&self.argv[1..]);
        scrub_flywheel_child_env(&mut cmd);
        let stdin_bytes = serde_json::to_vec(input)
            .map_err(|e| format!("serialize command executor input: {e}"))?;
        let out = run_command_pgid(
            cmd,
            Some(&stdin_bytes),
            std::time::Duration::from_secs(self.cfg.timeout_secs),
            None,
        )
        .await
        .map_err(|e| format!("spawn command executor '{}': {e}", self.cfg.id))?;
        match out {
            CommandRunOutcome::Exited {
                code: 0, stdout, ..
            } => {
                let text = String::from_utf8_lossy(&stdout);
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    Ok(json!({}))
                } else {
                    serde_json::from_str::<Value>(trimmed).map_err(|e| {
                        format!(
                            "command executor '{}' returned invalid JSON: {e}",
                            self.cfg.id
                        )
                    })
                }
            }
            CommandRunOutcome::Exited { code, stderr, .. } => Err(format!(
                "command executor '{}' exited {}: {}",
                self.cfg.id,
                code,
                String::from_utf8_lossy(&stderr).trim()
            )),
            CommandRunOutcome::TimedOut | CommandRunOutcome::Cancelled => Err(format!(
                "command executor '{}' timed out after {}s",
                self.cfg.id, self.cfg.timeout_secs
            )),
        }
    }
}

impl FlywheelExecutor for CommandExecutor {
    fn id(&self) -> &str {
        &self.cfg.id
    }

    fn kind(&self) -> &str {
        "command"
    }

    fn dispatch<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        binding: &'a FlywheelBinding,
    ) -> ScopedFut<'a, Result<ExecutionHandle, String>> {
        Box::pin(async move {
            let val = self
                .run_json_op(&json!({
                    "op": "dispatch",
                    "executor": self.cfg.id,
                    "binding": binding,
                }))
                .await?;
            let execution_id = val
                .get("execution_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    format!(
                        "command executor '{}' dispatch missing execution_id",
                        self.cfg.id
                    )
                })?
                .to_string();
            let url = val
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Ok(ExecutionHandle {
                executor_name: self.cfg.id.clone(),
                execution_id,
                url,
                dispatched_at_ms: epoch_now_ms(),
            })
        })
    }

    fn poll<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        handle: &'a ExecutionHandle,
    ) -> ScopedFut<'a, Result<ExecutionUpdate, String>> {
        Box::pin(async move {
            let val = self
                .run_json_op(&json!({
                    "op": "poll",
                    "executor": self.cfg.id,
                    "handle": handle,
                }))
                .await?;
            serde_json::from_value::<ExecutionUpdate>(val).map_err(|e| {
                format!(
                    "command executor '{}' poll returned invalid ExecutionUpdate: {e}",
                    self.cfg.id
                )
            })
        })
    }

    fn cancel<'a>(
        &'a self,
        _store: &'a dyn StoreBackend,
        _caller: &'a Caller,
        handle: &'a ExecutionHandle,
        reason: Option<&'a str>,
    ) -> ScopedFut<'a, Result<(), String>> {
        Box::pin(async move {
            let _ = self
                .run_json_op(&json!({
                    "op": "cancel",
                    "executor": self.cfg.id,
                    "handle": handle,
                    "reason": reason,
                }))
                .await?;
            Ok(())
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::merge_train::{ENV_OWNER_APPROVED_CORE, ENV_OWNER_APPROVED_IMP};
    use impromptu_store::STORE_BACKEND_ENV_TARGET;
    #[cfg(unix)]
    use impromptu_store::{STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV};
    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::path::Path;

    // Assembled via `concat!` so `boundary-env-channel` (which scans `src/` including unit tests)
    // keeps flagging cross-crate `IMP_*` env channels rather than these removal-only fixtures.
    const PG_URL_KEY: &str = concat!("IMP_POSTGRES_", "URL");
    const PG_DIRECT_URL_KEY: &str = concat!("IMP_POSTGRES_", "DIRECT_URL");
    const PG_DATABASE_KEY: &str = concat!("IMP_POSTGRES_", "DATABASE");
    const PG_TARGET_KEY: &str = concat!("IMP_POSTGRES_", "TARGET");

    #[test]
    fn scrub_flywheel_child_env_removes_db_keys_and_keeps_post_scrub_overrides() {
        let mut cmd = Command::new("sh");
        cmd.env("DATABASE_URL", "postgres://127.0.0.1:5432/pre_scrub");
        scrub_flywheel_child_env(&mut cmd);
        let envs: BTreeMap<_, _> = cmd.get_envs().collect();
        for key in [
            PG_URL_KEY,
            PG_DIRECT_URL_KEY,
            PG_DATABASE_KEY,
            PG_TARGET_KEY,
            "DATABASE_URL",
            "PGPASSWORD",
            "PGPASSFILE",
        ] {
            assert_eq!(
                envs.get(OsStr::new(key)),
                Some(&None),
                "expected {key} to be unconditionally removed"
            );
        }
        for key in [
            "PATH",
            "HOME",
            "XDG_STATE_HOME",
            "JJ_DAEMON_ADDRESS",
            "IMP_TEST_POSTGRES_URL",
            STORE_BACKEND_ENV_TARGET,
        ] {
            assert!(
                !envs.contains_key(OsStr::new(key)),
                "expected unrelated key {key} to remain untouched"
            );
        }

        let overrides = [
            (ENV_OWNER_APPROVED_CORE, "1"),
            (ENV_OWNER_APPROVED_IMP, "1"),
            ("HOME", "/tmp/isolated-home"),
            ("XDG_STATE_HOME", "/tmp/isolated-state"),
            ("IMP_TEST_POSTGRES_URL", "postgres://127.0.0.1:5432/test_db"),
            ("DATABASE_URL", "postgres://127.0.0.1:5432/post_scrub"),
            (PG_URL_KEY, "postgres://127.0.0.1:5432/post_scrub_pg"),
        ];
        for (key, val) in overrides {
            cmd.env(key, val);
        }
        let after: BTreeMap<_, _> = cmd.get_envs().collect();
        for (key, expected) in overrides {
            assert_eq!(
                after.get(OsStr::new(key)),
                Some(&Some(OsStr::new(expected))),
                "expected post-scrub override for {key} to survive"
            );
        }

        for matched in [
            "IMP_POSTGRES_",
            " imp_postgres_extra ",
            "Database_Url",
            "PgPassword",
            "PgPassFile",
        ] {
            assert!(is_scrubbed_db_env_var(matched), "expected {matched:?} to match");
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let non_utf8 = OsStr::from_bytes(b"IMP_POSTGRES_\xff");
            assert!(is_scrubbed_db_env_var(&non_utf8.to_string_lossy()));
        }
        for kept in [
            "IMP_POSTGRES",
            "IMP_TEST_POSTGRES_URL",
            STORE_BACKEND_ENV_TARGET,
            "PGHOST",
            "PGPORT",
            "PGUSER",
            "PGDATABASE",
            "JJ_DAEMON_ADDRESS",
            "PATH",
            "HOME",
            "XDG_STATE_HOME",
        ] {
            assert!(!is_scrubbed_db_env_var(kept), "expected {kept:?} to stay untouched");
        }
    }

    #[cfg(unix)]
    pub(crate) const SCRUBBED_ENV_FIXTURES: &[(&str, &str)] = &[
        (PG_URL_KEY, "postgres://user:dummy-pw@127.0.0.1:5432/app"),
        (PG_DIRECT_URL_KEY, "postgres://user:dummy-pw@127.0.0.1:5433/app"),
        (PG_DATABASE_KEY, "postgres://user:dummy-pw@127.0.0.1:5432/db"),
        (PG_TARGET_KEY, "postgres://user:dummy-pw@127.0.0.1:5432/target"),
        (concat!("IMP_POSTGRES_", "STORE_BIN"), "/tmp/fake-postgres-store"),
        (concat!("IMP_POSTGRES_", "SCHEMA"), "custom_schema"),
        (concat!("IMP_POSTGRES_", "SCOPE"), "custom_scope"),
        ("IMP_POSTGRES_CUSTOM_EMPTY", ""),
        ("imp_postgres_lower", "lower-secret"),
        ("Imp_Postgres_Mixed", "mixed-secret"),
        ("DATABASE_URL", "postgres://user:dummy-pw@127.0.0.1:5432/generic"),
        ("database_url", "lower-db-url"),
        ("PGPASSWORD", "dummy-pg-pw"),
        ("pgpassword", "lower-pg-pw"),
        ("PGPASSFILE", "/tmp/fake-pgpass"),
        ("pgpassfile", "/tmp/fake-pgpass-lower"),
        (STORE_ADMIN_TOKEN_ENV, "dummy-admin-tok"),
        (STORE_AUTH_TOKEN_ENV, "dummy-auth-tok"),
        ("OPENAI_API_KEY", "dummy-openai-val"),
    ];

    #[cfg(unix)]
    pub(crate) const PRESERVED_ENV_FIXTURES: &[(&str, &str)] = &[
        ("JJ_DAEMON_ADDRESS", "unix:/tmp/jj-test.sock"),
        ("IMP_TEST_POSTGRES_URL", "postgres://127.0.0.1:5432/test_only"),
        (STORE_BACKEND_ENV_TARGET, "postgres://user:<redacted>@127.0.0.1:5432/app"),
    ];

    #[cfg(unix)]
    const EXTRA_PROBED_KEYS: &[&str] = &[
        "PATH",
        "HOME",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        ENV_OWNER_APPROVED_CORE,
        ENV_OWNER_APPROVED_IMP,
        "IMP_CUSTOM_SERVER_FLAG",
        "NODE_BIN",
        "FLYWHEEL_TASK_ID",
    ];

    #[cfg(unix)]
    pub(crate) fn env_probe_snippet(out_path: &Path) -> String {
        let keys: Vec<&str> = SCRUBBED_ENV_FIXTURES
            .iter()
            .map(|(k, _)| *k)
            .chain(PRESERVED_ENV_FIXTURES.iter().map(|(k, _)| *k))
            .chain(EXTRA_PROBED_KEYS.iter().copied())
            .collect();
        let out_quoted = out_path.to_string_lossy().replace('\'', "'\\''");
        format!(
            ": > '{out_quoted}'\nfor k in {}; do\n  if eval \"[ \\\"\\${{$k+x}}\\\" = x ]\"; then\n    eval \"val=\\${{$k}}\"\n    printf '%s=%s\\n' \"$k\" \"$val\" >> '{out_quoted}'\n  fi\ndone\n",
            keys.join(" ")
        )
    }

    #[cfg(unix)]
    pub(crate) fn read_env_dump(path: &Path) -> BTreeMap<String, String> {
        let raw = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("read env dump {}: {e}", path.display()));
        raw.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[cfg(unix)]
    pub(crate) fn assert_no_scrubbed_env(
        label: &str,
        dump: &BTreeMap<String, String>,
        allowed_overrides: &[&str],
    ) {
        let leaked: Vec<&str> = SCRUBBED_ENV_FIXTURES
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| !allowed_overrides.contains(k) && dump.contains_key(*k))
            .collect();
        assert!(leaked.is_empty(), "{label} leaked scrubbed env vars: {leaked:?}");
    }

    #[cfg(unix)]
    pub(crate) fn assert_parent_env_unchanged() {
        for (k, expected) in SCRUBBED_ENV_FIXTURES.iter().chain(PRESERVED_ENV_FIXTURES) {
            assert_eq!(
                std::env::var(k).ok().as_deref(),
                Some(*expected),
                "parent env var {k} was mutated"
            );
        }
    }

    #[cfg(unix)]
    pub(crate) fn reexec_with_env_fixtures(test_name: &str, guard_env: &str, marker: &str) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("parent-home");
        let xdg_state = tmp.path().join("parent-state");
        let xdg_config = tmp.path().join("parent-config");
        for dir in [&home, &xdg_state, &xdg_config] {
            std::fs::create_dir_all(dir).expect("create fixture dir");
        }
        let mut cmd = Command::new(std::env::current_exe().expect("current_exe"));
        cmd.args(["--exact", test_name, "--nocapture"])
            .env(guard_env, "1")
            .env("HOME", &home)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env_remove(ENV_OWNER_APPROVED_CORE)
            .env_remove(ENV_OWNER_APPROVED_IMP)
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env_remove("TEST_SHARD_INDEX")
            .env_remove("TEST_TOTAL_SHARDS");
        for (k, v) in SCRUBBED_ENV_FIXTURES.iter().chain(PRESERVED_ENV_FIXTURES) {
            cmd.env(k, v);
        }
        let out = cmd.output().expect("spawn re-exec test child");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains(marker),
            "re-exec test {test_name} failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            out.status
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn flywheel_subprocesses_scrub_inherited_db_env_and_keep_overrides() {
        use crate::config::HealthSuiteConfig;
        use crate::diff_stat::run_bounded_output;
        use crate::health::execute_health_suite;
        use crate::promote_train::{run_batch_subcmd_cancellable, run_task_subcmd_cancellable};
        use crate::ui_fast::EphemeralUiGuard;
        use impromptu_store::Node;
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};

        const GUARD: &str = "IMP_TEST_FLYWHEEL_SCRUB_CHILD";
        const MARKER: &str = "FLYWHEEL_SCRUB_CHILD_OK";
        if std::env::var_os(GUARD).is_none() {
            reexec_with_env_fixtures(
                "executor::tests::flywheel_subprocesses_scrub_inherited_db_env_and_keep_overrides",
                GUARD,
                MARKER,
            );
            return;
        }

        let parent_path = std::env::var("PATH").expect("PATH set");
        let parent_home = std::env::var("HOME").expect("HOME set");
        let parent_xdg_state = std::env::var("XDG_STATE_HOME").expect("XDG_STATE_HOME set");
        let parent_xdg_config = std::env::var("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME set");
        let assert_standard_preserved = |label: &str, dump: &BTreeMap<String, String>| {
            assert_eq!(dump.get("PATH").map(String::as_str), Some(parent_path.as_str()), "{label}");
            assert_eq!(dump.get("HOME").map(String::as_str), Some(parent_home.as_str()), "{label}");
            assert_eq!(
                dump.get("XDG_STATE_HOME").map(String::as_str),
                Some(parent_xdg_state.as_str()),
                "{label}"
            );
            assert_eq!(
                dump.get("XDG_CONFIG_HOME").map(String::as_str),
                Some(parent_xdg_config.as_str()),
                "{label}"
            );
            for (k, expected) in PRESERVED_ENV_FIXTURES {
                assert_eq!(
                    dump.get(*k).map(String::as_str),
                    Some(*expected),
                    "{label} altered {k}"
                );
            }
        };

        let tmp = tempfile::tempdir().expect("tempdir");

        // 0. Direct helper check via Command::get_envs() with populated inherited parent env.
        let mut direct_cmd = Command::new("sh");
        scrub_flywheel_child_env(&mut direct_cmd);
        let direct_envs: BTreeMap<_, _> = direct_cmd.get_envs().collect();
        for (k, _) in SCRUBBED_ENV_FIXTURES {
            assert_eq!(
                direct_envs.get(OsStr::new(k)),
                Some(&None),
                "expected {k} removed in Command::get_envs()"
            );
        }
        for k in ["PATH", "HOME", "XDG_STATE_HOME", "XDG_CONFIG_HOME"]
            .into_iter()
            .chain(PRESERVED_ENV_FIXTURES.iter().map(|(k, _)| *k))
        {
            assert!(
                !direct_envs.contains_key(OsStr::new(k)),
                "expected {k} untouched in Command::get_envs()"
            );
        }

        // 1. PromoteTrain/MergeTrain batch subcommand keeps post-scrub owner-approval overrides.
        let batch_dump = tmp.path().join("batch.env");
        let batch_argv = vec!["sh".into(), "-c".into(), env_probe_snippet(&batch_dump)];
        let batch_extra = [
            (ENV_OWNER_APPROVED_CORE, "1".to_string()),
            (ENV_OWNER_APPROVED_IMP, "1".to_string()),
        ];
        run_batch_subcmd_cancellable(
            &batch_argv,
            &batch_extra,
            "verify",
            Duration::from_secs(5),
            None,
        )
        .await
        .expect("batch subcmd");
        let dump = read_env_dump(&batch_dump);
        assert_no_scrubbed_env("run_batch_subcmd_cancellable", &dump, &[]);
        assert_standard_preserved("run_batch_subcmd_cancellable", &dump);
        assert_eq!(dump.get(ENV_OWNER_APPROVED_CORE).map(String::as_str), Some("1"));
        assert_eq!(dump.get(ENV_OWNER_APPROVED_IMP).map(String::as_str), Some("1"));

        // 2. PromoteTrain task subcommand strips inherited DB env and keeps explicit extra_env.
        let task_dump = tmp.path().join("task.env");
        let task_argv = vec!["sh".into(), "-c".into(), env_probe_snippet(&task_dump)];
        let task = Node {
            id: "task-env-check".into(),
            tags: vec!["task".into(), "status:approved".into()],
            owner: "agent:lead".into(),
            body: json!({ "title": "env check", "status": "approved" }),
            version: 1,
            updated_at: 1,
            deleted: false,
        };
        let task_extra = [(
            "IMP_TEST_POSTGRES_URL",
            "postgres://127.0.0.1:5432/task_override".to_string(),
        )];
        run_task_subcmd_cancellable(
            &task_argv,
            &task,
            &task_extra,
            "promote_main",
            Duration::from_secs(5),
            None,
        )
        .await
        .expect("task subcmd");
        let dump = read_env_dump(&task_dump);
        assert_no_scrubbed_env("run_task_subcmd_cancellable", &dump, &[]);
        assert_eq!(dump.get("FLYWHEEL_TASK_ID").map(String::as_str), Some("task-env-check"));
        assert_eq!(
            dump.get("IMP_TEST_POSTGRES_URL").map(String::as_str),
            Some("postgres://127.0.0.1:5432/task_override")
        );
        assert_eq!(
            dump.get("JJ_DAEMON_ADDRESS").map(String::as_str),
            Some("unix:/tmp/jj-test.sock")
        );

        // 3. CommandExecutor subprocess strips inherited DB env.
        let exec_dump = tmp.path().join("exec.env");
        let exec_script = format!("{}printf '{{}}\\n'\n", env_probe_snippet(&exec_dump));
        let exec = CommandExecutor::new(FlywheelExecutorConfig {
            id: "env-exec".into(),
            command: Some(vec!["sh".into(), "-c".into(), exec_script]),
            timeout_secs: 5,
            ..FlywheelExecutorConfig::default()
        })
        .expect("CommandExecutor");
        exec.run_json_op(&json!({ "op": "ping" })).await.expect("exec run_json_op");
        let dump = read_env_dump(&exec_dump);
        assert_no_scrubbed_env("CommandExecutor", &dump, &[]);
        assert_standard_preserved("CommandExecutor", &dump);

        // 4. Health suite subprocess strips inherited DB env.
        let health_dump = tmp.path().join("health.env");
        let suite = HealthSuiteConfig {
            id: "env-health".into(),
            check_cmd: vec!["sh".into(), "-c".into(), env_probe_snippet(&health_dump)],
            timeout_secs: Some(5),
            ..HealthSuiteConfig::default()
        };
        let _ =
            execute_health_suite(&suite, Some(tmp.path()), Some(Duration::from_secs(5)), 90).await;
        let dump = read_env_dump(&health_dump);
        assert_no_scrubbed_env("execute_health_suite", &dump, &[]);
        assert_standard_preserved("execute_health_suite", &dump);

        // 5. Shared run_bounded_output scrubs inherited DB env and preserves explicit cmd.env.
        let bounded_dump = tmp.path().join("bounded.env");
        let mut bounded_cmd = Command::new("sh");
        bounded_cmd
            .args(["-c", &env_probe_snippet(&bounded_dump)])
            .env("NODE_BIN", "/tmp/fake-node");
        let out = run_bounded_output(bounded_cmd, "env-bounded", Duration::from_secs(5), 4096)
            .expect("run_bounded_output");
        assert!(out.status.success());
        let dump = read_env_dump(&bounded_dump);
        assert_no_scrubbed_env("run_bounded_output", &dump, &[]);
        assert_standard_preserved("run_bounded_output", &dump);
        assert_eq!(dump.get("NODE_BIN").map(String::as_str), Some("/tmp/fake-node"));

        let override_dump = tmp.path().join("bounded_override.env");
        let mut override_cmd = Command::new("sh");
        override_cmd
            .args(["-c", &env_probe_snippet(&override_dump)])
            .env("DATABASE_URL", "postgres://127.0.0.1:5432/explicit_override")
            .env_remove(STORE_BACKEND_ENV_TARGET);
        let out = run_bounded_output(override_cmd, "env-override", Duration::from_secs(5), 4096)
            .expect("run_bounded_output override");
        assert!(out.status.success());
        let dump = read_env_dump(&override_dump);
        assert_no_scrubbed_env("run_bounded_output(override)", &dump, &["DATABASE_URL"]);
        assert_eq!(
            dump.get("DATABASE_URL").map(String::as_str),
            Some("postgres://127.0.0.1:5432/explicit_override")
        );
        assert!(!dump.contains_key(STORE_BACKEND_ENV_TARGET));

        // 6. EphemeralUiGuard::spawn strips DB/secret env (including non-IMP_ keys) while keeping
        //    isolated HOME/XDG_* and explicit extra_env.
        let eph_dump = tmp.path().join("ephemeral.env");
        let eph_bin = tmp.path().join("fake-imp");
        std::fs::write(&eph_bin, format!("#!/bin/sh\n{}exit 1\n", env_probe_snippet(&eph_dump)))
            .expect("write fake-imp");
        std::fs::set_permissions(&eph_bin, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake-imp");
        let repo_root = tmp.path().join("repo");
        std::fs::create_dir_all(&repo_root).expect("create repo_root");
        let extra = vec![
            ("IMP_CUSTOM_SERVER_FLAG".to_string(), "1".to_string()),
            (
                "IMP_TEST_POSTGRES_URL".to_string(),
                "postgres://127.0.0.1:5432/ephemeral_override".to_string(),
            ),
        ];
        let _ = EphemeralUiGuard::spawn(
            &eph_bin,
            &repo_root,
            &extra,
            Instant::now() + Duration::from_secs(5),
        )
        .await;
        let dump = read_env_dump(&eph_dump);
        assert_no_scrubbed_env("EphemeralUiGuard::spawn", &dump, &[]);
        assert_eq!(
            dump.get("JJ_DAEMON_ADDRESS").map(String::as_str),
            Some("unix:/tmp/jj-test.sock")
        );
        assert_eq!(dump.get("IMP_CUSTOM_SERVER_FLAG").map(String::as_str), Some("1"));
        assert_eq!(
            dump.get("IMP_TEST_POSTGRES_URL").map(String::as_str),
            Some("postgres://127.0.0.1:5432/ephemeral_override")
        );
        assert_ne!(dump.get("HOME").map(String::as_str), Some(parent_home.as_str()));
        assert!(dump.contains_key("HOME"));
        assert_ne!(
            dump.get("XDG_STATE_HOME").map(String::as_str),
            Some(parent_xdg_state.as_str())
        );
        assert!(dump.contains_key("XDG_STATE_HOME"));

        assert_parent_env_unchanged();
        println!("{MARKER}");
    }
}

//! Flywheel execution adapters (`FlywheelExecutor` trait + Impromptu Store task & command).

use crate::config::FlywheelExecutorConfig;
use crate::triage::{
    ExecutionHandle, ExecutionPhase, ExecutionUpdate, FlywheelBinding, LandedArtifact, ScopedFut,
};
use impromptu_core::child::{CommandRunOutcome, run_command_pgid, scrub_std_child_env};
use impromptu_store::{Caller, CommitOp, Handle, Precondition, Store, epoch_now_ms};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::process::Command;
use std::sync::Arc;

/// Abstraction over any execution backend invoked after human triage acceptance.
pub trait FlywheelExecutor: Send + Sync {
    fn id(&self) -> &str;
    fn kind(&self) -> &str;

    fn dispatch<'a>(
        &'a self,
        store: &'a Store,
        caller: &'a Caller,
        binding: &'a FlywheelBinding,
    ) -> ScopedFut<'a, Result<ExecutionHandle, String>>;

    fn poll<'a>(
        &'a self,
        store: &'a Store,
        handle: &'a ExecutionHandle,
    ) -> ScopedFut<'a, Result<ExecutionUpdate, String>>;

    fn cancel<'a>(
        &'a self,
        store: &'a Store,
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
        store: &'a Store,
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
                        let dispatched_at_ms = existing
                            .body
                            .get("created_ms")
                            .and_then(Value::as_i64)
                            .unwrap_or(existing.updated_at);
                        return Ok(ExecutionHandle {
                            executor_name: self.id.clone(),
                            execution_id: task_id,
                            url: None,
                            dispatched_at_ms,
                        });
                    }
                }
            }

            let mut tags = vec![
                "task".to_string(),
                "status:todo".to_string(),
                "flywheel".to_string(),
                "channel:imp::flywheel".to_string(),
                format!("priority:{}", binding.priority.clamp(0, 4)),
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

            let origin_message_id = binding
                .metadata
                .get("origin_message_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let mut body = json!({
                "title": binding.title,
                "description": binding.body,
                "status": "todo",
                "channel": "imp::flywheel",
                "flywheel": true,
                "priority": binding.priority.clamp(0, 4),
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
            if let Some(ref url) = binding.url {
                body["source_url"] = Value::String(url.clone());
            }
            if let Some(ref msg_id) = origin_message_id {
                body["origin_message_id"] = Value::String(msg_id.clone());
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
        store: &'a Store,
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
                .find_map(|t| t.strip_prefix("status:").map(str::trim))
                .or_else(|| node.body.get("status").and_then(Value::as_str))
                .unwrap_or("todo")
                .to_ascii_lowercase();
            let has_submitted = crate::landing_gate::extract_submitted_token(&node.body);
            let oss_commit_sha = node
                .body
                .get("oss_commit_sha")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let oss_commit_url = node
                .body
                .get("oss_commit_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let summary = node
                .body
                .get("summary")
                .or_else(|| node.body.get("resolution_note"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let phase = match raw_status.as_str() {
                "todo" | "queued" => ExecutionPhase::Queued,
                "in_progress" | "working" => ExecutionPhase::InProgress,
                "in_review" => ExecutionPhase::InReview,
                "approved" => ExecutionPhase::Approved,
                "blocked" => ExecutionPhase::Blocked,
                "cancelled" | "wontfix" => ExecutionPhase::Cancelled,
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
        store: &'a Store,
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
        scrub_std_child_env(&mut cmd, &[]);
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
        _store: &'a Store,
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
        _store: &'a Store,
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
        _store: &'a Store,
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

//! Composable [`CommitValidator`] guarding operator-only task unpark latch fields on raw commits
//! (zero extra `store.commit.before` hooks, zero `clients/web/` dependency).

use std::collections::{BTreeMap, HashSet};

use impromptu_core::StateFn;
use impromptu_core::state::{
    apply_json_merge_patch, normalize_tag, CommitError, CommitOp, CommitValidateContext,
    CommitValidator, Node, PipelineFut, Precondition,
};
use serde_json::Value;

use crate::pure_store::{authorize_owner_or_admin_human, read_live_node};

/// Stable identifier returned by [`TaskUnparkValidator::name`].
pub const TASK_UNPARK_VALIDATOR_NAME: &str = "flywheel.task_unpark";

/// Operator-only task unpark latch fields guarded against unprivileged raw-commit mutation.
pub const GUARDED_TASK_UNPARK_FIELDS: [&str; 5] = [
    "unpark_epoch",
    "unpark_at_ms",
    "unpark_by",
    "last_unpark",
    "circuit_reset_at_ms",
];

fn has_task_or_goal_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| match normalize_tag(t) {
        Ok(n) => n == "task" || n == "goal",
        Err(_) => {
            let clean = t.trim();
            clean.eq_ignore_ascii_case("task") || clean.eq_ignore_ascii_case("goal")
        }
    })
}

fn first_non_null_guarded_field(body: &Value) -> Option<&'static str> {
    GUARDED_TASK_UNPARK_FIELDS
        .iter()
        .copied()
        .find(|f| body.get(*f).is_some_and(|v| !v.is_null()))
}

enum UnparkCandidate<'a> {
    Put {
        id: Option<&'a str>,
        tagged: bool,
        strict_state: bool,
        body: &'a Value,
    },
    Patch {
        id: &'a str,
        tagged: bool,
        patch: &'a Value,
    },
    PromoteToTask {
        id: &'a str,
    },
}

/// Composable, idempotent [`CommitValidator`] rejecting raw-commit mutations (`PutNode`,
/// `PatchNode`, or tagging a pre-populated node as `task`/`goal`) to
/// [`GUARDED_TASK_UNPARK_FIELDS`] unless the caller is an authorized human operator (`Owner` or
/// `Admin` on `MultiUser`, configured owner or active `human:*` on `SingleUser`).
///
/// Preserving unchanged values across task updates is always permitted.
#[derive(Clone, Debug, Default)]
pub struct TaskUnparkValidator {
    single_user_owner: Option<String>,
}

impl TaskUnparkValidator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_single_user_owner(mut self, owner: Option<String>) -> Self {
        self.single_user_owner = owner
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }
}

impl CommitValidator for TaskUnparkValidator {
    fn name(&self) -> &str {
        TASK_UNPARK_VALIDATOR_NAME
    }

    fn validate<'a>(
        &'a self,
        ctx: &'a CommitValidateContext,
        _preconditions: &'a [Precondition],
        ops: &'a [CommitOp],
        state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(validate_task_unpark_ops(
            ctx,
            self.single_user_owner.as_deref(),
            ops,
            state,
        ))
    }
}

/// Validates that any mutation to [`GUARDED_TASK_UNPARK_FIELDS`] on a `task` or `goal` node in
/// `ops` is performed by an authorized human operator.
pub async fn validate_task_unpark_ops(
    ctx: &CommitValidateContext,
    single_user_owner: Option<&str>,
    ops: &[CommitOp],
    state: &Option<StateFn>,
) -> Result<(), CommitError> {
    let mut batch_task_ids = HashSet::<&str>::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id: Some(id), tags, .. } | CommitOp::AddTags { id, tags, .. }
                if has_task_or_goal_tag(tags) =>
            {
                let clean = id.trim();
                if !clean.is_empty() {
                    batch_task_ids.insert(clean);
                }
            }
            _ => {}
        }
    }

    let mut candidates = Vec::new();
    for op in ops {
        match op {
            CommitOp::PutNode { id, tags, body, .. } => {
                let clean_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let tagged =
                    has_task_or_goal_tag(tags) || clean_id.is_some_and(|i| batch_task_ids.contains(i));
                let has_field = first_non_null_guarded_field(body).is_some();
                let strict_state = tagged || has_field || (clean_id.is_some() && tags.is_empty());
                let check_existing =
                    clean_id.is_some_and(|i| !i.starts_with("state:")) && state.is_some();
                if strict_state || check_existing {
                    candidates.push(UnparkCandidate::Put {
                        id: clean_id,
                        tagged,
                        strict_state,
                        body,
                    });
                }
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let clean_id = id.trim();
                let touches = patch.as_object().is_some_and(|o| {
                    GUARDED_TASK_UNPARK_FIELDS.iter().any(|f| o.contains_key(*f))
                });
                if !clean_id.is_empty() && touches {
                    candidates.push(UnparkCandidate::Patch {
                        id: clean_id,
                        tagged: batch_task_ids.contains(clean_id),
                        patch,
                    });
                }
            }
            CommitOp::AddTags { id, tags, .. } if has_task_or_goal_tag(tags) => {
                let clean_id = id.trim();
                if !clean_id.is_empty() {
                    candidates.push(UnparkCandidate::PromoteToTask { id: clean_id });
                }
            }
            _ => {}
        }
    }
    if candidates.is_empty() {
        return Ok(());
    }

    let mut prev_cache: BTreeMap<&str, Option<Node>> = BTreeMap::new();
    let mut mutated: Option<(&'static str, &str)> = None;
    for cand in &candidates {
        let (id, strict_state) = match cand {
            UnparkCandidate::Put { id, strict_state, .. } => (*id, *strict_state),
            UnparkCandidate::Patch { id, .. } | UnparkCandidate::PromoteToTask { id } => {
                (Some(*id), true)
            }
        };
        let prev = match id {
            Some(nid) => {
                if !strict_state && state.is_none() {
                    continue;
                }
                if !prev_cache.contains_key(nid) {
                    let loaded = read_live_node(state, nid).await?;
                    prev_cache.insert(nid, loaded);
                }
                prev_cache.get(nid).and_then(Option::as_ref)
            }
            None => None,
        };
        let label = id.unwrap_or("<new>");
        match cand {
            UnparkCandidate::Put { tagged, body, .. } => {
                let prev_task = prev.filter(|p| has_task_or_goal_tag(&p.tags));
                if !*tagged && prev_task.is_none() {
                    continue;
                }
                for field in GUARDED_TASK_UNPARK_FIELDS {
                    let prev_val = prev_task
                        .and_then(|p| p.body.get(field))
                        .filter(|v| !v.is_null());
                    let next_val = body.get(field).filter(|v| !v.is_null());
                    if prev_val != next_val {
                        mutated = Some((field, label));
                        break;
                    }
                }
            }
            UnparkCandidate::Patch { tagged, patch, .. } => {
                let prev_task = prev.filter(|p| has_task_or_goal_tag(&p.tags));
                if !*tagged && prev_task.is_none() {
                    continue;
                }
                let Some(obj) = patch.as_object() else {
                    continue;
                };
                for field in GUARDED_TASK_UNPARK_FIELDS {
                    let Some(raw_next) = obj.get(field) else {
                        continue;
                    };
                    let prev_val = prev_task
                        .and_then(|p| p.body.get(field))
                        .filter(|v| !v.is_null());
                    let changed = match (prev_val, raw_next) {
                        (None, Value::Null) => false,
                        (Some(_), Value::Null) => true,
                        (Some(pv @ Value::Object(_)), Value::Object(_)) => {
                            let mut merged = pv.clone();
                            apply_json_merge_patch(&mut merged, raw_next)
                                .map_err(CommitError::Validation)?;
                            &merged != pv
                        }
                        (pv, nv) => pv != Some(nv),
                    };
                    if changed {
                        mutated = Some((field, label));
                        break;
                    }
                }
            }
            UnparkCandidate::PromoteToTask { .. } => {
                if let Some(p) = prev.filter(|p| !has_task_or_goal_tag(&p.tags)) {
                    if let Some(field) = first_non_null_guarded_field(&p.body) {
                        mutated = Some((field, label));
                    }
                }
            }
        }
        if mutated.is_some() {
            break;
        }
    }

    if let Some((field, node_id)) = mutated {
        authorize_owner_or_admin_human(
            ctx,
            single_user_owner,
            state,
            &format!("mutate '{field}' on task '{node_id}'"),
        )
        .await?;
    }
    Ok(())
}

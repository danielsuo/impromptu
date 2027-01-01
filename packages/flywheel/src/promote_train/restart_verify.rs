//! Detached-restart promotion verification and serving-revision drift clamping.
//!
//! When a binary `promote_main_cmd` schedules a detached self-restart and returns
//! `restart_pending: true` before the restarted service passes readiness, `PromoteTrain`
//! persists [`PendingRestartPromotion`] instead of immediately advancing watermarks or
//! closing tasks `status:done`. Subsequent ticks probe `serving_rev_cmd` (returning
//! [`ServingRevProbe`]) strictly before auto-closing `submitted_cl <= last_promoted_rev`
//! tasks so rolled-back LKG daemons never falsely close failed batches.

use crate::channel::{FLYWHEEL_CHANNEL, FLYWHEEL_CHANNEL_TAG};
use crate::promote_train::{BatchTier, PromoteTrainState, is_false};
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Precondition, StoreBackend, StoreBackendExt, normalize_tags, opt_trimmed_str,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Minimum detached-restart verification timeout (seconds), guaranteeing a `120s`
/// restart plus LKG rollback completes cleanly without premature timeout.
pub const MIN_RESTART_VERIFY_TIMEOUT_SECS: u64 = 180;
/// Upper bound on detached-restart verification timeout (seconds).
pub const MAX_RESTART_VERIFY_TIMEOUT_SECS: u64 = 600;
/// Cache TTL (ms) for `serving_rev_cmd` drift checks while `pending_restart` is `None`
/// and `PromoteTrain` is actively closing or promoting tasks.
pub const SERVING_REV_DRIFT_CACHE_TTL_MS: i64 = 30_000;
/// Maximum subprocess timeout (seconds) for a single `serving_rev_cmd` probe invocation.
pub const MAX_SERVING_REV_PROBE_CMD_TIMEOUT_SECS: u64 = 30;
/// Minimum subprocess timeout (seconds) for a single `serving_rev_cmd` probe invocation.
pub const MIN_SERVING_REV_PROBE_CMD_TIMEOUT_SECS: u64 = 5;

pub const ACTION_RESTART_VERIFICATION_PENDING: &str = "restart_verification_pending";
pub const ACTION_RESTART_ROLLBACK_DETECTED: &str = "restart_rollback_detected";
pub const ACTION_SERVING_REV_DRIFT_CLAMPED: &str = "serving_rev_drift_clamped";
pub const ACTION_SERVING_REV_ADVANCED: &str = "serving_rev_advanced";
pub const EVENT_KIND_MESSAGE: &str = "message";
pub const ALERT_TARGET_ROLE_LEAD: &str = "role:lead";

/// Normalized JSON contract returned by `[flywheel.promotion].serving_rev_cmd`.
///
/// Re-exported from `impromptu_flywheel::promote_train` so LKG and downstream deploy
/// adapters share a single wire type.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServingRevProbe {
    pub ready: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_rev: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub rolled_back: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_reason: Option<String>,
}

impl ServingRevProbe {
    /// Returns the stamped serving revision (`> 0`), treating `0` or `None` as unstamped.
    pub fn effective_serving_rev(&self) -> Option<u64> {
        self.serving_rev.filter(|&rev| rev > 0)
    }

    /// Returns a trimmed, non-empty `boot_id` when present.
    pub fn normalized_boot_id(&self) -> Option<&str> {
        opt_trimmed_str(self.boot_id.as_deref())
    }
}

/// Durable checkpoint persisted on [`PromoteTrainState::pending_restart`] while a binary
/// promotion's detached restart is awaiting live serving-revision verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRestartPromotion {
    pub target_rev: u64,
    pub max_binary_cl: u64,
    pub from_rev: u64,
    pub batch_id: u64,
    #[serde(default)]
    pub batch_cls: Vec<u64>,
    pub started_ms: i64,
    pub requested_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_restart_boot_id: Option<String>,
    #[serde(default)]
    pub receipt: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_blocked_culprit_cl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_blocked_wait_tip: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_blocked_tier: Option<BatchTier>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub force_fast_forward_trace: bool,
}

/// Typed classification for a failed detached-restart verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RestartRollbackKind {
    ExplicitRollback,
    ServingRevRegressed,
    Timeout,
}

impl RestartRollbackKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExplicitRollback => "rolled_back",
            Self::ServingRevRegressed => "serving_rev_below_target",
            Self::Timeout => "restart_timeout",
        }
    }

    pub const fn default_culprit_class(self) -> &'static str {
        match self {
            Self::ExplicitRollback => "detached_restart_rollback",
            Self::ServingRevRegressed => "detached_restart_rev_mismatch",
            Self::Timeout => "detached_restart_timeout",
        }
    }
}

/// Pure reconciliation outcome for an active [`PendingRestartPromotion`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestartVerifyDecision {
    StillPending {
        elapsed_ms: i64,
        timeout_ms: i64,
        reason: String,
    },
    Confirmed {
        serving_rev: u64,
        boot_id: Option<String>,
    },
    Rollback {
        kind: RestartRollbackKind,
        reason: String,
        serving_rev: Option<u64>,
        boot_id: Option<String>,
    },
}

/// Detected live serving-revision drift below `last_promoted_binary_rev` when no
/// detached restart is currently pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServingRevDrift {
    pub serving_rev: u64,
    pub previous_promoted_rev: u64,
    pub previous_promoted_binary_rev: u64,
    pub clamped_promoted_rev: u64,
    pub boot_id: Option<String>,
}

/// Detected live serving-revision advance strictly above `last_promoted_binary_rev`
/// (e.g. an external verified binary promoter updated the live daemon) when no
/// detached restart is currently pending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServingRevAdvance {
    pub serving_rev: u64,
    pub previous_promoted_rev: u64,
    pub previous_promoted_binary_rev: u64,
    pub next_promoted_rev: u64,
    pub boot_id: Option<String>,
}

/// Per-process boot cache/throttle for `serving_rev_cmd` probes when `pending_restart` is `None`.
#[derive(Clone, Debug, Default)]
pub(crate) struct ServingRevProbeCache {
    boot_checked: bool,
    last_probe_at_ms: Option<i64>,
    last_probe: Option<ServingRevProbe>,
}

impl ServingRevProbeCache {
    /// Returns `true` when `PromoteTrain` should invoke `serving_rev_cmd` while
    /// `pending_restart` is `None`: always once per boot, and before closing/promoting
    /// once the bounded cache TTL has elapsed (or when the previous probe did not return
    /// a ready snapshot).
    pub(crate) fn should_probe(&self, now_ms: i64, has_work: bool) -> bool {
        if !self.boot_checked {
            return true;
        }
        if !has_work {
            return false;
        }
        let Some(probe) = self.last_probe.as_ref() else {
            return true;
        };
        if !probe.ready {
            return true;
        }
        let Some(last_at) = self.last_probe_at_ms else {
            return true;
        };
        now_ms.saturating_sub(last_at) >= SERVING_REV_DRIFT_CACHE_TTL_MS
    }

    pub(crate) fn record_probe(&mut self, now_ms: i64, probe: Option<ServingRevProbe>) {
        self.boot_checked = true;
        self.last_probe_at_ms = Some(now_ms);
        self.last_probe = probe;
    }

    pub(crate) fn cached_ready_probe(&self) -> Option<&ServingRevProbe> {
        self.last_probe.as_ref().filter(|p| p.ready)
    }

    pub(crate) fn cached_boot_id(&self) -> Option<String> {
        self.last_probe
            .as_ref()
            .and_then(|p| p.normalized_boot_id().map(str::to_string))
    }

    /// Drops a cached probe whose `serving_rev` is older than a newly committed binary watermark
    /// so synchronous binary promotions never trigger a stale-cache drift clamp on the next tick.
    pub(crate) fn invalidate_below(&mut self, min_binary_rev: u64) {
        if min_binary_rev == 0 {
            return;
        }
        let stale = self
            .last_probe
            .as_ref()
            .is_some_and(|p| p.effective_serving_rev().is_none_or(|r| r < min_binary_rev));
        if stale {
            self.last_probe = None;
            self.last_probe_at_ms = None;
        }
    }
}

/// Strictly parses `serving_rev_cmd` stdout JSON into a [`ServingRevProbe`].
pub fn parse_serving_rev_probe(raw: &str) -> Result<ServingRevProbe, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty output from serving_rev_cmd".to_string());
    }
    serde_json::from_str::<ServingRevProbe>(trimmed)
        .map_err(|e| format!("invalid JSON from serving_rev_cmd: {e}"))
}

/// Returns `true` when a promotion receipt indicates a detached restart (`restart_pending: true`).
pub fn receipt_restart_pending(receipt: &Value) -> bool {
    receipt
        .get("promote")
        .and_then(|p| p.get("restart_pending"))
        .and_then(Value::as_bool)
        .or_else(|| receipt.get("restart_pending").and_then(Value::as_bool))
        .unwrap_or(false)
}

/// Extracts an optional `pre_restart_boot_id` (or `boot_id`) returned by `promote_main_cmd`.
pub fn receipt_pre_restart_boot_id(receipt: &Value) -> Option<String> {
    let prom = receipt.get("promote").unwrap_or(receipt);
    ["pre_restart_boot_id", "boot_id"]
        .into_iter()
        .find_map(|key| {
            opt_trimmed_str(prom.get(key).and_then(Value::as_str))
                .or_else(|| opt_trimmed_str(receipt.get(key).and_then(Value::as_str)))
        })
        .map(str::to_string)
}

/// Computes the bounded detached-restart verification timeout (ms) from `canary_timeout_secs`,
/// enforcing floor `>= 180s` and ceiling `<= 600s`.
pub fn restart_verify_timeout_ms(canary_timeout_secs: u64) -> i64 {
    let secs = canary_timeout_secs.clamp(
        MIN_RESTART_VERIFY_TIMEOUT_SECS,
        MAX_RESTART_VERIFY_TIMEOUT_SECS,
    );
    i64::try_from(secs.saturating_mul(1_000)).unwrap_or(i64::MAX)
}

/// Pure fail-closed evaluation of an active [`PendingRestartPromotion`] against a
/// `serving_rev_cmd` probe outcome.
pub fn evaluate_pending_restart(
    pending: &PendingRestartPromotion,
    probe_result: Result<Option<&ServingRevProbe>, &str>,
    now_ms: i64,
    timeout_ms: i64,
) -> RestartVerifyDecision {
    let elapsed_ms = now_ms.saturating_sub(pending.requested_at_ms).max(0);
    let timed_out = elapsed_ms >= timeout_ms.max(0);
    match probe_result {
        Ok(Some(probe)) => {
            let cur_boot = probe.normalized_boot_id().map(str::to_string);
            let serving_rev = probe.effective_serving_rev();
            if probe.rolled_back {
                let detail = opt_trimmed_str(probe.rollback_reason.as_deref())
                    .unwrap_or("service reported LKG rollback");
                return RestartVerifyDecision::Rollback {
                    kind: RestartRollbackKind::ExplicitRollback,
                    reason: format!(
                        "detached restart rolled back for rev/{} (serving_rev={:?}): {detail}",
                        pending.target_rev, serving_rev
                    ),
                    serving_rev,
                    boot_id: cur_boot,
                };
            }

            let pre_boot = opt_trimmed_str(pending.pre_restart_boot_id.as_deref());
            let same_boot =
                matches!((pre_boot, cur_boot.as_deref()), (Some(pre), Some(cur)) if pre == cur);
            let missing_boot = pre_boot.is_some() && cur_boot.is_none();
            let boot_changed =
                matches!((pre_boot, cur_boot.as_deref()), (Some(pre), Some(cur)) if pre != cur);

            if !probe.ready || same_boot || missing_boot {
                let wait_reason = if same_boot {
                    "pre-restart process still active (boot_id unchanged)"
                } else if missing_boot {
                    "serving_rev_cmd omitted boot_id while pre_restart_boot_id is pinned"
                } else {
                    "restarted service not ready yet"
                };
                if timed_out {
                    return RestartVerifyDecision::Rollback {
                        kind: RestartRollbackKind::Timeout,
                        reason: format!(
                            "detached restart verification timed out after {elapsed_ms}ms for rev/{}: {wait_reason}",
                            pending.target_rev
                        ),
                        serving_rev,
                        boot_id: cur_boot,
                    };
                }
                return RestartVerifyDecision::StillPending {
                    elapsed_ms,
                    timeout_ms,
                    reason: wait_reason.to_string(),
                };
            }

            match serving_rev {
                Some(srev) if srev >= pending.target_rev => RestartVerifyDecision::Confirmed {
                    serving_rev: srev,
                    boot_id: cur_boot,
                },
                Some(srev) if boot_changed => RestartVerifyDecision::Rollback {
                    kind: RestartRollbackKind::ServingRevRegressed,
                    reason: format!(
                        "detached restart booted at rev/{srev} < target rev/{} (boot_id changed from {} to {})",
                        pending.target_rev,
                        pre_boot.unwrap_or("none"),
                        cur_boot.as_deref().unwrap_or("none"),
                    ),
                    serving_rev: Some(srev),
                    boot_id: cur_boot,
                },
                Some(srev) => {
                    if timed_out {
                        RestartVerifyDecision::Rollback {
                            kind: RestartRollbackKind::Timeout,
                            reason: format!(
                                "detached restart verification timed out after {elapsed_ms}ms: serving rev/{srev} < target rev/{}",
                                pending.target_rev
                            ),
                            serving_rev: Some(srev),
                            boot_id: cur_boot,
                        }
                    } else {
                        RestartVerifyDecision::StillPending {
                            elapsed_ms,
                            timeout_ms,
                            reason: format!(
                                "serving rev/{srev} < target rev/{} (awaiting restart without boot_id)",
                                pending.target_rev
                            ),
                        }
                    }
                }
                None => {
                    if timed_out {
                        RestartVerifyDecision::Rollback {
                            kind: RestartRollbackKind::Timeout,
                            reason: format!(
                                "detached restart verification timed out after {elapsed_ms}ms for rev/{}: serving_rev unstamped/null",
                                pending.target_rev
                            ),
                            serving_rev: None,
                            boot_id: cur_boot,
                        }
                    } else {
                        RestartVerifyDecision::StillPending {
                            elapsed_ms,
                            timeout_ms,
                            reason: "serving_rev unstamped/null; failing closed on confirmation"
                                .to_string(),
                        }
                    }
                }
            }
        }
        Ok(None) => {
            if timed_out {
                RestartVerifyDecision::Rollback {
                    kind: RestartRollbackKind::Timeout,
                    reason: format!(
                        "detached restart verification timed out after {elapsed_ms}ms for rev/{}: serving_rev_cmd unavailable",
                        pending.target_rev
                    ),
                    serving_rev: None,
                    boot_id: None,
                }
            } else {
                RestartVerifyDecision::StillPending {
                    elapsed_ms,
                    timeout_ms,
                    reason: "serving_rev_cmd unavailable".to_string(),
                }
            }
        }
        Err(err) => {
            if timed_out {
                RestartVerifyDecision::Rollback {
                    kind: RestartRollbackKind::Timeout,
                    reason: format!(
                        "detached restart verification timed out after {elapsed_ms}ms for rev/{}: probe error: {err}",
                        pending.target_rev
                    ),
                    serving_rev: None,
                    boot_id: None,
                }
            } else {
                RestartVerifyDecision::StillPending {
                    elapsed_ms,
                    timeout_ms,
                    reason: format!("transient serving_rev probe error: {err}"),
                }
            }
        }
    }
}

/// Evaluates whether a ready [`ServingRevProbe`] shows live serving-revision drift strictly
/// below `state.last_promoted_binary_rev` (never flagging docs/UI fast-path leads where
/// `serving_rev >= last_promoted_binary_rev`, and never clamping on `!ready` or unstamped `0`/`None`).
pub fn evaluate_serving_rev_drift(
    state: &PromoteTrainState,
    probe: &ServingRevProbe,
) -> Option<ServingRevDrift> {
    if !probe.ready {
        return None;
    }
    let serving_rev = probe.effective_serving_rev()?;
    if state.last_promoted_binary_rev == 0 || serving_rev >= state.last_promoted_binary_rev {
        return None;
    }
    Some(ServingRevDrift {
        serving_rev,
        previous_promoted_rev: state.last_promoted_rev,
        previous_promoted_binary_rev: state.last_promoted_binary_rev,
        clamped_promoted_rev: state.last_promoted_rev.min(serving_rev),
        boot_id: probe.normalized_boot_id().map(str::to_string),
    })
}

/// Evaluates whether a ready, non-rolled-back [`ServingRevProbe`] shows an external binary
/// promotion strictly ahead of `state.last_promoted_binary_rev`.
///
/// Fails closed on `!probe.ready`, `probe.rolled_back`, unstamped/zero `serving_rev`, and
/// preserves monotonic `last_promoted_rev` when a docs/UI fast-path leads the compiled binary.
pub fn evaluate_serving_rev_advance(
    state: &PromoteTrainState,
    probe: &ServingRevProbe,
) -> Option<ServingRevAdvance> {
    if !probe.ready || probe.rolled_back {
        return None;
    }
    let serving_rev = probe.effective_serving_rev()?;
    if serving_rev <= state.last_promoted_binary_rev {
        return None;
    }
    Some(ServingRevAdvance {
        serving_rev,
        previous_promoted_rev: state.last_promoted_rev,
        previous_promoted_binary_rev: state.last_promoted_binary_rev,
        next_promoted_rev: state.last_promoted_rev.max(serving_rev),
        boot_id: probe.normalized_boot_id().map(str::to_string),
    })
}

/// Computes the culprit revision floor to hold after a detached-restart rollback so
/// neither the failed tip nor any unpromoted commit in the rolled-back batch restarts in
/// a tight loop until a newer fix lands or an operator overrides.
pub fn rollback_culprit_cl(pending: &PendingRestartPromotion, effective_from_rev: u64) -> u64 {
    let first_batch_cl = pending
        .batch_cls
        .iter()
        .copied()
        .filter(|&cl| cl > effective_from_rev)
        .min()
        .unwrap_or(pending.target_rev);
    match pending.prior_blocked_culprit_cl {
        Some(prior) if prior > effective_from_rev => prior.min(first_batch_cl),
        _ => first_batch_cl,
    }
}

/// Deterministic Store message node ID deduplicating rollback alerts per `(batch_id, target_rev)`.
pub fn rollback_alert_node_id(batch_id: u64, target_rev: u64) -> String {
    format!("fw-alert-rollback-b{batch_id}-r{target_rev}")
}

/// Deterministic Store message node ID deduplicating drift alerts per `(serving_rev, prev_binary_rev)`.
pub fn drift_alert_node_id(serving_rev: u64, prev_binary_rev: u64) -> String {
    format!("fw-alert-drift-s{serving_rev}-p{prev_binary_rev}")
}

pub(crate) type PlannedAlertCommit = (Vec<Precondition>, Vec<CommitOp>);

/// Plans a deduplicated `role:lead` alert message commit in `imp::flywheel` using a deterministic
/// node ID guarded by `Precondition::NodeVersion { expected: 0 }`, returning `Ok(None)` when the
/// alert already exists.
pub(crate) fn plan_deduped_lead_alert(
    store: &dyn StoreBackend,
    actor: &str,
    alert_node_id: &str,
    alert_kind: &str,
    text: &str,
    metadata: Value,
    now_ms: i64,
) -> Result<Option<PlannedAlertCommit>, String> {
    if store
        .node_get(alert_node_id)?
        .is_some_and(|node| !node.deleted)
    {
        return Ok(None);
    }
    let tags = normalize_tags(["message", FLYWHEEL_CHANNEL_TAG, "flywheel:alert"])?;
    let body = json!({
        "body": text,
        "author": "flywheel",
        "channel": FLYWHEEL_CHANNEL,
        "to": [ALERT_TARGET_ROLE_LEAD],
        "alert_kind": alert_kind,
        "dedup_id": alert_node_id,
        "metadata": metadata,
        "created_at": now_ms,
    });
    let payload = json!({
        "message_id": alert_node_id,
        "node_id": alert_node_id,
        "author": "flywheel",
        "channel": FLYWHEEL_CHANNEL,
        "to": [ALERT_TARGET_ROLE_LEAD],
        "alert_kind": alert_kind,
        "body": text,
        "metadata": metadata,
    });
    let pre = vec![Precondition::NodeVersion {
        id: alert_node_id.to_string(),
        expected: 0,
    }];
    let ops = vec![
        CommitOp::PutNode {
            id: Some(alert_node_id.to_string()),
            tags,
            owner: actor.to_string(),
            body,
        },
        CommitOp::EmitEvent {
            kind: EVENT_KIND_MESSAGE.to_string(),
            actor: actor.to_string(),
            target: ALERT_TARGET_ROLE_LEAD.to_string(),
            payload,
        },
    ];
    Ok(Some((pre, ops)))
}

pub(crate) fn emit_deduped_lead_alert(
    store: &dyn StoreBackend,
    caller: &Caller,
    alert_node_id: &str,
    alert_kind: &str,
    text: &str,
    metadata: Value,
    now_ms: i64,
) -> Result<bool, String> {
    let Some((pre, ops)) = plan_deduped_lead_alert(
        store,
        &caller.principal,
        alert_node_id,
        alert_kind,
        text,
        metadata,
        now_ms,
    )?
    else {
        return Ok(false);
    };
    match store.commit_as(caller, &pre, &ops) {
        Ok(_) => Ok(true),
        Err(CommitError::PreconditionFailed(_)) => Ok(false),
        Err(err) => Err(err.to_string()),
    }
}

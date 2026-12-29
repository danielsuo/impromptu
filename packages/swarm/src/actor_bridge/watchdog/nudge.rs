//! Cooldown tracking and tail-seeking restart hydration for watchdog stall nudges.

use super::NudgeKind;
use crate::actors::strip_agent_prefix;
use impromptu_core::state::{StoreBackend, StoreBackendExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// Batch size for forward `events_since` reads during nudge cooldown hydration.
const NUDGE_HYDRATE_BATCH: usize = 1_000;
/// Initial backward step from `head_seq` when seeking the start of the cooldown window on restart.
const NUDGE_HYDRATE_STEP: u64 = 8_192;
/// Extra lookback buffer for minor skew between `swept_at_ms` and persisted `created_at`.
const NUDGE_HYDRATE_SKEW_MS: i64 = 60_000;

/// Tracks per-task stall-nudge cooldowns and per-agent `nudge.checkpoint` cooldowns.
///
/// Escalations (`nudge.escalate`) are gated only by the per-task cooldown so a sibling task's
/// checkpoint never suppresses a genuine escalation.
#[derive(Debug, Clone, Default)]
pub(super) struct NudgeCooldownTracker {
    last_nudges: HashMap<String, (NudgeKind, i64)>,
    last_agent_checkpoints: HashMap<String, i64>,
    hydrated_seq: u64,
}

impl NudgeCooldownTracker {
    pub(super) fn hydrate(&mut self, store: &dyn StoreBackend, now_ms: i64, cooldown_ms: i64) {
        let cutoff = now_ms.saturating_sub(cooldown_ms);
        self.last_agent_checkpoints.retain(|_, ts| *ts >= cutoff);
        let mut cursor = if self.hydrated_seq == 0 {
            seek_nudge_hydrate_start(store, cutoff, NUDGE_HYDRATE_STEP)
        } else {
            self.hydrated_seq
        };
        while let Ok(batch) = store.events_since(cursor, Some(NUDGE_HYDRATE_BATCH)) {
            let count = batch.len();
            let prev = cursor;
            for ev in batch {
                cursor = cursor.max(ev.seq);
                let kind = match ev.kind.as_str() {
                    "nudge.checkpoint" => NudgeKind::Checkpoint,
                    "nudge.escalate" => NudgeKind::Escalate,
                    _ => continue,
                };
                let ev_ts = ev
                    .payload
                    .get("swept_at_ms")
                    .and_then(Value::as_i64)
                    .unwrap_or(ev.created_at);
                if ev_ts < cutoff {
                    continue;
                }
                if let Some(nid) = ev.payload.get("node_id").and_then(Value::as_str) {
                    let prev_ts = self.last_nudges.get(nid).map_or(i64::MIN, |(_, t)| *t);
                    if ev_ts >= prev_ts {
                        self.last_nudges.insert(nid.to_string(), (kind, ev_ts));
                    }
                }
                if kind == NudgeKind::Checkpoint {
                    if let Some(owner) = ev.payload.get("owner").and_then(Value::as_str) {
                        self.record_agent_checkpoint(owner, ev_ts);
                    }
                }
            }
            self.hydrated_seq = self.hydrated_seq.max(cursor);
            if count < NUDGE_HYDRATE_BATCH || cursor == prev {
                break;
            }
        }
    }

    /// Drops expired per-task entries except those still `in_progress`, preserving
    /// oldest-nudged-first ordering across ticks so multi-task agents never starve.
    pub(super) fn retain_tasks(
        &mut self,
        now_ms: i64,
        cooldown_ms: i64,
        active_in_progress: &HashSet<&str>,
    ) {
        let cutoff = now_ms.saturating_sub(cooldown_ms);
        self.last_nudges
            .retain(|id, (_, ts)| *ts >= cutoff || active_in_progress.contains(id.as_str()));
    }

    pub(super) fn last_task_ts(&self, node_id: &str) -> i64 {
        self.last_nudges.get(node_id).map_or(i64::MIN, |(_, ts)| *ts)
    }

    pub(super) fn task_in_cooldown(&self, node_id: &str, now_ms: i64, cooldown_ms: i64) -> bool {
        self.last_nudges
            .get(node_id)
            .is_some_and(|(_, last_ts)| now_ms.saturating_sub(*last_ts) < cooldown_ms)
    }

    pub(super) fn agent_checkpoint_in_cooldown(
        &self,
        assignee: &str,
        now_ms: i64,
        cooldown_ms: i64,
    ) -> bool {
        let bare = strip_agent_prefix(assignee).trim();
        if bare.is_empty() {
            return false;
        }
        self.last_agent_checkpoints
            .get(bare)
            .is_some_and(|last_ts| now_ms.saturating_sub(*last_ts) < cooldown_ms)
    }

    pub(super) fn record(&mut self, node_id: &str, assignee: &str, kind: NudgeKind, now_ms: i64) {
        self.last_nudges.insert(node_id.to_string(), (kind, now_ms));
        if kind == NudgeKind::Checkpoint {
            self.record_agent_checkpoint(assignee, now_ms);
        }
    }

    fn record_agent_checkpoint(&mut self, assignee: &str, ts_ms: i64) {
        let bare = strip_agent_prefix(assignee).trim();
        if bare.is_empty() {
            return;
        }
        self.last_agent_checkpoints
            .entry(bare.to_string())
            .and_modify(|prev| *prev = (*prev).max(ts_ms))
            .or_insert(ts_ms);
    }
}

/// Seeks backward exponentially from `head_seq` to find a cursor at or before `cutoff_ms`
/// (minus [`NUDGE_HYDRATE_SKEW_MS`]), avoiding a full `seq=0` event-log scan on restart.
fn seek_nudge_hydrate_start(store: &dyn StoreBackend, cutoff_ms: i64, initial_step: u64) -> u64 {
    let Ok(head) = store.head_seq() else {
        return 0;
    };
    let mut step = initial_step.max(1);
    if head <= step {
        return 0;
    }
    let skew_cutoff = cutoff_ms.saturating_sub(NUDGE_HYDRATE_SKEW_MS);
    let mut cursor = head.saturating_sub(step);
    let mut prev_first_seq = None;
    while cursor > 0 {
        let Ok(batch) = store.events_since(cursor, Some(1)) else {
            return 0;
        };
        let Some(first) = batch.first() else {
            break;
        };
        if first.created_at < skew_cutoff || prev_first_seq == Some(first.seq) {
            break;
        }
        prev_first_seq = Some(first.seq);
        step = step.saturating_mul(2);
        cursor = cursor.saturating_sub(step);
    }
    cursor
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actor_bridge::watchdog::{CapacityWatchdogConfig, SwarmCapacityWatchdog};
    use crate::actors::{actor_upsert, ActorUpsertReq};
    use impromptu_core::state::{Caller, CommitOp};
    use impromptu_store::EphemeralStore;
    use serde_json::json;

    #[test]
    fn seek_nudge_hydrate_start_skips_old_prefix_and_walks_back_for_recent_burst() {
        let eph = EphemeralStore::memory();
        let store = eph.store();
        let caller = Caller::raw("agent:lead");
        for i in 0..30 {
            store.emit_event(&caller, "test.ping", "agent:lead", Some(json!({ "i": i }))).unwrap();
        }
        let head = store.head_seq().unwrap();
        assert_eq!(head, 30);
        let first_ts = store.events_since(0, Some(1)).unwrap()[0].created_at;
        let last_ts = store.events_since(29, Some(1)).unwrap()[0].created_at;

        // Small log (head <= step) always starts from 0.
        assert_eq!(seek_nudge_hydrate_start(store, last_ts + 1_000_000, 64), 0);
        // Cutoff well after all events stops on the very first backward step (30 - 4 = 26).
        assert_eq!(
            seek_nudge_hydrate_start(store, last_ts + NUDGE_HYDRATE_SKEW_MS + 10_000, 4),
            26
        );
        // Cutoff before all events (burst inside cooldown window) doubles back to 0.
        assert_eq!(seek_nudge_hydrate_start(store, first_ts, 4), 0);
    }

    #[test]
    fn tracker_hydrates_per_task_and_per_agent_checkpoint_and_ignores_pm_target() {
        let eph = EphemeralStore::memory();
        let store = eph.store();
        let caller = Caller::raw("agent:lead");
        let t0 = store.now_ms();
        store
            .emit_event(
                &caller,
                "nudge.checkpoint",
                "agent:pm-task-1",
                Some(json!({ "node_id": "t1", "owner": "agent:w1", "swept_at_ms": t0 })),
            )
            .unwrap();
        store
            .emit_event(
                &caller,
                "nudge.escalate",
                "agent:lead",
                Some(json!({ "node_id": "t2", "owner": "w2", "swept_at_ms": t0 })),
            )
            .unwrap();

        let mut tracker = NudgeCooldownTracker::default();
        let cooldown_ms = 900_000;
        tracker.hydrate(store, t0 + 100_000, cooldown_ms);
        assert!(tracker.task_in_cooldown("t1", t0 + 100_000, cooldown_ms));
        assert!(tracker.task_in_cooldown("t2", t0 + 100_000, cooldown_ms));
        assert!(tracker.agent_checkpoint_in_cooldown("w1", t0 + 100_000, cooldown_ms));
        // PM target and escalate-only owner must not be placed on checkpoint cooldown.
        assert!(!tracker.agent_checkpoint_in_cooldown("pm-task-1", t0 + 100_000, cooldown_ms));
        assert!(!tracker.agent_checkpoint_in_cooldown("w2", t0 + 100_000, cooldown_ms));

        // After cooldown expires, retain_tasks keeps active in_progress timestamps for fairness.
        let active: HashSet<&str> = ["t1"].into_iter().collect();
        tracker.retain_tasks(t0 + cooldown_ms + 30_000, cooldown_ms, &active);
        assert!(!tracker.task_in_cooldown("t1", t0 + cooldown_ms + 30_000, cooldown_ms));
        assert_eq!(tracker.last_task_ts("t1"), t0);
        assert_eq!(tracker.last_task_ts("t2"), i64::MIN);
    }

    #[test]
    fn watchdog_defaults_and_per_agent_checkpoint_throttle_rotate_without_blocking_escalate() {
        let def = CapacityWatchdogConfig::default();
        assert_eq!(def.stall_checkpoint_secs, 900);
        assert_eq!(def.stall_escalate_secs, 1_800);
        assert_eq!(def.nudge_cooldown_secs, 900);

        let eph = EphemeralStore::memory();
        let store = eph.store();
        let caller = Caller::new("pm");
        actor_upsert(
            store,
            &Caller::new("w1"),
            ActorUpsertReq { id: Some("w1".into()), ..Default::default() },
        )
        .unwrap();
        store
            .commit_as(
                &Caller::new("w1"),
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("t1".into()),
                        tags: vec!["task".into()],
                        owner: "agent:w1".into(),
                        body: json!({
                            "title": "First",
                            "status": "in_progress",
                            "dispatched_worker": "agent:w1",
                        }),
                    },
                    CommitOp::PutNode {
                        id: Some("t2".into()),
                        tags: vec!["task".into()],
                        owner: "agent:w1".into(),
                        body: json!({
                            "title": "Second",
                            "status": "in_progress",
                            "dispatched_worker": "agent:w1",
                        }),
                    },
                ],
            )
            .unwrap();
        let base_ms = store
            .node_get("t1")
            .unwrap()
            .unwrap()
            .updated_at
            .max(store.node_get("t2").unwrap().unwrap().updated_at);

        // Default config stays quiet at 10m (600s < 900s), avoiding mid-verifier spam.
        let mut def_wd =
            SwarmCapacityWatchdog::new(CapacityWatchdogConfig { enabled: true, ..def });
        assert!(def_wd.sweep(store, &caller, base_ms + 600_000).unwrap().nudges.is_empty());

        let cfg = CapacityWatchdogConfig {
            enabled: true,
            stall_checkpoint_secs: 900,
            stall_escalate_secs: 3_000,
            nudge_cooldown_secs: 900,
            escalation_target: "role:lead".into(),
            ..Default::default()
        };
        let mut wd = SwarmCapacityWatchdog::new(cfg.clone());

        // At +900s: only t1 receives a checkpoint; sibling t2 is throttled by per-agent cooldown.
        let r1 = wd.sweep(store, &caller, base_ms + 900_000).unwrap();
        assert_eq!(r1.nudges.len(), 1);
        assert_eq!(
            (r1.nudges[0].node_id.as_str(), r1.nudges[0].kind),
            ("t1", NudgeKind::Checkpoint)
        );

        // Repeated ticks inside cooldown (including after restart) emit 0 checkpoints.
        assert!(wd.sweep(store, &caller, base_ms + 1_200_000).unwrap().nudges.is_empty());
        let mut restarted = SwarmCapacityWatchdog::new(cfg);
        assert!(restarted.sweep(store, &caller, base_ms + 1_500_000).unwrap().nudges.is_empty());

        // At +1830s (cooldown + 30s jitter): oldest-nudged-first rotates to t2, not t1.
        let r2 = wd.sweep(store, &caller, base_ms + 1_830_000).unwrap();
        assert_eq!(r2.nudges.len(), 1);
        assert_eq!(
            (r2.nudges[0].node_id.as_str(), r2.nudges[0].kind),
            ("t2", NudgeKind::Checkpoint)
        );

        // At +2760s: rotates back to t1 for a fresh checkpoint while still below escalate.
        let r3 = wd.sweep(store, &caller, base_ms + 2_760_000).unwrap();
        assert_eq!(r3.nudges.len(), 1);
        assert_eq!(
            (r3.nudges[0].node_id.as_str(), r3.nudges[0].kind),
            ("t1", NudgeKind::Checkpoint)
        );

        // At +3000s: w1 is STILL inside checkpoint cooldown from t1 (+2760s), yet t2 (last nudged
        // at +1830s, past per-task cooldown) escalates immediately without being blocked.
        let r4 = wd.sweep(store, &caller, base_ms + 3_000_000).unwrap();
        assert_eq!(r4.nudges.len(), 1);
        assert_eq!(
            (r4.nudges[0].node_id.as_str(), r4.nudges[0].kind),
            ("t2", NudgeKind::Escalate)
        );
    }
}

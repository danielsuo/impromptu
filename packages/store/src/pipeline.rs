//! Domain-free, composable commit-pipeline and read-authorization traits.
//!
//! Every trait input and output uses `Serialize + Deserialize` types alongside
//! [`impromptu_core::StateFn`] or a synchronous [`StoreReadFn`] callback (never
//! `&Store` or `&dyn StoreBackend`), so hosts can bridge implementations across
//! separate `split_store_sqlite` crate builds while keeping `packages/store`
//! strictly `default = []` and domain-free.

use crate::backend::{is_actor_principal, StoreEvent, StoreEventKind};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, RwLock};

pub use impromptu_core::state::{
    compose_read_authorizers, CommitNormalizeContext, CommitNormalizer, CommitValidateContext,
    CommitValidator, PipelineFut, ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle,
    StoreReadFn,
};

fn register_named<T: ?Sized>(
    lock: &RwLock<Arc<Vec<Arc<T>>>>,
    kind: &str,
    item: Arc<T>,
    name_of: impl Fn(&T) -> &str,
) -> Result<(), String> {
    let name = name_of(&item).trim();
    if name.is_empty() {
        return Err(format!("{kind} name must be non-empty"));
    }
    let mut guard = lock.write().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.iter().find(|cur| name_of(cur).trim() == name) {
        if std::ptr::addr_eq(Arc::as_ptr(existing), Arc::as_ptr(&item)) {
            return Ok(());
        }
        return Err(format!("{kind} '{name}' is already registered"));
    }
    let mut next = (**guard).clone();
    next.push(item);
    *guard = Arc::new(next);
    Ok(())
}

type SharedList<T> = Arc<RwLock<Arc<Vec<Arc<T>>>>>;

/// Lock-free-across-await handle storing registered [`CommitNormalizer`]s.
pub(crate) struct CommitNormalizerHandle(SharedList<dyn CommitNormalizer>);

impl Default for CommitNormalizerHandle {
    fn default() -> Self {
        Self(Arc::new(RwLock::new(Arc::new(Vec::new()))))
    }
}

impl Clone for CommitNormalizerHandle {
    /// Independent snapshot clone so future registrations never alias another store.
    fn clone(&self) -> Self {
        Self(Arc::new(RwLock::new(self.snapshot())))
    }
}

impl CommitNormalizerHandle {
    pub(crate) fn snapshot(&self) -> Arc<Vec<Arc<dyn CommitNormalizer>>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn register(&self, normalizer: Arc<dyn CommitNormalizer>) -> Result<(), String> {
        register_named(&self.0, "commit normalizer", normalizer, CommitNormalizer::name)
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        let clean = name.trim();
        self.snapshot().iter().any(|n| n.name().trim() == clean)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.snapshot().iter().map(|n| n.name().trim().to_string()).collect()
    }

    pub(crate) fn replace_from(&self, other: &Self) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = other.snapshot();
    }
}

/// Lock-free-across-await handle storing registered [`CommitValidator`]s,
/// shared between `ProtectedWrites` and `StoreHooks` (mirroring `GraphSchemaHandle`).
pub(crate) struct CommitValidatorHandle(SharedList<dyn CommitValidator>);

impl Default for CommitValidatorHandle {
    fn default() -> Self {
        Self(Arc::new(RwLock::new(Arc::new(Vec::new()))))
    }
}

impl Clone for CommitValidatorHandle {
    /// Independent snapshot clone so mutating a cloned `ProtectedWrites` never aliases another store.
    fn clone(&self) -> Self {
        Self(Arc::new(RwLock::new(self.snapshot())))
    }
}

impl CommitValidatorHandle {
    pub(crate) fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    pub(crate) fn snapshot(&self) -> Arc<Vec<Arc<dyn CommitValidator>>> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn register(&self, validator: Arc<dyn CommitValidator>) -> Result<(), String> {
        register_named(&self.0, "commit validator", validator, CommitValidator::name)
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        let clean = name.trim();
        self.snapshot().iter().any(|v| v.name().trim() == clean)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.snapshot().iter().map(|v| v.name().trim().to_string()).collect()
    }
}

impl fmt::Debug for CommitValidatorHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CommitValidatorHandle")
            .field(&self.names())
            .finish()
    }
}

impl PartialEq for CommitValidatorHandle {
    fn eq(&self, other: &Self) -> bool {
        let (a, b) = (self.snapshot(), other.snapshot());
        Arc::ptr_eq(&a, &b)
            || (a.len() == b.len()
                && a.iter().zip(b.iter()).all(|(x, y)| {
                    std::ptr::addr_eq(Arc::as_ptr(x), Arc::as_ptr(y)) && x.name() == y.name()
                }))
    }
}

impl Eq for CommitValidatorHandle {}

const MAX_OBSERVED_PRINCIPALS: usize = 4_096;

#[derive(Debug, Clone, PartialEq, Eq)]
struct ObservedPrincipal {
    version: u64,
    /// `None` after deletion or an uncached/malformed/conflicting event so the next event fails closed.
    auth: Option<BTreeSet<String>>,
    /// Monotonic version watermark of the latest event that invalidated (or seeded) this entry.
    /// Any event with `version <= last_change_version` fails closed and returns `true`, keeping
    /// duplicate deliveries of an invalidating event idempotent and rejecting stale replays.
    last_change_version: u64,
    /// Sequence number of the latest accepted event at `version`.
    last_seq: u64,
}

struct PrincipalEventSnapshot {
    version: u64,
    auth: BTreeSet<String>,
    delta_touches_auth: bool,
}

fn parse_strict_tag_array(val: Option<&Value>) -> Option<Vec<&str>> {
    val?.as_array()?.iter().map(Value::as_str).collect()
}

fn normalized_auth_tag(raw: &str, is_auth_tag: &dyn Fn(&str) -> bool) -> Option<String> {
    let clean = raw.trim();
    if clean.is_empty() {
        return None;
    }
    let lc = clean.to_ascii_lowercase();
    is_auth_tag(&lc).then_some(lc)
}

fn parse_principal_event_snapshot(
    event: &StoreEvent,
    is_auth_tag: &dyn Fn(&str) -> bool,
) -> Option<PrincipalEventSnapshot> {
    let is_delta = if event.kind == StoreEventKind::NodePut.as_str() {
        false
    } else if event.kind == StoreEventKind::NodeTagsAdded.as_str()
        || event.kind == StoreEventKind::NodeTagsRemoved.as_str()
    {
        true
    } else {
        return None;
    };
    let version = event
        .payload
        .get("version")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)?;
    let tags = parse_strict_tag_array(event.payload.get("tags"))?;
    let delta_touches_auth = if is_delta {
        let delta = parse_strict_tag_array(event.payload.get("delta"))?;
        delta
            .into_iter()
            .any(|t| normalized_auth_tag(t, is_auth_tag).is_some())
    } else {
        false
    };
    let auth = tags
        .into_iter()
        .filter_map(|t| normalized_auth_tag(t, is_auth_tag))
        .collect();
    Some(PrincipalEventSnapshot {
        version,
        auth,
        delta_touches_auth,
    })
}

fn insert_observed_principal(
    map: &mut BTreeMap<String, ObservedPrincipal>,
    key: &str,
    entry: ObservedPrincipal,
) {
    if map.len() >= MAX_OBSERVED_PRINCIPALS && !map.contains_key(key) {
        map.pop_first();
    }
    map.insert(key.to_string(), entry);
}

fn apply_principal_node_event(
    map: &mut BTreeMap<String, ObservedPrincipal>,
    obs_key: &str,
    seq: u64,
    raw_version: u64,
    snapshot: Option<&PrincipalEventSnapshot>,
) -> bool {
    let prev = map.get(obs_key);
    let Some(snap) = snapshot else {
        let max_ver = prev.map_or(0, |p| p.version).max(raw_version);
        let max_seq = prev.map_or(0, |p| p.last_seq).max(seq);
        insert_observed_principal(
            map,
            obs_key,
            ObservedPrincipal {
                version: max_ver,
                auth: None,
                last_change_version: max_ver,
                last_seq: max_seq,
            },
        );
        return true;
    };

    let Some(p) = prev else {
        insert_observed_principal(
            map,
            obs_key,
            ObservedPrincipal {
                version: snap.version,
                auth: Some(snap.auth.clone()),
                last_change_version: snap.version,
                last_seq: seq,
            },
        );
        return true;
    };

    let same_auth = p.auth.as_ref() == Some(&snap.auth);
    let prev_ver = p.version;
    let prev_lcv = p.last_change_version;
    let prev_seq = p.last_seq;

    if snap.version > prev_ver {
        let seq_regressed = prev_seq > 0 && seq < prev_seq;
        if same_auth && !snap.delta_touches_auth && !seq_regressed {
            insert_observed_principal(
                map,
                obs_key,
                ObservedPrincipal {
                    version: snap.version,
                    auth: Some(snap.auth.clone()),
                    last_change_version: prev_lcv,
                    last_seq: prev_seq.max(seq),
                },
            );
            return false;
        }
        insert_observed_principal(
            map,
            obs_key,
            ObservedPrincipal {
                version: snap.version,
                auth: (!seq_regressed).then(|| snap.auth.clone()),
                last_change_version: snap.version,
                last_seq: prev_seq.max(seq),
            },
        );
        true
    } else if snap.version == prev_ver {
        let same_or_unseen_seq = prev_seq == seq || prev_seq == 0;
        if snap.version > prev_lcv && same_auth && !snap.delta_touches_auth && same_or_unseen_seq {
            if prev_seq == 0 && seq > 0 {
                if let Some(entry) = map.get_mut(obs_key) {
                    entry.last_seq = seq;
                }
            }
            return false;
        }
        let auth = (same_auth && same_or_unseen_seq).then(|| snap.auth.clone());
        insert_observed_principal(
            map,
            obs_key,
            ObservedPrincipal {
                version: prev_ver,
                auth,
                last_change_version: prev_ver,
                last_seq: prev_seq.max(seq),
            },
        );
        true
    } else {
        // Older version: never downgrade the observed watermark or overwrite newer auth tags.
        if snap.version > prev_lcv
            && same_auth
            && !snap.delta_touches_auth
            && seq > 0
            && seq < prev_seq
        {
            return false;
        }
        if (!same_auth && snap.version > prev_lcv) || (prev_seq > 0 && seq > prev_seq) {
            insert_observed_principal(
                map,
                obs_key,
                ObservedPrincipal {
                    version: prev_ver,
                    auth: None,
                    last_change_version: prev_ver,
                    last_seq: prev_seq.max(seq),
                },
            );
        }
        true
    }
}

/// Bounded, domain-free tracker of observed principal-node authorization tag sets used by
/// [`ReadAuthorizer::on_event`] to suppress unchanged-tag heartbeat invalidations while failing
/// closed on first observation, duplicates of invalidating versions, deletions, wildcards,
/// malformed payloads, multi-principal events, stale versions, and sequence regressions.
#[derive(Debug, Default)]
pub(crate) struct PrincipalAuthTagTracker {
    observed: Mutex<BTreeMap<String, ObservedPrincipal>>,
}

impl PrincipalAuthTagTracker {
    /// Collects deduplicated, ASCII-lowercased `human:*`/`agent:*` principal IDs referenced by a
    /// `node.*` event across `target`, `payload.id`, and `payload.node_id`.
    pub(crate) fn collect_principals(event: &StoreEvent) -> Vec<String> {
        if !event.kind.starts_with("node.") {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut note = |raw: &str| {
            let clean = raw.trim();
            let bare = clean.strip_prefix("node:").unwrap_or(clean).trim();
            if is_actor_principal(bare) {
                let lc = bare.to_ascii_lowercase();
                if !out.contains(&lc) {
                    out.push(lc);
                }
            }
        };
        note(&event.target);
        for key in ["id", "node_id"] {
            if let Some(id) = event.payload.get(key).and_then(Value::as_str) {
                note(id);
            }
        }
        out
    }

    /// Applies `event` for `principals` (from [`Self::collect_principals`]), returning `true` when
    /// authorization state may have changed. Pass `is_auth_tag = None` when the active policy is
    /// uncached so the event fails closed without recording a tag snapshot.
    pub(crate) fn observe_principals(
        &self,
        event: &StoreEvent,
        principals: &[String],
        is_auth_tag: Option<&dyn Fn(&str) -> bool>,
    ) -> bool {
        if principals.is_empty() {
            return false;
        }
        let snapshot = match (principals.len(), is_auth_tag) {
            (1, Some(pred)) => parse_principal_event_snapshot(event, pred),
            _ => None,
        };
        let raw_version = event
            .payload
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mut guard = self.observed.lock().unwrap_or_else(|e| e.into_inner());
        let mut changed = false;
        for p in principals {
            if p.contains('*') {
                guard.clear();
                return true;
            }
            changed |=
                apply_principal_node_event(&mut guard, p, event.seq, raw_version, snapshot.as_ref());
        }
        changed
    }

    pub(crate) fn clear(&self) {
        self.observed.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn principal_auth_tag_tracker_stays_bounded_at_4096() {
        let tracker = PrincipalAuthTagTracker::default();
        let pred = |t: &str| t == "auth:flag";
        for i in 0..4_200u64 {
            let id = format!("agent:p-{i:04}");
            let ev = StoreEvent {
                seq: i + 1,
                created_at: 0,
                kind: StoreEventKind::NodePut.as_str().to_string(),
                actor: id.clone(),
                target: format!("node:{id}"),
                payload: serde_json::json!({ "id": id, "tags": ["agent"], "version": 1 }),
                client_op_id: None,
            };
            let principals = PrincipalAuthTagTracker::collect_principals(&ev);
            assert!(tracker.observe_principals(&ev, &principals, Some(&pred)));
        }
        assert_eq!(tracker.observed.lock().unwrap().len(), MAX_OBSERVED_PRINCIPALS);
        tracker.clear();
        assert!(tracker.observed.lock().unwrap().is_empty());
    }
}

//! Unbound health finding triage (`POST /api/flywheel/health/findings`, `flywheel/health_findings`).
//!
//! Deterministically materializes a `flywheel_binding:<hash>` from one or more active
//! `flywheel_health_snapshot:<suite_id>` violations and atomically applies the requested human
//! triage transition (`accept | defer | reject`) with CAS concurrency control and [`ProofReceipt`].

use std::collections::BTreeSet;

use impromptu_core::state::{epoch_now_ms, Caller, CommitOp, Precondition, StoreBackend, StoreBackendExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{FlywheelConfig, HealthGateMode};
use crate::control::{DoorClass, ProofReceipt};
use crate::health::{
    ActiveViolationState, FLYWHEEL_HEALTH_SNAPSHOT_PREFIX, FLYWHEEL_HEALTH_SNAPSHOT_TAG,
    FlywheelHealthSnapshot, HealthSeverity, HealthViolation,
};
use crate::triage::{
    EVENT_TRACE_FLYWHEEL_TRIAGE, EscalationOutcome, ExecutionPhase, FlywheelBinding,
    FlywheelDecisionEvidence, FlywheelDecisionOption, FlywheelDecisionSpec, LeadFirstSlaSpec,
    SourceItem, SourceItemKind, TriageAction, TriageAuditEntry, TriageRpcError, TriageState,
    binding_decision_key, binding_node_id, cancel_open_flywheel_decisions_for_target,
    cancel_open_flywheel_decisions_for_target_except, effective_triage_status,
    flywheel_decision_node_id, is_health_triage_binding, load_all_bindings, load_binding_node,
    plan_cancel_open_flywheel_decisions_for_target_except, route_with_lead_first_sla,
    sanitize_https_url, serialize_triage_binding, verify_human_triage_caller,
};

pub const METHOD_FLYWHEEL_HEALTH_FINDINGS: &str = "flywheel/health_findings";
const MAX_FINDING_FINGERPRINTS: usize = 256;
const MAX_FINDING_FILE_SCOPES: usize = 32;
const MAX_FINDINGS_IN_BODY: usize = 32;

/// Request payload for `POST /api/flywheel/health/findings` (`specs/flywheel.md` §3.1).
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct HealthFindingsTriageReq {
    pub suite_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_id: Option<String>,
    pub fingerprints: Vec<String>,
    pub action: TriageAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_op_id: Option<String>,
    /// Optional authenticated human caller override (honored only for trusted store-host callers).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_path: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub http_envelope: bool,
}

/// Outcome of [`handle_health_findings_triage`].
#[derive(Clone, Debug)]
pub struct HealthFindingsTriageOutcome {
    pub binding: FlywheelBinding,
    pub created: bool,
    pub changed: bool,
    pub snapshot_id: String,
    pub snapshot_version: u64,
    pub receipt: ProofReceipt,
}

impl HealthFindingsTriageOutcome {
    pub fn into_json(self, config: &FlywheelConfig) -> Value {
        let now_ms = epoch_now_ms();
        let item = serialize_triage_binding(&self.binding, config, now_ms);
        json!({
            "ok": true,
            "created": self.created,
            "changed": self.changed,
            "binding_id": self.binding.binding_id,
            "snapshot_id": self.snapshot_id,
            "snapshot_version": self.snapshot_version,
            "binding": self.binding,
            "item": item,
            "receipt": self.receipt,
        })
    }
}

fn severity_rank(s: HealthSeverity) -> (u8, i64) {
    match s {
        HealthSeverity::Error => (3, 1),
        HealthSeverity::Warning => (2, 2),
        HealthSeverity::Info => (1, 3),
    }
}

fn hex_prefix(bytes: &[u8], byte_len: usize) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(byte_len * 2);
    for b in bytes.iter().take(byte_len) {
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn resolve_human_actor(
    caller: &Caller,
    is_store_host: bool,
    actor_override: Option<&str>,
) -> Result<String, TriageRpcError> {
    verify_human_triage_caller(caller, is_store_host, actor_override)
}

fn validate_executor(
    config: &FlywheelConfig,
    raw: Option<&str>,
) -> Result<(Option<String>, bool), TriageRpcError> {
    let Some(requested) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, false));
    };
    if let Some(found) = config
        .executors
        .iter()
        .find(|e| e.enabled && e.id.eq_ignore_ascii_case(requested))
    {
        let is_ext = found.effective_kind().eq_ignore_ascii_case("external");
        return Ok((Some(found.id.clone()), is_ext));
    }
    if config.executors.is_empty() && requested.eq_ignore_ascii_case("impromptu") {
        return Ok((Some("impromptu".to_string()), false));
    }
    Err(TriageRpcError::InvalidParams(format!(
        "unknown or disabled executor '{requested}'"
    )))
}

fn deterministic_findings_hash(suite_id: &str, gate_id: &str, fps: &[String]) -> String {
    let mut h = Sha256::new();
    h.update(b"flywheel_health_findings:v1\0");
    h.update(suite_id.as_bytes());
    h.update(b"\0");
    h.update(gate_id.as_bytes());
    for fp in fps {
        h.update(b"\0");
        h.update(fp.as_bytes());
    }
    hex_prefix(&h.finalize(), 8)
}

fn build_findings_source_item(
    config: &FlywheelConfig,
    snap: &FlywheelHealthSnapshot,
    snapshot_id: &str,
    gate_id: &str,
    matched: &[&ActiveViolationState],
    sorted_fps: &[String],
    now_ms: i64,
) -> SourceItem {
    let first = matched[0];
    let count = matched.len();
    let max_occ = matched.iter().map(|v| v.occurrence.max(1)).max().unwrap_or(1);
    let max_sev = matched
        .iter()
        .map(|v| v.severity)
        .max_by_key(|s| severity_rank(*s).0)
        .unwrap_or(HealthSeverity::Warning);
    let default_priority = severity_rank(max_sev).1;
    let det_hash = deterministic_findings_hash(&snap.suite_id, gate_id, sorted_fps);
    let source_name = format!("health:{}", snap.suite_id);
    let source_item_id = format!("{}:finding:{det_hash}:occ-{max_occ}", snap.suite_id);
    let dedup_key = format!("health:{}:finding:{det_hash}", snap.suite_id);

    let mut unique_paths = BTreeSet::new();
    for v in matched {
        let p = v.path.trim();
        if !p.is_empty() {
            unique_paths.insert(p.to_string());
        }
    }
    let file_scopes: Vec<String> = unique_paths
        .iter()
        .take(MAX_FINDING_FILE_SCOPES)
        .cloned()
        .collect();

    let rule_label = if gate_id.is_empty() { "finding" } else { gate_id };
    let title = if count == 1 {
        let friendly_path = crate::triage_context::humanize_store_path_label(&first.path);
        let loc = match (friendly_path.is_empty(), first.line) {
            (false, Some(l)) => format!(" ({friendly_path}:{l})"),
            (false, None) => format!(" ({friendly_path})"),
            (true, _) => String::new(),
        };
        format!(
            "[health:{}/{rule_label}] {}{loc}",
            snap.suite_id,
            first.summary.trim()
        )
    } else {
        crate::triage_context::format_grouped_health_title(
            &snap.suite_id,
            rule_label,
            count,
            &unique_paths,
            &first.summary,
        )
    };

    let mut bullets = Vec::new();
    for v in matched.iter().take(MAX_FINDINGS_IN_BODY) {
        let loc = match (v.path.trim().is_empty(), v.line) {
            (false, Some(l)) => format!(" `{}:{l}` —", v.path.trim()),
            (false, None) => format!(" `{}` —", v.path.trim()),
            (true, _) => String::new(),
        };
        bullets.push(format!("-{loc} {} (`{}`)", v.summary.trim(), v.fingerprint));
        let detail = v.detail.trim();
        if !detail.is_empty() {
            bullets.push(format!("  Detail: {detail}"));
        }
    }
    let body = format!(
        "Suite: `{}` ({})\nGate: `{rule_label}`\nSeverity: `{}`\nFindings: `{count}` (occurrence #{max_occ})\n\n{}",
        snap.suite_id,
        snap.kind.as_str(),
        max_sev.as_str(),
        bullets.join("\n"),
    );

    let mut rev_h = Sha256::new();
    rev_h.update(b"health_findings_rev:v1\0");
    rev_h.update(source_item_id.as_bytes());
    rev_h.update(b"\0");
    rev_h.update(title.as_bytes());
    rev_h.update(b"\0");
    rev_h.update(body.as_bytes());
    let rev_fp = format!("sha256:{}", hex_prefix(&rev_h.finalize(), 12));

    let mut item = SourceItem {
        source_name: source_name.clone(),
        source_item_id,
        dedup_key,
        item_kind: SourceItemKind::Custom("health_finding".to_string()),
        author: source_name,
        trusted_author: true,
        title,
        body,
        url: None,
        labels: vec![
            "health".to_string(),
            format!("suite:{}", snap.suite_id),
            format!("gate:{rule_label}"),
            format!("severity:{}", max_sev.as_str()),
        ],
        file_scopes,
        revision_fingerprint: rev_fp,
        head_sha: snap.last_revision.clone(),
        snapshot_id: Some(snapshot_id.to_string()),
        priority: default_priority,
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        metadata: json!({
            "health_suite_id": snap.suite_id,
            "health_kind": snap.kind.as_str(),
            "gate_id": rule_label,
            "rule_id": rule_label,
            "finding_count": count,
            "fingerprint": first.fingerprint,
            "fingerprints": sorted_fps,
            "occurrence": max_occ,
            "severity": max_sev.as_str(),
            "path": first.path,
            "detail": (count == 1 && !first.detail.trim().is_empty()).then(|| first.detail.trim()),
            "line": first.line,
            "materialized_from_findings": true,
        }),
    };
    let suite_cfg = config
        .health
        .suites
        .iter()
        .find(|s| s.id == snap.suite_id);
    let owned_violations: Vec<HealthViolation> = matched
        .iter()
        .map(|v| HealthViolation {
            fingerprint: v.fingerprint.clone(),
            gate_id: v.gate_id.clone(),
            severity: v.severity,
            summary: v.summary.clone(),
            path: v.path.clone(),
            line: v.line,
            detail: v.detail.clone(),
        })
        .collect();
    let violation_refs: Vec<&HealthViolation> = owned_violations.iter().collect();
    crate::triage_context::attach_source_item_context(
        &mut item,
        suite_cfg,
        Some(&violation_refs),
    );
    item
}

fn is_live_nonterminal_binding(b: &FlywheelBinding) -> bool {
    if b.metadata.get("health_resolved") == Some(&Value::Bool(true)) {
        return false;
    }
    if b.execution_phase.is_terminal() {
        return false;
    }
    !matches!(b.triage_state, TriageState::Rejected { .. })
}

fn binding_covers_exact_fps(
    snap: &FlywheelHealthSnapshot,
    b: &FlywheelBinding,
    req_fps: &BTreeSet<&str>,
) -> bool {
    let open_fps: BTreeSet<&str> = snap
        .open_violations
        .iter()
        .map(|v| v.fingerprint.as_str())
        .collect();
    let mut covered: BTreeSet<&str> = snap
        .open_violations
        .iter()
        .filter(|v| v.binding_id.as_deref().map(str::trim) == Some(b.binding_id.as_str()))
        .map(|v| v.fingerprint.as_str())
        .collect();
    if let Some(arr) = b.metadata.get("fingerprints").and_then(Value::as_array) {
        for fp in arr.iter().filter_map(Value::as_str) {
            if open_fps.contains(fp) {
                covered.insert(fp);
            }
        }
    }
    covered == *req_fps
}

/// Atomically materializes (or loads existing) `flywheel_binding:<hash>` for the requested active
/// suite violation fingerprints and applies `accept | defer | reject`.
pub fn handle_health_findings_triage(
    store: &dyn StoreBackend,
    caller: &Caller,
    is_store_host: bool,
    config: &FlywheelConfig,
    req: &HealthFindingsTriageReq,
) -> Result<HealthFindingsTriageOutcome, TriageRpcError> {
    let actor = resolve_human_actor(caller, is_store_host, req.caller_principal.as_deref())?;
    let suite_id = req.suite_id.trim();
    if suite_id.is_empty() {
        return Err(TriageRpcError::InvalidParams(
            "suite_id must be non-empty".to_string(),
        ));
    }
    if !matches!(
        req.action,
        TriageAction::Accept | TriageAction::Defer | TriageAction::Reject
    ) {
        return Err(TriageRpcError::InvalidParams(
            "health findings action must be 'accept', 'defer', or 'reject'".to_string(),
        ));
    }
    let validated_priority = match req.priority {
        Some(_) if req.action != TriageAction::Accept => {
            return Err(TriageRpcError::InvalidParams(
                "priority is only valid when action is 'accept'".to_string(),
            ));
        }
        Some(p) if !(0..=4).contains(&p) => {
            return Err(TriageRpcError::InvalidParams(format!(
                "invalid priority {p}: must be an integer in 0..=4"
            )));
        }
        other => other,
    };
    let now_ms = epoch_now_ms();
    if let Some(until) = req.until_ms {
        if req.action != TriageAction::Defer {
            return Err(TriageRpcError::InvalidParams(
                "until_ms is only valid when action is 'defer'".to_string(),
            ));
        }
        if until <= now_ms {
            return Err(TriageRpcError::InvalidParams(
                "until_ms must be in the future".to_string(),
            ));
        }
    }
    let (requested_exec, exec_is_external) = if req.action == TriageAction::Accept {
        validate_executor(config, req.executor.as_deref())?
    } else if req.executor.as_deref().is_some_and(|s| !s.trim().is_empty()) {
        return Err(TriageRpcError::InvalidParams(
            "executor is only valid when action is 'accept'".to_string(),
        ));
    } else {
        (None, false)
    };

    let mut fp_set = BTreeSet::new();
    for raw_fp in &req.fingerprints {
        let trimmed = raw_fp.trim();
        if !trimmed.is_empty() {
            fp_set.insert(trimmed.to_string());
        }
    }
    if fp_set.is_empty() {
        return Err(TriageRpcError::InvalidParams(
            "fingerprints must contain at least one non-empty violation fingerprint".to_string(),
        ));
    }
    if fp_set.len() > MAX_FINDING_FINGERPRINTS {
        return Err(TriageRpcError::InvalidParams(format!(
            "fingerprints exceeds maximum batch size ({MAX_FINDING_FINGERPRINTS})"
        )));
    }
    let sorted_fps: Vec<String> = fp_set.iter().cloned().collect();

    let snapshot_id = format!("{FLYWHEEL_HEALTH_SNAPSHOT_PREFIX}{suite_id}");
    let snap_node = store
        .node_get(&snapshot_id)
        .map_err(TriageRpcError::Internal)?
        .filter(|n| !n.deleted && n.tags.iter().any(|t| t == FLYWHEEL_HEALTH_SNAPSHOT_TAG))
        .ok_or_else(|| {
            TriageRpcError::NotFound(format!("health snapshot '{snapshot_id}' not found"))
        })?;
    if let Some(expected_ver) = req.expected_version {
        if snap_node.version != expected_ver {
            return Err(TriageRpcError::Conflict(format!(
                "stale expected_version for '{snapshot_id}': expected {expected_ver}, current {}",
                snap_node.version
            )));
        }
    }
    let mut snap: FlywheelHealthSnapshot = serde_json::from_value(snap_node.body.clone())
        .map_err(|e| TriageRpcError::Internal(format!("decode '{snapshot_id}': {e}")))?;

    let req_gate = req.gate_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let mut matched_indices = Vec::with_capacity(sorted_fps.len());
    for fp in &sorted_fps {
        let idx = snap
            .open_violations
            .iter()
            .position(|v| {
                v.fingerprint == *fp
                    && req_gate.is_none_or(|g| v.gate_id.eq_ignore_ascii_case(g))
            })
            .ok_or_else(|| {
                TriageRpcError::NotFound(format!(
                    "open violation fingerprint '{fp}' not found in '{snapshot_id}'"
                ))
            })?;
        matched_indices.push(idx);
    }

    let canonical_gate = {
        let gates: BTreeSet<&str> = matched_indices
            .iter()
            .map(|&i| snap.open_violations[i].gate_id.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if gates.len() == 1 {
            (*gates.iter().next().unwrap_or(&"")).to_string()
        } else if gates.is_empty() {
            req_gate.map(str::to_ascii_lowercase).unwrap_or_default()
        } else {
            String::new()
        }
    };

    // Guard overlapping / strict-subset mutations against existing live non-terminal bindings,
    // and reuse an existing binding only when all requested violations share it exclusively.
    let req_fp_set: BTreeSet<&str> = sorted_fps.iter().map(String::as_str).collect();
    let distinct_bids: BTreeSet<&str> = matched_indices
        .iter()
        .filter_map(|&i| snap.open_violations[i].binding_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let all_share_single_bid = distinct_bids.len() == 1
        && matched_indices.iter().all(|&i| {
            snap.open_violations[i]
                .binding_id
                .as_deref()
                .map(str::trim)
                == distinct_bids.iter().next().copied()
        });
    let mut shared_existing: Option<(impromptu_core::state::Node, FlywheelBinding)> = None;
    for bid in &distinct_bids {
        let Some((bnode, b)) = load_binding_node(store, bid).map_err(TriageRpcError::Internal)?
        else {
            continue;
        };
        let exact_cover = all_share_single_bid && binding_covers_exact_fps(&snap, &b, &req_fp_set);
        if exact_cover {
            shared_existing = Some((bnode, b));
        } else if is_live_nonterminal_binding(&b) {
            return Err(TriageRpcError::Conflict(format!(
                "requested fingerprints partially overlap live binding '{}' (state '{}'); triage '{}' directly or pass its exact fingerprint set",
                b.binding_id,
                b.triage_state.status_str(),
                b.binding_id
            )));
        }
    }

    let matched_refs: Vec<&ActiveViolationState> = matched_indices
        .iter()
        .map(|&i| &snap.open_violations[i])
        .collect();
    let item = build_findings_source_item(
        config,
        &snap,
        &snapshot_id,
        &canonical_gate,
        &matched_refs,
        &sorted_fps,
        now_ms,
    );
    let deterministic_bid = binding_node_id(&item.source_name, &item.source_item_id);
    let existing = match shared_existing {
        Some(pair) if !crate::triage::is_dedup_tombstone(&pair.1) => Some(pair),
        _ => match load_binding_node(store, &deterministic_bid)
            .map_err(TriageRpcError::Internal)?
        {
            Some(pair) if !crate::triage::is_dedup_tombstone(&pair.1) => Some(pair),
            tombstone_or_none => {
                let by_dedup = crate::triage::find_live_binding_by_dedup_key(
                    store,
                    &item.source_name,
                    &item.dedup_key,
                    Some(config),
                )
                .map_err(TriageRpcError::Internal)?;
                let live = if by_dedup.is_some() {
                    by_dedup
                } else if !canonical_gate.is_empty() {
                    let rule_dedup = format!("health:{}:rule:{canonical_gate}", snap.suite_id);
                    crate::triage::find_live_binding_by_dedup_key(
                        store,
                        &item.source_name,
                        &rule_dedup,
                        Some(config),
                    )
                    .map_err(TriageRpcError::Internal)?
                    .filter(|(_, b)| binding_covers_exact_fps(&snap, b, &req_fp_set))
                } else {
                    None
                };
                live.or(tombstone_or_none)
            }
        },
    };

    let (mut binding, existing_ver, created) = match existing {
        Some((bnode, b)) if !crate::triage::is_dedup_tombstone(&b) => {
            let is_auto_resolved =
                b.metadata.get("health_resolved") == Some(&Value::Bool(true));
            if b.execution_phase == ExecutionPhase::Landed && !is_auto_resolved {
                return Err(TriageRpcError::Conflict(format!(
                    "binding '{}' has already landed",
                    b.binding_id
                )));
            }
            (b, Some(bnode.version), false)
        }
        tombstone_or_none => {
            let default_exec = config
                .active_self_source()
                .and_then(|s| config.resolve_source_executor(s))
                .or_else(|| config.default_enabled_executor());
            let b = FlywheelBinding::from_source_item(
                &item,
                TriageState::Pending {
                    re_triage_reason: None,
                    prior_revision: None,
                },
                default_exec,
                now_ms,
            );
            (b, tombstone_or_none.map(|(bnode, _)| bnode.version), true)
        }
    };

    let all_linked_to_binding = matched_indices.iter().all(|&i| {
        snap.open_violations[i].binding_id.as_deref() == Some(binding.binding_id.as_str())
    });
    if !created
        && all_linked_to_binding
        && req.action == TriageAction::Accept
        && binding
            .triage_state
            .is_accepted_for(&binding.revision_fingerprint)
        && validated_priority.is_none_or(|p| binding.priority == p)
        && requested_exec.as_deref().is_none_or(|e| {
            binding
                .executor_name
                .as_deref()
                .is_some_and(|cur| cur.eq_ignore_ascii_case(e))
        })
    {
        let door = if exec_is_external {
            DoorClass::OneWay
        } else {
            DoorClass::TwoWay
        };
        let store_seq = store.head_seq().unwrap_or(0);
        let op_id = req
            .client_op_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("findings-{store_seq}"));
        return Ok(HealthFindingsTriageOutcome {
            binding,
            created: false,
            changed: false,
            snapshot_id,
            snapshot_version: snap_node.version,
            receipt: ProofReceipt {
                op_id,
                store_seq,
                door,
                actor,
                touched_ids: Vec::new(),
                undo: None,
            },
        });
    }

    let audit_note = req
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            req.reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

    let action_name = match req.action {
        TriageAction::Accept => {
            if let Some(exec_id) = requested_exec {
                if binding.execution_id.is_none() {
                    binding.executor_name = Some(exec_id);
                }
            }
            if let Some(prio) = validated_priority {
                binding.priority = prio;
                if let Some(meta) = binding.metadata.as_object_mut() {
                    meta.insert("priority".into(), json!(prio));
                }
            }
            if binding.execution_phase == ExecutionPhase::Cancelled {
                binding.execution_phase = ExecutionPhase::AwaitingTriage;
                binding.last_reported_phase = None;
                binding.execution_id = None;
            }
            binding.triage_state = TriageState::Accepted {
                accepted_by: actor.clone(),
                accepted_at: now_ms,
                accepted_revision: binding.revision_fingerprint.clone(),
            };
            if let Some(meta) = binding.metadata.as_object_mut() {
                meta.remove(crate::triage::MISSING_EXECUTION_ID_KEY);
            }
            binding.intake_error = None;
            let intake_default = if exec_is_external {
                crate::triage::DEFAULT_INTAKE_REASON_EXTERNAL
            } else {
                crate::triage::DEFAULT_INTAKE_REASON_PENDING
            };
            binding.normalize_intake_state(Some(intake_default));
            "accept"
        }
        TriageAction::Defer => {
            binding.triage_state = TriageState::Deferred {
                deferred_by: actor.clone(),
                deferred_at: now_ms,
                until_ms: req.until_ms,
                reason: req.reason.clone(),
                deferred_revision: Some(binding.revision_fingerprint.clone()),
            };
            binding.normalize_intake_state(None);
            "defer"
        }
        TriageAction::Reject => {
            binding.triage_state = TriageState::Rejected {
                rejected_by: actor.clone(),
                rejected_at: now_ms,
                rejected_revision: binding.revision_fingerprint.clone(),
                reason: req.reason.clone(),
            };
            if !binding.execution_phase.is_terminal() {
                binding.execution_phase = ExecutionPhase::Cancelled;
            }
            binding.normalize_intake_state(None);
            "reject"
        }
        TriageAction::Reopen | TriageAction::List => unreachable!(),
    };

    let door = match req.action {
        TriageAction::Accept if exec_is_external => DoorClass::OneWay,
        TriageAction::Reject
            if binding.execution_id.is_some()
                && exec_is_external =>
        {
            DoorClass::OneWay
        }
        _ => DoorClass::TwoWay,
    };

    binding.triage_audit.push(TriageAuditEntry {
        action: action_name.to_string(),
        actor: actor.clone(),
        at_ms: now_ms,
        revision: binding.revision_fingerprint.clone(),
        executor: binding.executor_name.clone(),
        note: audit_note.clone(),
        until_ms: req.until_ms,
    });
    binding.updated_at_ms = now_ms;

    let mut snap_changed = false;
    for &idx in &matched_indices {
        if snap.open_violations[idx].binding_id.as_deref() != Some(binding.binding_id.as_str()) {
            snap.open_violations[idx].binding_id = Some(binding.binding_id.clone());
            snap_changed = true;
        }
    }

    let mut preconds = vec![Precondition::NodeVersion {
        id: snapshot_id.clone(),
        expected: snap_node.version,
    }];
    preconds.push(Precondition::NodeVersion {
        id: binding.binding_id.clone(),
        expected: existing_ver.unwrap_or(0),
    });

    let commit_caller = if is_store_host {
        Caller::from_external(&actor)
            .map_err(|e| TriageRpcError::InvalidParams(format!("invalid actor '{actor}': {e}")))?
    } else {
        caller.clone()
    };
    let binding_body = serde_json::to_value(&binding)
        .map_err(|e| TriageRpcError::Internal(format!("serialize binding: {e}")))?;
    let mut ops = vec![CommitOp::PutNode {
        id: Some(binding.binding_id.clone()),
        tags: binding.node_tags(),
        owner: commit_caller.principal.clone(),
        body: binding_body,
    }];
    let mut touched_ids = vec![binding.binding_id.clone()];
    if snap_changed {
        let snap_body = serde_json::to_value(&snap)
            .map_err(|e| TriageRpcError::Internal(format!("serialize '{snapshot_id}': {e}")))?;
        ops.push(CommitOp::PutNode {
            id: Some(snapshot_id.clone()),
            tags: snap_node.tags.clone(),
            owner: crate::channel::preserved_update_owner(&snap_node.owner, &caller.principal),
            body: snap_body,
        });
        touched_ids.push(snapshot_id.clone());
    }
    ops.push(CommitOp::EmitEvent {
        kind: EVENT_TRACE_FLYWHEEL_TRIAGE.to_string(),
        actor: actor.clone(),
        target: binding.binding_id.clone(),
        payload: json!({
            "action": action_name,
            "door": door.as_str(),
            "actor": actor,
            "source_name": binding.source_name,
            "source_item_id": binding.source_item_id,
            "suite_id": suite_id,
            "gate_id": canonical_gate,
            "fingerprints": sorted_fps,
            "created": created,
            "executor": binding.executor_name,
            "priority": binding.priority,
            "until_ms": req.until_ms,
            "reason": req.reason,
            "note": req.note,
            "op_id": req.client_op_id,
        }),
    });

    let cancel_plan = plan_cancel_open_flywheel_decisions_for_target_except(
        store,
        &commit_caller,
        &binding.binding_id,
        None,
        &format!("health finding {action_name}"),
        now_ms,
    )
    .map_err(TriageRpcError::Internal)?;
    preconds.extend(cancel_plan.preconditions);
    ops.extend(cancel_plan.ops);

    let committed = store
        .commit_as(&commit_caller, &preconds, &ops)
        .map_err(|e| match e {
            impromptu_core::state::CommitError::PreconditionFailed(msg) => TriageRpcError::Conflict(msg),
            impromptu_core::state::CommitError::PermissionDenied(msg) => {
                TriageRpcError::PermissionDenied(msg)
            }
            other => TriageRpcError::Internal(other.to_string()),
        })?;
    let next_snap_ver = if snap_changed {
        snap_node.version + 1
    } else {
        snap_node.version
    };
    let op_id = req
        .client_op_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("findings-{}", committed.head_seq));
    let undo = (door == DoorClass::TwoWay).then(|| crate::control::UndoHint {
        action: "reopen".to_string(),
        label: "Undo triage".to_string(),
        endpoint: format!("/api/flywheel/triage/{}", binding.binding_id),
        payload: json!({
            "action": "reopen",
            "expected_revision": binding.revision_fingerprint,
        }),
    });
    let receipt = ProofReceipt {
        op_id,
        store_seq: committed.head_seq,
        door,
        actor,
        touched_ids,
        undo,
    };
    Ok(HealthFindingsTriageOutcome {
        binding,
        created,
        changed: true,
        snapshot_id,
        snapshot_version: next_snap_ver,
        receipt,
    })
}

/// Routes a `gate = "triage"` health-finding [`FlywheelBinding`] to `role:lead` first via a
/// deduped `flywheel:alert` message, escalating to a canonical human `Decision` node (with the
/// full untruncated finding body in `technical_details` and `evidence[]`) only if still unresolved
/// after [`crate::triage::LEAD_FIRST_ESCALATION_SLA_MS`] (15 minutes).
pub fn route_health_finding_with_sla(
    store: &dyn StoreBackend,
    caller: &Caller,
    binding: &FlywheelBinding,
    now_ms: i64,
) -> Result<EscalationOutcome, String> {
    let (eff_status, _) = effective_triage_status(binding, now_ms);
    if eff_status != "pending" {
        let cancelled = cancel_open_flywheel_decisions_for_target(
            store,
            caller,
            &binding.binding_id,
            "health finding resolved or no longer pending",
            now_ms,
        )?;
        return Ok(EscalationOutcome::Resolved {
            cancelled_decision_id: cancelled,
        });
    }
    let suite_id = binding
        .source_name
        .strip_prefix("health:")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&binding.source_name);
    let dedup_key = binding_decision_key(binding);
    let decision_id = flywheel_decision_node_id("health", &dedup_key);
    let raw_title = binding.title.trim();
    let headline = if raw_title.is_empty() {
        format!("Health check '{suite_id}' reported a finding needing triage")
    } else {
        format!("Health finding: {raw_title}")
    };
    let context = format!(
        "Health suite '{suite_id}' (gate=triage, P{}) reported an unresolved finding. \
         Lead was alerted 15+ minutes ago without resolving it; full finding details are attached below.",
        binding.priority
    );
    let full_body = (!binding.body.trim().is_empty()).then(|| binding.body.clone());
    let mut evidence = Vec::new();
    if let Some(ref body) = full_body {
        evidence.push(FlywheelDecisionEvidence {
            label: format!("{suite_id} finding details"),
            kind: "error",
            url: sanitize_https_url(binding.url.as_deref()),
            snippet: Some(body.clone()),
        });
    } else if let Some(url) = sanitize_https_url(binding.url.as_deref()) {
        evidence.push(FlywheelDecisionEvidence {
            label: format!("{suite_id} report"),
            kind: "link",
            url: Some(url),
            snippet: None,
        });
    }
    let alert_text = match full_body.as_deref() {
        Some(body) => format!(
            "[flywheel] gate=triage health finding ({suite_id}, P{}, {}): {headline} — diagnose/auto-fix or author a canonical Decision within 15m before automatic owner escalation.\n{body}",
            binding.priority, binding.binding_id
        ),
        None => format!(
            "[flywheel] gate=triage health finding ({suite_id}, P{}, {}): {headline} — diagnose/auto-fix or author a canonical Decision within 15m before automatic owner escalation.",
            binding.priority, binding.binding_id
        ),
    };
    let exec_label = binding
        .executor_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("the default executor");
    let create_door = if crate::triage::is_local_store_executor(None, binding.executor_name.as_deref()) {
        "two_way"
    } else {
        "one_way"
    };
    let subject_node_id = crate::triage::resolve_inbox_subject_node_id(store, &binding.binding_id)?;
    let options = vec![
        FlywheelDecisionOption {
            id: "create_task",
            label: "Create fix task",
            summary: format!(
                "Accept this '{suite_id}' finding and queue a scoped fix task on {exec_label}."
            ),
            tradeoff: "Consumes worker capacity to investigate and fix a non-blocking finding."
                .into(),
            what_happens_next: format!(
                "Marks the health binding accepted and dispatches a task on {exec_label}."
            ),
            door: create_door,
        },
        FlywheelDecisionOption {
            id: "snooze",
            label: "Snooze finding",
            summary: "Defer this finding temporarily while keeping it tracked.".into(),
            tradeoff: "The reported violation remains unfixed until the snooze expires.".into(),
            what_happens_next: "Marks the health binding deferred until the chosen snooze deadline."
                .into(),
            door: "two_way",
        },
        FlywheelDecisionOption {
            id: "dismiss",
            label: "Dismiss finding",
            summary: "Reject this finding without creating a task.".into(),
            tradeoff: "Suppresses this occurrence unless reopened or a new occurrence fires."
                .into(),
            what_happens_next: "Marks the health binding rejected (reversible via reopen).".into(),
            door: "two_way",
        },
    ];
    let outcome = route_with_lead_first_sla(
        store,
        caller,
        LeadFirstSlaSpec {
            scope: "health",
            dedup_key: dedup_key.clone(),
            alert_kind: "health_triage_lead_first",
            alert_text,
            alert_metadata: json!({
                "binding_id": binding.binding_id,
                "suite_id": suite_id,
                "gate": "triage",
                "priority": binding.priority,
                "revision_fingerprint": binding.revision_fingerprint,
            }),
            resolved: false,
            resolve_reason: "health finding resolved or no longer pending",
            decision: FlywheelDecisionSpec {
                decision_id: decision_id.clone(),
                decision_kind: "escalation",
                headline,
                context,
                if_ignored: Some(format!(
                    "Does not block landing; '{suite_id}' keeps reporting this finding until fixed or dismissed."
                )),
                evidence,
                technical_details: full_body,
                options,
                recommended_option_id: "create_task",
                recommendation_rationale: binding
                    .metadata
                    .pointer("/triage_context/recommendation")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                target_ref: binding.binding_id.clone(),
                subject_node_id,
                thread_id: None,
                target_handles: vec!["role:owner".into()],
                metadata: json!({
                    "source": "flywheel",
                    "escalation_kind": "health_finding",
                    "binding_id": binding.binding_id,
                    "suite_id": suite_id,
                    "gate": "triage",
                    "revision_fingerprint": binding.revision_fingerprint,
                    "dedup_key": dedup_key,
                }),
            },
        },
        now_ms,
    )?;
    if matches!(
        outcome,
        EscalationOutcome::EscalatedToOwner {
            newly_emitted: true,
            ..
        }
    ) {
        let _ = cancel_open_flywheel_decisions_for_target_except(
            store,
            caller,
            &binding.binding_id,
            Some(&decision_id),
            "superseded by updated health finding revision",
            now_ms,
        )?;
    }
    Ok(outcome)
}

/// Reconciles lead-first routing and 15-minute SLA escalation for all health-suite bindings
/// against `config`: active `gate = "triage"` pending findings route to `role:lead` first and
/// escalate after 15 minutes; resolved, deferred, disabled, or non-triage-gate bindings cancel
/// any still-open flywheel `Decision` node.
pub fn reconcile_health_triage_escalations(
    store: &dyn StoreBackend,
    caller: &Caller,
    config: &FlywheelConfig,
    now_ms: i64,
) -> Result<Vec<EscalationOutcome>, String> {
    let active_triage_suites: BTreeSet<&str> = if config.health.enabled {
        config
            .health
            .suites
            .iter()
            .filter(|s| s.enabled && s.gate == HealthGateMode::Triage)
            .map(|s| s.id.as_str())
            .collect()
    } else {
        BTreeSet::new()
    };
    let mut outcomes = Vec::new();
    for (_node, binding) in load_all_bindings(store)? {
        if !is_health_triage_binding(&binding) {
            continue;
        }
        let suite_id = binding.source_name.strip_prefix("health:").unwrap_or("");
        if !active_triage_suites.contains(suite_id) {
            if let Some(cancelled) = cancel_open_flywheel_decisions_for_target(
                store,
                caller,
                &binding.binding_id,
                "health suite no longer active gate=triage",
                now_ms,
            )? {
                outcomes.push(EscalationOutcome::Resolved {
                    cancelled_decision_id: Some(cancelled),
                });
            }
            continue;
        }
        outcomes.push(route_health_finding_with_sla(
            store, caller, &binding, now_ms,
        )?);
    }
    Ok(outcomes)
}

/// Structured `409 Conflict` JSON body when `expected_version` on a suite snapshot is stale.
pub fn build_health_findings_conflict_payload(
    store: &dyn StoreBackend,
    suite_id: &str,
    expected_version: Option<u64>,
    message: &str,
) -> Value {
    let snapshot_id = format!("{FLYWHEEL_HEALTH_SNAPSHOT_PREFIX}{}", suite_id.trim());
    let latest = store
        .node_get(&snapshot_id)
        .ok()
        .flatten()
        .filter(|n| !n.deleted);
    let current_version = latest.as_ref().map(|n| n.version);
    json!({
        "ok": false,
        "code": "version_conflict",
        "error": message,
        "suite_id": suite_id.trim(),
        "snapshot_id": snapshot_id,
        "expected_version": expected_version,
        "current_version": current_version,
    })
}

//! Re-exports canonical quota & usage-event wire schemas from
//! [`impromptu_core::agent::models_wire`] plus deterministic SHA-256 per-attempt `event_id`
//! derivation and normalization.

pub use impromptu_core::agent::models_wire::quota_contract::*;
pub use impromptu_core::agent::models_wire::{
    BillingScope, CallOutcome, ContextTier, CostAccounting, ModalityTokens, ModelTargetRef,
    ObservationProvenance, QuotaScope, SourceKind, TokenUsage, UsageAttribution, UsageEvent,
    WeightedUnits,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Canonical [`UsageEvent`] paired with additive multi-user attribution fields
/// (`store_uid`, `initiating_principal`, `controller_principal`, `billing_scope`)
/// with full `#[serde(default)]` backwards compatibility (`specs/multi-user.md` §4.4.5, `M4.3`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct AttributedUsageEvent {
    #[serde(flatten)]
    pub event: UsageEvent,
    #[serde(flatten)]
    pub attribution: UsageAttribution,
}

impl AttributedUsageEvent {
    pub fn from_event(event: UsageEvent) -> Self {
        Self { event, attribution: UsageAttribution::default() }
    }

    pub fn with_attribution(event: UsageEvent, attribution: UsageAttribution) -> Self {
        Self { event, attribution: attribution.normalized() }
    }

    pub fn normalized(self) -> Result<Self, String> {
        let event = normalize_usage_event(self.event)?;
        let attribution = self.attribution.normalized();
        Ok(Self { event, attribution })
    }
}

fn sha256_hex_parts(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            hasher.update(b"|");
        }
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Deterministic `event_id` for a [`SourceKind::LiveTurn`] attempt:
/// `sha256("live|" + host + "|" + session_id + "|" + turn_seq + "|" + attempt_seq)`.
pub fn live_turn_event_id(host: &str, session_id: &str, turn_seq: u64, attempt_seq: u32) -> String {
    let turn_s = turn_seq.to_string();
    let att_s = attempt_seq.to_string();
    sha256_hex_parts(&["live", host.trim(), session_id.trim(), &turn_s, &att_s])
}

/// Deterministic `event_id` for a [`SourceKind::HarnessTranscript`] line/record:
/// `sha256("scan|" + source_id + "|" + host + "|" + file_path_or_id + "|" + line_or_offset)`.
pub fn harness_transcript_event_id(
    source_id: &str,
    host: &str,
    file_path_or_id: &str,
    line_or_offset: u64,
) -> String {
    let line_s = line_or_offset.to_string();
    sha256_hex_parts(&["scan", source_id.trim(), host.trim(), file_path_or_id.trim(), &line_s])
}

/// Deterministic `event_id` for a [`SourceKind::ProviderSyncApi`] request:
/// `sha256("api|" + provider_request_id + "|" + attempt_seq)`.
pub fn provider_sync_event_id(provider_request_id: &str, attempt_seq: u32) -> String {
    let att_s = attempt_seq.to_string();
    sha256_hex_parts(&["api", provider_request_id.trim(), &att_s])
}

/// Derives the canonical SHA-256 `event_id` for a normalized [`UsageEvent`] whose `event_id`
/// was omitted by the caller.
pub fn derive_usage_event_id(ev: &UsageEvent) -> String {
    match ev.provenance.source_kind {
        SourceKind::LiveTurn => {
            let sid = ev.provenance.session_id.as_deref().unwrap_or("");
            if !sid.is_empty() {
                match ev.provenance.step_seq {
                    Some(step) => {
                        let turn_s = ev.provenance.turn_seq.unwrap_or(0).to_string();
                        let step_s = step.to_string();
                        let att_s = ev.provenance.attempt_seq.to_string();
                        sha256_hex_parts(&[
                            "live",
                            &ev.provenance.host,
                            sid,
                            &turn_s,
                            &step_s,
                            &att_s,
                        ])
                    }
                    None => live_turn_event_id(
                        &ev.provenance.host,
                        sid,
                        ev.provenance.turn_seq.unwrap_or(0),
                        ev.provenance.attempt_seq,
                    ),
                }
            } else {
                let ts_s = ev.ts_ms.to_string();
                let att_s = ev.provenance.attempt_seq.to_string();
                sha256_hex_parts(&[
                    "live",
                    &ev.provenance.host,
                    &ev.provenance.agent_id,
                    &ev.target.bucket_key,
                    &ts_s,
                    &att_s,
                ])
            }
        }
        SourceKind::HarnessTranscript => harness_transcript_event_id(
            &ev.provenance.source_id,
            &ev.provenance.host,
            ev.provenance.file_path_or_id.as_deref().unwrap_or(""),
            ev.provenance.line_or_offset.unwrap_or(0),
        ),
        SourceKind::ProviderSyncApi => {
            if let Some(req_id) = ev.provenance.provider_request_id.as_deref() {
                provider_sync_event_id(req_id, ev.provenance.attempt_seq)
            } else {
                let ts_s = ev.ts_ms.to_string();
                let att_s = ev.provenance.attempt_seq.to_string();
                sha256_hex_parts(&[
                    "api",
                    &ev.provenance.source_id,
                    &ev.target.bucket_key,
                    &ts_s,
                    &att_s,
                ])
            }
        }
        SourceKind::LegacyBackfill => {
            let ts_s = ev.ts_ms.to_string();
            let att_s = ev.provenance.attempt_seq.to_string();
            sha256_hex_parts(&[
                "legacy",
                &ev.provenance.source_id,
                &ev.provenance.agent_id,
                &ev.target.bucket_key,
                &ts_s,
                &att_s,
            ])
        }
    }
}

/// Validates and canonicalizes a [`UsageEvent`], filling an omitted `event_id` deterministically.
pub fn normalize_usage_event(ev: UsageEvent) -> Result<UsageEvent, String> {
    ev.normalized_with_id(derive_usage_event_id)
}

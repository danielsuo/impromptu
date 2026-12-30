//! Pluggable App Attest / Play Integrity verification seam for `POST /v1/register`.

use async_trait::async_trait;

use crate::wire::{Platform, PushEnv};

/// Policy governing registration attestation checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AttestationMode {
    /// Allow registration when no verifier is attached; if a verifier is attached, invoke it.
    #[default]
    Optional,
    /// Require a non-empty assertion and a configured verifier; fails closed otherwise.
    Required,
}

/// Non-PII registration context passed to an [`AttestationVerifier`].
///
/// Receives `sha256` of the normalized `push_token` (lowercase hex on iOS)
/// rather than the raw device push token.
pub struct AttestationContext<'a> {
    pub platform: Platform,
    pub app_id: &'a str,
    pub env: PushEnv,
    pub push_token_sha256: [u8; 32],
    pub attestation: Option<&'a str>,
}

/// Closed error taxonomy returned by an [`AttestationVerifier`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttestationError {
    Missing,
    Invalid,
    Unavailable,
}

/// Pluggable verifier for Apple App Attest and Android Play Integrity assertions.
#[async_trait]
pub trait AttestationVerifier: Send + Sync {
    async fn verify(&self, ctx: &AttestationContext<'_>) -> Result<(), AttestationError>;
}

pub(crate) struct AllowAllAttestation;

#[async_trait]
impl AttestationVerifier for AllowAllAttestation {
    async fn verify(&self, _ctx: &AttestationContext<'_>) -> Result<(), AttestationError> {
        Ok(())
    }
}

pub(crate) struct RejectAllAttestation;

#[async_trait]
impl AttestationVerifier for RejectAllAttestation {
    async fn verify(&self, ctx: &AttestationContext<'_>) -> Result<(), AttestationError> {
        if ctx.attestation.is_none() {
            Err(AttestationError::Missing)
        } else {
            Err(AttestationError::Invalid)
        }
    }
}

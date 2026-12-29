//! Direct-Store HPKE-sealed setup handlers (`setup.secret_set_sealed` and
//! `setup.auth_callback_sealed`, `specs/cloud.md` §4.3, `INV-CLOUD-06`, `INV-CLOUD-07`).
//!
//! Plaintext API keys, OAuth `callback_url`s, and OOB `authorization_code`s are decrypted strictly
//! into [`Zeroizing`] buffers, never stored in `Store`, and never echoed in responses or errors.

use super::auth::{
    api_setup_auth_callback, HttpSetupAuthCallbackBody, SetupAuthCallbackOptions,
    SetupAuthCallbackResponse, SetupAuthManager,
};
use super::loopback::SetupAuthCallbackError;
use super::{
    api_put_plugin_secret, require_trusted_http, HttpPutSecretBody, SecretMutationResponse,
    SetupApiEnv, SetupApiError, SetupProbe,
};
use crate::secrets::{
    HostSealEnvelope, HostSealKeyring, OpenEnvelopeRequest, SealedEnvelopeError, SecretInput,
    E_SEALED_ENVELOPE_INVALID, E_SEALED_FORBIDDEN,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use zeroize::Zeroizing;

/// Direct-Store `agent_command` op for HPKE-sealed API-key writes (`DoorClass::TwoWay`, `Owner`).
pub const OP_SETUP_SECRET_SET_SEALED: &str = "setup.secret_set_sealed";
/// Direct-Store `agent_command` op for HPKE-sealed loopback OAuth callback / OOB code delivery
/// (`DoorClass::TwoWay`, `Owner`).
pub const OP_SETUP_AUTH_CALLBACK_SEALED: &str = "setup.auth_callback_sealed";

/// Maximum ciphertext size for `setup.secret_set_sealed` (`32 KiB`).
pub const MAX_SEALED_SECRET_CT_BYTES: usize = 32 * 1024;
/// Maximum ciphertext size for `setup.auth_callback_sealed` (`16 KiB`).
pub const MAX_SEALED_CALLBACK_CT_BYTES: usize = 16 * 1024;

/// Target scope inside a [`SealedSecretSetPayload`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SealedSecretScope {
    #[default]
    Plugin,
    Global,
}

fn deserialize_zeroizing<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<SecretInput, D::Error> {
    String::deserialize(de).map(Zeroizing::new)
}

fn deserialize_opt_zeroizing<'de, D: serde::Deserializer<'de>>(
    de: D,
) -> Result<Option<SecretInput>, D::Error> {
    Option::<String>::deserialize(de).map(|o| o.map(Zeroizing::new))
}

fn serialize_zeroizing<S: serde::Serializer>(v: &SecretInput, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_str(v.as_str())
}

fn serialize_opt_zeroizing<S: serde::Serializer>(
    v: &Option<SecretInput>,
    ser: S,
) -> Result<S::Ok, S::Error> {
    match v {
        Some(s) => ser.serialize_some(s.as_str()),
        None => ser.serialize_none(),
    }
}

/// Decrypted plaintext payload for `setup.secret_set_sealed` (`specs/cloud.md` §4.3 Path A).
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedSecretSetPayload {
    pub plugin: String,
    pub key: String,
    #[serde(default)]
    pub scope: SealedSecretScope,
    #[serde(serialize_with = "serialize_zeroizing", deserialize_with = "deserialize_zeroizing")]
    pub value: SecretInput,
    pub exp_ms: i64,
    pub nonce: String,
}

impl std::fmt::Debug for SealedSecretSetPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedSecretSetPayload")
            .field("plugin", &self.plugin)
            .field("key", &self.key)
            .field("scope", &self.scope)
            .field("exp_ms", &self.exp_ms)
            .finish_non_exhaustive()
    }
}

/// Decrypted plaintext payload for `setup.auth_callback_sealed` (`specs/cloud.md` §4.3 Path C).
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SealedAuthCallbackPayload {
    pub plugin: String,
    pub session_id: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_opt_zeroizing",
        deserialize_with = "deserialize_opt_zeroizing"
    )]
    pub callback_url: Option<SecretInput>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_opt_zeroizing",
        deserialize_with = "deserialize_opt_zeroizing"
    )]
    pub authorization_code: Option<SecretInput>,
    #[serde(default)]
    pub confirmed: bool,
    pub exp_ms: i64,
    pub nonce: String,
}

impl std::fmt::Debug for SealedAuthCallbackPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SealedAuthCallbackPayload")
            .field("plugin", &self.plugin)
            .field("session_id", &self.session_id)
            .field("confirmed", &self.confirmed)
            .field("exp_ms", &self.exp_ms)
            .finish_non_exhaustive()
    }
}

/// Request metadata binding a Direct-Store sealed envelope to its Store, op ID, and clock.
#[derive(Debug, Clone, Copy)]
pub struct SealedCommandMeta<'a> {
    pub store_uid: &'a str,
    pub client_op_id: &'a str,
    pub now_ms: i64,
}

fn map_setup_err_to_sealed(err: SetupApiError) -> SealedEnvelopeError {
    match err {
        SetupApiError::BadRequest(m) => SealedEnvelopeError::new(400, E_SEALED_ENVELOPE_INVALID, m),
        SetupApiError::Forbidden(m) => SealedEnvelopeError::new(403, E_SEALED_FORBIDDEN, m),
        SetupApiError::NotFound(m) => SealedEnvelopeError::new(404, E_SEALED_ENVELOPE_INVALID, m),
        SetupApiError::Conflict(m) => SealedEnvelopeError::new(409, E_SEALED_ENVELOPE_INVALID, m),
        SetupApiError::Unsupported { message, .. } => {
            SealedEnvelopeError::new(422, E_SEALED_ENVELOPE_INVALID, message)
        }
        SetupApiError::Internal(m) => SealedEnvelopeError::new(500, E_SEALED_ENVELOPE_INVALID, m),
    }
}

/// Opens a `setup.secret_set_sealed` HPKE envelope, enforces freshness & single-use replay, and
/// persists the secret to [`crate::secrets::SecretStore`] without echoing any plaintext bytes.
pub fn api_setup_secret_set_sealed(
    env: &SetupApiEnv<'_>,
    keyring: &HostSealKeyring,
    envelope: &HostSealEnvelope,
    meta: SealedCommandMeta<'_>,
) -> Result<SecretMutationResponse, SealedEnvelopeError> {
    require_trusted_http(env.is_untrusted, OP_SETUP_SECRET_SET_SEALED)
        .map_err(map_setup_err_to_sealed)?;
    let plaintext = keyring.open_and_consume(OpenEnvelopeRequest {
        envelope,
        store_uid: meta.store_uid,
        client_op_id: meta.client_op_id,
        op: OP_SETUP_SECRET_SET_SEALED,
        now_ms: meta.now_ms,
        max_ciphertext_bytes: MAX_SEALED_SECRET_CT_BYTES,
    })?;
    let payload: SealedSecretSetPayload = serde_json::from_slice(&plaintext).map_err(|_| {
        SealedEnvelopeError::invalid("invalid setup.secret_set_sealed payload JSON")
    })?;
    let body = HttpPutSecretBody {
        key: payload.key,
        value: Some(payload.value),
        global: payload.scope == SealedSecretScope::Global,
        grant_existing: false,
        confirmed: true,
    };
    api_put_plugin_secret(env, &payload.plugin, body).map_err(map_setup_err_to_sealed)
}

/// Opens a `setup.auth_callback_sealed` HPKE envelope, enforces freshness & single-use replay, and
/// forwards the decrypted callback URL or OOB code into the 10-point Path C validator.
pub async fn api_setup_auth_callback_sealed(
    env: &SetupApiEnv<'_>,
    probe: Arc<dyn SetupProbe>,
    manager: &SetupAuthManager,
    envelope: &HostSealEnvelope,
    meta: SealedCommandMeta<'_>,
    opts: &SetupAuthCallbackOptions,
) -> Result<SetupAuthCallbackResponse, SetupAuthCallbackError> {
    require_trusted_http(env.is_untrusted, OP_SETUP_AUTH_CALLBACK_SEALED)
        .map_err(|e| SetupAuthCallbackError::new(403, E_SEALED_FORBIDDEN, e.message()))?;
    let plaintext = manager.seal_keyring().open_and_consume(OpenEnvelopeRequest {
        envelope,
        store_uid: meta.store_uid,
        client_op_id: meta.client_op_id,
        op: OP_SETUP_AUTH_CALLBACK_SEALED,
        now_ms: meta.now_ms,
        max_ciphertext_bytes: MAX_SEALED_CALLBACK_CT_BYTES,
    })?;
    let payload: SealedAuthCallbackPayload = serde_json::from_slice(&plaintext).map_err(|_| {
        SetupAuthCallbackError::from(SealedEnvelopeError::invalid(
            "invalid setup.auth_callback_sealed payload JSON",
        ))
    })?;
    let body = HttpSetupAuthCallbackBody {
        session_id: payload.session_id,
        callback_url: payload.callback_url,
        authorization_code: payload.authorization_code,
        confirmed: payload.confirmed,
    };
    api_setup_auth_callback(env, probe, manager, &payload.plugin, body, opts).await
}

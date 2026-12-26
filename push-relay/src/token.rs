//! AEAD-sealed, unlinkable `relay_token` keyring with `kid` rotation and constant-time revocation.

use std::collections::BTreeMap;
use std::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::wire::{
    is_valid_app_id, is_valid_route_id, normalize_push_token, Platform, PushEnv, PROTOCOL_VERSION,
};

/// Maximum `relay_token` lifetime in seconds (30 days).
pub const MAX_TOKEN_TTL_SECS: i64 = 30 * 86_400;

const AAD_PREFIX: &[u8] = b"imp-relay-token-v1\0";
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const ROUTE_ID_BYTES: usize = 16;
const REVOKE_SECRET_BYTES: usize = 32;
const MAX_KID_LEN: usize = 32;
const MAX_FUTURE_IAT_SKEW_SECS: i64 = 60;

/// Errors returned when constructing a [`KeyRing`] (never include raw key material).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRingError {
    Empty,
    InvalidKid,
    DuplicateKid,
    ZeroKey,
    MissingActiveKid,
}

impl fmt::Display for KeyRingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("sealing keyring must contain at least one key"),
            Self::InvalidKid => {
                f.write_str("sealing key id must be 1..=32 ASCII [A-Za-z0-9_-] characters")
            }
            Self::DuplicateKid => f.write_str("duplicate sealing key id"),
            Self::ZeroKey => f.write_str("sealing key must not be all zero bytes"),
            Self::MissingActiveKid => f.write_str("active sealing key id is not in keyring"),
        }
    }
}

impl std::error::Error for KeyRingError {}

/// Multi-`kid` XChaCha20-Poly1305 sealing keyring.
///
/// New tokens are always sealed with `active_kid`; retained prior keys remain
/// valid for unsealing until retired.
#[derive(Clone)]
pub struct KeyRing {
    active_kid: String,
    keys: BTreeMap<String, Zeroizing<[u8; 32]>>,
}

impl fmt::Debug for KeyRing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kids: Vec<&str> = self.keys.keys().map(String::as_str).collect();
        f.debug_struct("KeyRing")
            .field("active_kid", &self.active_kid)
            .field("kids", &kids)
            .field("keys", &"<redacted>")
            .finish()
    }
}

/// Returns `true` when `kid` is a valid sealing key identifier.
pub(crate) fn is_valid_kid(kid: &str) -> bool {
    (1..=MAX_KID_LEN).contains(&kid.len())
        && kid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Computes `sha256(input)` as a fixed 32-byte digest.
pub(crate) fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    Sha256::digest(input).into()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WireClaims {
    v: u32,
    platform: Platform,
    app_id: String,
    env: PushEnv,
    push_token: String,
    route_id: String,
    revoke_hash: String,
    iat: i64,
    exp: i64,
}

/// Newly minted registration credentials returned once to the registering device.
pub(crate) struct MintedRegistration {
    pub relay_token: Zeroizing<String>,
    pub route_id: String,
    pub revoke_secret: Zeroizing<String>,
    pub expires_at_ms: i64,
}

/// Authenticated routing claims recovered from an unsealed `relay_token`.
pub(crate) struct UnsealedRoute {
    pub platform: Platform,
    pub app_id: String,
    pub env: PushEnv,
    pub push_token: Zeroizing<String>,
    pub route_id: String,
    pub route_hash: [u8; 32],
    revoke_hash: [u8; 32],
    pub exp_secs: i64,
}

impl UnsealedRoute {
    /// Verifies `sha256(candidate) == revoke_hash` in constant time.
    pub(crate) fn verify_revoke_secret(&self, candidate: &str) -> bool {
        let digest = sha256_bytes(candidate.as_bytes());
        bool::from(digest.ct_eq(&self.revoke_hash))
    }

    pub(crate) fn exp_ms(&self) -> i64 {
        self.exp_secs.saturating_mul(1000)
    }
}

fn build_aad(kid: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_PREFIX.len() + kid.len());
    aad.extend_from_slice(AAD_PREFIX);
    aad.extend_from_slice(kid.as_bytes());
    aad
}

impl KeyRing {
    /// Builds a keyring sealing with `active_kid` and unsealing with any entry in `entries`.
    pub fn new(
        active_kid: impl Into<String>,
        entries: impl IntoIterator<Item = (String, [u8; 32])>,
    ) -> Result<Self, KeyRingError> {
        let active_kid = active_kid.into();
        if !is_valid_kid(&active_kid) {
            return Err(KeyRingError::InvalidKid);
        }
        let mut keys = BTreeMap::new();
        for (kid, raw) in entries {
            let wrapped = Zeroizing::new(raw);
            if !is_valid_kid(&kid) {
                return Err(KeyRingError::InvalidKid);
            }
            if bool::from(wrapped.ct_eq(&[0u8; 32])) {
                return Err(KeyRingError::ZeroKey);
            }
            if keys.insert(kid, wrapped).is_some() {
                return Err(KeyRingError::DuplicateKid);
            }
        }
        if keys.is_empty() {
            return Err(KeyRingError::Empty);
        }
        if !keys.contains_key(&active_kid) {
            return Err(KeyRingError::MissingActiveKid);
        }
        Ok(Self { active_kid, keys })
    }

    /// Returns the key identifier used to seal newly registered tokens.
    pub fn active_kid(&self) -> &str {
        &self.active_kid
    }

    /// Seals a fresh, unlinkable `relay_token` under `active_kid`.
    pub(crate) fn mint(
        &self,
        platform: Platform,
        app_id: &str,
        env: PushEnv,
        push_token: &str,
        now_secs: i64,
        ttl_secs: i64,
    ) -> Result<MintedRegistration, ()> {
        if !(1..=MAX_TOKEN_TTL_SECS).contains(&ttl_secs) || now_secs < 0 {
            return Err(());
        }
        let exp = now_secs.checked_add(ttl_secs).ok_or(())?;
        let expires_at_ms = exp.checked_mul(1000).ok_or(())?;
        let key = self.keys.get(&self.active_kid).ok_or(())?;

        let mut route_raw = [0u8; ROUTE_ID_BYTES];
        let mut secret_raw = Zeroizing::new([0u8; REVOKE_SECRET_BYTES]);
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.try_fill_bytes(&mut route_raw).map_err(|_| ())?;
        OsRng.try_fill_bytes(secret_raw.as_mut()).map_err(|_| ())?;
        OsRng.try_fill_bytes(&mut nonce).map_err(|_| ())?;

        let route_id = B64URL.encode(route_raw);
        let revoke_secret = Zeroizing::new(B64URL.encode(secret_raw.as_slice()));
        let revoke_hash = B64URL.encode(sha256_bytes(revoke_secret.as_bytes()));

        let mut claims = WireClaims {
            v: PROTOCOL_VERSION,
            platform,
            app_id: app_id.to_string(),
            env,
            push_token: push_token.to_string(),
            route_id: route_id.clone(),
            revoke_hash,
            iat: now_secs,
            exp,
        };
        let encoded = serde_json::to_vec(&claims);
        zeroize::Zeroize::zeroize(&mut claims.push_token);
        let plaintext = Zeroizing::new(encoded.map_err(|_| ())?);
        let aad = build_aad(&self.active_kid);
        let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_slice()));
        let ciphertext = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plaintext.as_slice(),
                    aad: &aad,
                },
            )
            .map_err(|_| ())?;

        let mut packed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        packed.extend_from_slice(&nonce);
        packed.extend_from_slice(&ciphertext);
        let relay_token = Zeroizing::new(format!("{}.{}", self.active_kid, B64URL.encode(packed)));

        Ok(MintedRegistration {
            relay_token,
            route_id,
            revoke_secret,
            expires_at_ms,
        })
    }

    /// Authenticates, decrypts, and validates a `relay_token` at `now_secs`.
    pub(crate) fn unseal(&self, token: &str, now_secs: i64) -> Result<UnsealedRoute, ()> {
        let (kid, sealed_b64) = token.split_once('.').ok_or(())?;
        if !is_valid_kid(kid) || sealed_b64.is_empty() || sealed_b64.contains('.') {
            return Err(());
        }
        let key = self.keys.get(kid).ok_or(())?;
        let packed = B64URL.decode(sealed_b64.as_bytes()).map_err(|_| ())?;
        if packed.len() <= NONCE_LEN + TAG_LEN {
            return Err(());
        }
        let (nonce, ciphertext) = packed.split_at(NONCE_LEN);
        let aad = build_aad(kid);
        let cipher = XChaCha20Poly1305::new(Key::from_slice(key.as_slice()));
        let plaintext = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        msg: ciphertext,
                        aad: &aad,
                    },
                )
                .map_err(|_| ())?,
        );

        let mut claims: WireClaims =
            serde_json::from_slice(plaintext.as_slice()).map_err(|_| ())?;
        let raw_push_token = Zeroizing::new(std::mem::take(&mut claims.push_token));
        if claims.v != PROTOCOL_VERSION {
            return Err(());
        }
        if claims.iat < 0
            || claims.exp <= claims.iat
            || claims.exp.saturating_sub(claims.iat) > MAX_TOKEN_TTL_SECS
            || claims.iat > now_secs.saturating_add(MAX_FUTURE_IAT_SKEW_SECS)
            || now_secs >= claims.exp
        {
            return Err(());
        }
        if !is_valid_app_id(&claims.app_id) || !is_valid_route_id(&claims.route_id) {
            return Err(());
        }
        let push_token =
            normalize_push_token(claims.platform, raw_push_token.as_str()).map_err(|_| ())?;
        let revoke_hash_vec = B64URL
            .decode(claims.revoke_hash.as_bytes())
            .map_err(|_| ())?;
        let revoke_hash: [u8; 32] = revoke_hash_vec.try_into().map_err(|_| ())?;
        let route_hash = sha256_bytes(claims.route_id.as_bytes());

        Ok(UnsealedRoute {
            platform: claims.platform,
            app_id: claims.app_id,
            env: claims.env,
            push_token,
            route_id: claims.route_id,
            route_hash,
            revoke_hash,
            exp_secs: claims.exp,
        })
    }
}

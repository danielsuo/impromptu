//! Per-principal HMAC-SHA256 OOP Store capability tokens and `0600` admin-secret
//! sidecar helpers.

use super::{
    host_protected_writes_rules, ProtectedWritesRules, DEFAULT_AUTH_SCOPE,
    PERMISSION_DENIED_PREFIX, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
    STORE_DELEGATED_TAG_SCOPE_PREFIX,
};
use crate::backend::{is_actor_principal, is_agent_principal, is_store_principal, normalize_tag};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const HMAC_BLOCK_LEN: usize = 64;

/// Computes standard RFC 2104 HMAC-SHA256 over concatenated `parts` using `sha2::Sha256`.
/// Constant-time MAC verification uses `subtle::ConstantTimeEq` and hex encoding uses `hex`.
pub fn hmac_sha256(secret: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_LEN];
    if secret.len() > HMAC_BLOCK_LEN {
        let digest = Sha256::digest(secret);
        key_block[..32].copy_from_slice(&digest);
    } else {
        key_block[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; HMAC_BLOCK_LEN];
    let mut opad = [0x5cu8; HMAC_BLOCK_LEN];
    for i in 0..HMAC_BLOCK_LEN {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    for p in parts {
        inner.update(p);
    }
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut mac = [0u8; 32];
    mac.copy_from_slice(&out);
    mac
}

pub(crate) fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    use subtle::ConstantTimeEq;
    bool::from(a.ct_eq(b))
}

pub(crate) fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hex::decode_to_slice(raw.trim(), &mut out).ok()?;
    Some(out)
}

/// Reads 32 cryptographically random bytes from OS `/dev/urandom`.
pub fn generate_store_secret() -> Result<[u8; 32], String> {
    use std::io::Read;
    let mut buf = [0u8; 32];
    let mut f = std::fs::File::open("/dev/urandom")
        .map_err(|e| format!("failed to open /dev/urandom for store secret: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("failed to read 32 random bytes for store secret: {e}"))?;
    Ok(buf)
}

pub fn normalize_auth_scope(scope: Option<&str>) -> &str {
    scope
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_AUTH_SCOPE)
}

/// Mints a per-principal OOP Store capability token:
/// `"<principal>.<hex_hmac_sha256(secret, scope || 0x00 || principal)>"`.
///
/// Unconditionally refuses to mint tokens for `"store"` or non-canonical principals.
pub fn mint_store_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    principal: &str,
) -> Result<String, String> {
    let p = principal.trim();
    if is_store_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is reserved for in-daemon commits"
        ));
    }
    if !is_actor_principal(p) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}cannot mint store token for non-canonical principal '{p}'"
        ));
    }
    let sc = normalize_auth_scope(scope);
    let mac = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], p.as_bytes()]);
    Ok(format!("{p}.{}", hex::encode(mac)))
}

/// Verifies a capability token in constant time and returns its authenticated canonical principal.
/// Rejects `"store"`, bare `"human"`, tampered/wrong-scope MACs, and malformed tokens.
pub fn verify_store_auth_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    token: &str,
) -> Result<String, String> {
    let t = token.trim();
    let Some((principal, hex_mac)) = t.rsplit_once('.') else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed store auth token"
        ));
    };
    if is_store_principal(principal) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}principal 'store' is forbidden on external RPC sessions"
        ));
    }
    if !is_actor_principal(principal) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid principal '{principal}' in store auth token"
        ));
    }
    let Some(got_mac) = decode_hex_32(hex_mac) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed store auth token MAC"
        ));
    };
    let sc = normalize_auth_scope(scope);
    let expected = hmac_sha256(secret, &[sc.as_bytes(), &[0u8], principal.as_bytes()]);
    if !ct_eq_32(&got_mac, &expected) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid store auth token signature"
        ));
    }
    Ok(principal.to_string())
}

/// Mints a host-authorized delegated tag token for `agent:<id>` validated against
/// [`host_protected_writes_rules`] (`delegable_tag_prefixes` minus `non_delegable_tags`).
/// Use [`mint_delegated_tag_token_with_rules`] when a store uses custom [`ProtectedWritesRules`].
pub fn mint_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
) -> Result<String, String> {
    mint_delegated_tag_token_with_rules(
        secret,
        scope,
        agent_principal,
        tag,
        &host_protected_writes_rules(),
    )
}

/// Mints a host-authorized delegated tag token for `agent:<id>` validated against `rules`
/// (`rules.delegable_tag_prefixes` minus `rules.non_delegable_tags`).
pub fn mint_delegated_tag_token_with_rules(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    tag: &str,
    rules: &ProtectedWritesRules,
) -> Result<String, String> {
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token requires canonical 'agent:<id>', got '{ap}'"
        ));
    }
    let rt = normalize_tag(tag)?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
    {
        return Err(format!(
            "delegated tag token requires delegable tag, got '{rt}'"
        ));
    }
    if rules
        .non_delegable_tags
        .iter()
        .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}delegated tag token cannot grant non-delegable tag '{rt}'"
        ));
    }
    let sc = normalize_auth_scope(scope);
    let mac = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    Ok(format!("{rt}.{}", hex::encode(mac)))
}

/// Verifies a host-authorized delegated tag token for `agent_principal` against
/// [`host_protected_writes_rules`], returning the canonical delegable tag.
/// Use [`verify_delegated_tag_token_with_rules`] when a store uses custom [`ProtectedWritesRules`].
pub fn verify_delegated_tag_token(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
) -> Result<String, String> {
    verify_delegated_tag_token_with_rules(
        secret,
        scope,
        agent_principal,
        token,
        &host_protected_writes_rules(),
    )
}

/// Verifies a host-authorized delegated tag token for `agent_principal` against `rules`
/// (`rules.delegable_tag_prefixes` minus `rules.non_delegable_tags`), returning the canonical tag.
pub fn verify_delegated_tag_token_with_rules(
    secret: &[u8; 32],
    scope: Option<&str>,
    agent_principal: &str,
    token: &str,
    rules: &ProtectedWritesRules,
) -> Result<String, String> {
    let ap = agent_principal.trim();
    if !is_agent_principal(ap) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid agent principal '{ap}'"
        ));
    }
    let Some((rt, hex_mac)) = token.trim().rsplit_once('.') else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed delegated tag token"
        ));
    };
    let rt = normalize_tag(rt).map_err(|e| format!("{PERMISSION_DENIED_PREFIX}{e}"))?;
    if !rules
        .delegable_tag_prefixes
        .iter()
        .any(|p| !p.is_empty() && rt.starts_with(&p.to_ascii_lowercase()))
        || rules
            .non_delegable_tags
            .iter()
            .any(|nd| nd.eq_ignore_ascii_case(&rt))
    {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}forbidden delegated tag '{rt}'"
        ));
    }
    let Some(got) = decode_hex_32(hex_mac) else {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}malformed delegated tag token MAC"
        ));
    };
    let sc = normalize_auth_scope(scope);
    let expected = hmac_sha256(
        secret,
        &[
            STORE_DELEGATED_TAG_SCOPE_PREFIX.as_bytes(),
            sc.as_bytes(),
            &[0u8],
            ap.as_bytes(),
            &[0u8],
            rt.as_bytes(),
        ],
    );
    if !ct_eq_32(&got, &expected) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}invalid delegated tag token signature"
        ));
    }
    Ok(rt)
}

/// Derives the `0600` sidecar admin-secret file path adjacent to a Unix store socket.
pub fn socket_admin_token_path(socket_path: &Path) -> PathBuf {
    let mut os = socket_path.as_os_str().to_os_string();
    os.push(".token");
    PathBuf::from(os)
}

/// Writes the 32-byte admin secret hex string atomically with strict `0600` permissions via a
/// random-suffixed `O_CREAT | O_EXCL` (`create_new(true)`) sibling tempfile so pre-existing files
/// or symlinks are never followed and permissive modes cannot be preserved.
pub fn write_admin_token_file(path: &Path, secret: &[u8; 32]) -> Result<(), String> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create token dir {}: {e}", parent.display()))?;
    }
    let hex_secret = hex::encode(secret);
    let nonce = generate_store_secret()?;
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(format!(
        ".tmp.{}.{}",
        std::process::id(),
        hex::encode(&nonce[..16])
    ));
    let tmp = PathBuf::from(tmp_os);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("create admin token file {}: {e}", tmp.display()))?;
    if let Err(e) = f.write_all(hex_secret.as_bytes()) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write admin token file {}: {e}", tmp.display()));
    }
    f.sync_all().ok();
    drop(f);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("rename admin token file {}: {e}", path.display()));
    }
    Ok(())
}

/// Reads and decodes a 32-byte admin secret from `path` (returns `None` when absent/unreadable).
pub fn read_admin_token_file(path: &Path) -> Option<[u8; 32]> {
    let raw = std::fs::read_to_string(path).ok()?;
    decode_hex_32(&raw)
}

/// Reads `IMP_STORE_ADMIN_TOKEN` from environment if set and valid.
pub fn read_admin_token_env() -> Option<[u8; 32]> {
    let raw = std::env::var(STORE_ADMIN_TOKEN_ENV).ok()?;
    decode_hex_32(&raw)
}

/// Returns `true` if an env var name is a store auth secret that must never be inherited by
/// untrusted child processes or `Shell` commands unless explicitly minted for that child.
pub fn is_store_secret_env(key: &str) -> bool {
    matches!(key, STORE_ADMIN_TOKEN_ENV | STORE_AUTH_TOKEN_ENV)
}

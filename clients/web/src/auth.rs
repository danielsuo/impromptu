//! Trusted-proxy header helpers, constant-time comparison, and `auth_dir` containment +
//! `instance_id` persistence for `StaticUiHost` and offline device pairing.

use crate::settings::IpCidr;
use axum::http::{header, uri::Authority, HeaderMap};
use impromptu_core::state::{is_memory_target, is_remote_store_target};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::Write;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

const INSTANCE_ID_PREFIX: &str = "inst_";
const INSTANCE_ID_FILENAME: &str = "instance_id";
const MAX_SYMLINK_HOPS: usize = 40;

/// Request extension recording whether the immediate TCP peer matched `[ui].trusted_proxies`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TrustedProxy(pub(crate) bool);

pub(crate) fn hdr<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub(crate) fn authority_host(s: &str) -> Option<String> {
    let auth = s.trim().parse::<Authority>().ok()?;
    let raw = auth.host();
    if raw.starts_with('[') || raw.ends_with(']') {
        let inner = raw.strip_prefix('[')?.strip_suffix(']')?;
        inner.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(inner.to_string());
    }
    (!raw.is_empty()).then(|| raw.to_string())
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}


pub(crate) fn is_https_request(headers: &HeaderMap) -> bool {
    hdr(headers, "x-forwarded-proto")
        .is_some_and(|v| v.split(',').next().is_some_and(|p| p.trim().eq_ignore_ascii_case("https")))
}

pub(crate) fn client_ip_from_request(
    peer_ip: Option<IpAddr>,
    headers: &HeaderMap,
    trusted_proxy: bool,
    trusted_proxies: &[IpCidr],
) -> Option<IpAddr> {
    if trusted_proxy {
        if let Some(xff) = hdr(headers, "x-forwarded-for") {
            let mut leftmost = None;
            for part in xff.split(',').rev() {
                if let Ok(ip) = part.trim().parse::<IpAddr>() {
                    leftmost = Some(ip);
                    if !is_trusted_proxy_peer(Some(ip), trusted_proxies) {
                        return Some(ip);
                    }
                }
            }
            if let Some(ip) = leftmost {
                return Some(ip);
            }
        }
    }
    peer_ip
}

/// Returns `true` when `peer` matches at least one CIDR in `[ui].trusted_proxies`.
pub(crate) fn is_trusted_proxy_peer(peer: Option<IpAddr>, trusted: &[IpCidr]) -> bool {
    peer.is_some_and(|ip| trusted.iter().any(|cidr| cidr.contains(ip)))
}

pub(crate) fn parse_single_origin_header(headers: &HeaderMap) -> Result<Option<&str>, ()> {
    let mut vals = headers.get_all(header::ORIGIN).iter();
    let Some(first) = vals.next() else {
        return Ok(None);
    };
    if vals.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

enum PathSeg {
    Parent,
    Normal(OsString),
}

fn push_path_segments(path: &Path, out: &mut Vec<PathSeg>) -> PathBuf {
    let mut root = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => root.push(p.as_os_str()),
            Component::RootDir => root.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => out.push(PathSeg::Parent),
            Component::Normal(s) => out.push(PathSeg::Normal(s.to_os_string())),
        }
    }
    root
}

fn canonicalize_with_missing(path: &Path) -> Result<PathBuf, String> {
    if path.as_os_str().is_empty() {
        return Err("path must not be empty".into());
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("failed to resolve current directory: {e}"))?
            .join(path)
    };
    let mut initial = Vec::new();
    let mut cur = push_path_segments(&abs, &mut initial);
    let mut queue: VecDeque<PathSeg> = initial.into();
    let mut hops = 0usize;
    while let Some(seg) = queue.pop_front() {
        match seg {
            PathSeg::Parent => {
                cur.pop();
            }
            PathSeg::Normal(name) => {
                let candidate = cur.join(&name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(format!(
                                "too many symlink levels resolving '{}'",
                                path.display()
                            ));
                        }
                        let target = std::fs::read_link(&candidate).map_err(|e| {
                            format!("failed to read symlink '{}': {e}", candidate.display())
                        })?;
                        let mut target_segs = Vec::new();
                        let target_root = push_path_segments(&target, &mut target_segs);
                        if target.is_absolute() {
                            cur = target_root;
                        }
                        for ts in target_segs.into_iter().rev() {
                            queue.push_front(ts);
                        }
                    }
                    Ok(_) => cur = candidate,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => cur = candidate,
                    Err(e) => {
                        return Err(format!(
                            "failed to inspect path '{}': {e}",
                            candidate.display()
                        ));
                    }
                }
            }
        }
    }
    Ok(cur)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AuthDirError {
    InsideStore(String),
    Invalid(String),
}

impl AuthDirError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::InsideStore(m) | Self::Invalid(m) => m,
        }
    }
}

pub(crate) fn check_auth_dir_outside_stores<'a>(
    auth_dir: &Path,
    store_paths: impl IntoIterator<Item = &'a Path>,
) -> Result<PathBuf, AuthDirError> {
    let clean_auth =
        crate::settings::validate_auth_dir_path(auth_dir).map_err(AuthDirError::Invalid)?;
    let canon_auth = canonicalize_with_missing(&clean_auth)
        .map_err(|e| AuthDirError::Invalid(format!("invalid ui.auth_dir: {e}")))?;
    // Also check the final entry's physical location before following a trailing symlink so a
    // symlink placed inside a store directory pointing outside is still rejected.
    let link_entry_auth = match std::fs::symlink_metadata(&clean_auth) {
        Ok(meta) if meta.file_type().is_symlink() => clean_auth
            .file_name()
            .map(|name| {
                let parent = clean_auth
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                canonicalize_with_missing(parent).map(|cp| cp.join(name))
            })
            .transpose()
            .map_err(|e| AuthDirError::Invalid(format!("invalid ui.auth_dir: {e}")))?,
        _ => None,
    };
    for store_path in store_paths {
        let raw = store_path.to_string_lossy();
        let trimmed = raw.trim();
        if trimmed.is_empty() || is_memory_target(trimmed) || is_remote_store_target(trimmed) {
            continue;
        }
        let parent = store_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let canon_parent = canonicalize_with_missing(parent).map_err(|e| {
            AuthDirError::Invalid(format!(
                "failed to resolve store parent directory for '{}': {e}",
                store_path.display()
            ))
        })?;
        let mut parents = vec![canon_parent];
        // Also guard the resolved target's parent if `store.db` itself is a symlink.
        if let Ok(canon_store) = canonicalize_with_missing(store_path) {
            if let Some(target_parent) = canon_store.parent() {
                if !parents.iter().any(|p| p == target_parent) {
                    parents.push(target_parent.to_path_buf());
                }
            }
        }
        for sp in parents {
            let entry_inside = link_entry_auth
                .as_ref()
                .is_some_and(|le| le == &sp || le.starts_with(&sp));
            if canon_auth == sp || canon_auth.starts_with(&sp) || entry_inside {
                return Err(AuthDirError::InsideStore(format!(
                    "ui.auth_dir ('{}') must be outside mounted store parent directory ('{}') so store/open_sibling and store/file_action cannot access auth state",
                    canon_auth.display(),
                    sp.display()
                )));
            }
        }
    }
    Ok(canon_auth)
}

/// Validates that `auth_dir` does not equal and is not nested inside the parent directory tree of
/// any mounted on-disk SQLite store (resolving relative paths, `..`, and symlinks including
/// dangling symlinks). Returns the canonicalized `auth_dir` path.
pub fn validate_auth_dir_outside_stores<'a>(
    auth_dir: &Path,
    store_paths: impl IntoIterator<Item = &'a Path>,
) -> Result<PathBuf, String> {
    check_auth_dir_outside_stores(auth_dir, store_paths).map_err(AuthDirError::into_message)
}

pub(crate) fn is_valid_instance_id(s: &str) -> bool {
    s.strip_prefix(INSTANCE_ID_PREFIX)
        .is_some_and(crate::frame::is_hex128)
}

pub(crate) fn mint_instance_id() -> Result<String, String> {
    let mut buf = [0u8; 16];
    crate::asset_pack::fill_os_csprng(&mut buf)?;
    Ok(format!("{INSTANCE_ID_PREFIX}{}", hex::encode(buf)))
}

fn read_existing_instance_id(id_path: &Path) -> Result<Option<String>, String> {
    let meta = match std::fs::symlink_metadata(id_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(format!(
                "failed to inspect instance_id '{}': {e}",
                id_path.display()
            ));
        }
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing non-regular or symlinked instance_id file '{}'",
            id_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o777 != 0o600 {
            std::fs::set_permissions(id_path, std::fs::Permissions::from_mode(0o600)).map_err(
                |e| {
                    format!(
                        "failed to enforce 0600 mode on '{}': {e}",
                        id_path.display()
                    )
                },
            )?;
        }
    }
    let raw = std::fs::read_to_string(id_path)
        .map_err(|e| format!("failed to read instance_id '{}': {e}", id_path.display()))?;
    let trimmed = raw.trim();
    if !is_valid_instance_id(trimmed) {
        return Err(format!(
            "corrupt instance_id in '{}' (expected inst_<32 lowercase hex>)",
            id_path.display()
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Ensures `auth_dir` exists outside every mounted store parent tree with mode `0700` and loads or
/// atomically persists a stable `0600` `<auth_dir>/instance_id` (`inst_<32 lowercase hex>`).
pub(crate) fn ensure_auth_dir_and_instance_id(
    auth_dir: &Path,
    store_paths: &[&Path],
) -> Result<(PathBuf, String), String> {
    let canon_dir = validate_auth_dir_outside_stores(auth_dir, store_paths.iter().copied())?;
    if let Some(parent) = canon_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create parent directory for ui.auth_dir '{}': {e}",
                canon_dir.display()
            )
        })?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(&canon_dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(format!(
                "failed to create ui.auth_dir '{}': {e}",
                canon_dir.display()
            ));
        }
    }
    let dir_meta = std::fs::symlink_metadata(&canon_dir)
        .map_err(|e| format!("failed to inspect ui.auth_dir '{}': {e}", canon_dir.display()))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "ui.auth_dir '{}' must be a real directory (not a symlink or file)",
            canon_dir.display()
        ));
    }
    // Re-verify containment after directory creation.
    let verified_dir = validate_auth_dir_outside_stores(&canon_dir, store_paths.iter().copied())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if dir_meta.permissions().mode() & 0o777 != 0o700 {
            std::fs::set_permissions(&verified_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| {
                    format!(
                        "failed to enforce 0700 mode on ui.auth_dir '{}': {e}",
                        verified_dir.display()
                    )
                })?;
        }
    }

    let id_path = verified_dir.join(INSTANCE_ID_FILENAME);
    if let Some(existing) = read_existing_instance_id(&id_path)? {
        return Ok((verified_dir, existing));
    }

    let candidate = mint_instance_id()?;
    let mut tmp = tempfile::NamedTempFile::new_in(&verified_dir).map_err(|e| {
        format!(
            "failed to create temp instance_id in '{}': {e}",
            verified_dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 mode on temp instance_id: {e}"))?;
    }
    writeln!(tmp, "{candidate}")
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|e| format!("failed to write temp instance_id: {e}"))?;
    match tmp.persist_noclobber(&id_path) {
        Ok(_) => Ok((verified_dir, candidate)),
        Err(pe) if pe.error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = read_existing_instance_id(&id_path)?.ok_or_else(|| {
                format!(
                    "instance_id '{}' disappeared during concurrent initialization",
                    id_path.display()
                )
            })?;
            Ok((verified_dir, existing))
        }
        Err(pe) => Err(format!(
            "failed to persist instance_id '{}': {}",
            id_path.display(),
            pe.error
        )),
    }
}

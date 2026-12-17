//! Path-normalized, TTL-bounded workspace lease lock table for multi-host placement.

use serde::{Deserialize, Serialize};
use schemars::JsonSchema;
use std::collections::BTreeMap;
use std::path::{Component, Path};

pub const DEFAULT_LEASE_TTL_MS: u64 = 30_000;
pub const MAX_LEASE_TTL_MS: u64 = 3_600_000;

/// Normalizes `(host_id, workspace_path)` lexically (collapsing `//`, `.`, `..`, and trailing `/`)
/// and canonicalizes existing paths when `host_id == "local"` so conflicting lock paths collide.
pub fn normalize_workspace_path(host_id: &str, raw_path: &str) -> Result<String, String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return Err("workspace_path must not be empty".into());
    }
    let mut stack: Vec<String> = Vec::new();
    let mut is_abs = false;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::RootDir => is_abs = true,
            Component::Prefix(p) => stack.push(p.as_os_str().to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = stack.last() {
                    if last != ".." {
                        stack.pop();
                    } else if !is_abs {
                        stack.push("..".into());
                    }
                } else if !is_abs {
                    stack.push("..".into());
                }
            }
            Component::Normal(s) => stack.push(s.to_string_lossy().to_string()),
        }
    }
    let lexical = if is_abs {
        if stack.is_empty() { "/".into() } else { format!("/{}", stack.join("/")) }
    } else if stack.is_empty() {
        ".".into()
    } else {
        stack.join("/")
    };

    if host_id.trim().eq_ignore_ascii_case("local") {
        if let Ok(canon) = std::fs::canonicalize(&lexical) {
            return Ok(canon.to_string_lossy().to_string());
        }
    }
    Ok(lexical)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceLeaseLock {
    pub host_id: String,
    pub workspace_path: String,
    pub holder_id: String,
    pub lease_token: String,
    pub acquired_at_ms: u64,
    pub expires_at_ms: u64,
    pub ttl_ms: u64,
}

#[derive(Debug, Default)]
pub struct WorkspaceLockTable {
    next_seq: u64,
    locks: BTreeMap<(String, String), WorkspaceLeaseLock>,
}

impl WorkspaceLockTable {
    pub fn prune_expired(&mut self, now_ms: u64) -> usize {
        let before = self.locks.len();
        self.locks.retain(|_, v| v.expires_at_ms > now_ms);
        before - self.locks.len()
    }

    pub fn acquire(
        &mut self,
        host_id: &str,
        workspace_path: &str,
        holder_id: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<WorkspaceLeaseLock, String> {
        self.acquire_with_status(host_id, workspace_path, holder_id, ttl_ms, now_ms)
            .map(|(lease, _)| lease)
    }

    /// Acquires or renews a workspace lock, returning `(lease, newly_created)`.
    pub fn acquire_with_status(
        &mut self,
        host_id: &str,
        workspace_path: &str,
        holder_id: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<(WorkspaceLeaseLock, bool), String> {
        let host = host_id.trim();
        let holder = holder_id.trim();
        if host.is_empty() {
            return Err("host_id must not be empty for workspace lock".into());
        }
        if holder.is_empty() {
            return Err("holder_id must not be empty for workspace lock".into());
        }
        let norm_path = normalize_workspace_path(host, workspace_path)?;
        let effective_ttl =
            if ttl_ms == 0 { DEFAULT_LEASE_TTL_MS } else { ttl_ms.clamp(1, MAX_LEASE_TTL_MS) };

        self.prune_expired(now_ms);
        let key = (host.to_string(), norm_path.clone());
        if let Some(existing) = self.locks.get_mut(&key) {
            if existing.holder_id == holder {
                existing.ttl_ms = effective_ttl;
                existing.expires_at_ms = now_ms.saturating_add(effective_ttl);
                return Ok((existing.clone(), false));
            }
            return Err(format!(
                "workspace lock conflict on '{host}:{norm_path}': held by '{}' until {}ms",
                existing.holder_id, existing.expires_at_ms
            ));
        }

        self.next_seq = self.next_seq.saturating_add(1);
        let lease = WorkspaceLeaseLock {
            host_id: host.to_string(),
            workspace_path: norm_path,
            holder_id: holder.to_string(),
            lease_token: format!("lease-{}", self.next_seq),
            acquired_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(effective_ttl),
            ttl_ms: effective_ttl,
        };
        self.locks.insert(key, lease.clone());
        Ok((lease, true))
    }

    /// Releases only the specific `(host_id, workspace_path)` lock matching `lease_token`, without
    /// running `prune_expired` against other synthetic-clock entries.
    pub(crate) fn release_token_exact(
        &mut self,
        host_id: &str,
        workspace_path: &str,
        lease_token: &str,
    ) -> bool {
        let key = (host_id.to_string(), workspace_path.to_string());
        if self.locks.get(&key).is_some_and(|l| l.lease_token == lease_token) {
            self.locks.remove(&key);
            true
        } else {
            false
        }
    }

    pub fn release(
        &mut self,
        host_id: &str,
        workspace_path: &str,
        holder_id: &str,
        lease_token: Option<&str>,
        now_ms: u64,
    ) -> Result<bool, String> {
        let host = host_id.trim();
        let holder = holder_id.trim();
        if host.is_empty() || holder.is_empty() {
            return Err("host_id and holder_id must not be empty".into());
        }
        let norm_path = normalize_workspace_path(host, workspace_path)?;
        self.prune_expired(now_ms);
        let key = (host.to_string(), norm_path.clone());
        let Some(existing) = self.locks.get(&key) else {
            return Ok(false);
        };
        if existing.holder_id != holder {
            return Err(format!(
                "cannot release workspace lock on '{host}:{norm_path}': held by '{}'",
                existing.holder_id
            ));
        }
        if let Some(tok) = lease_token.map(str::trim).filter(|s| !s.is_empty()) {
            if tok != existing.lease_token {
                return Err(format!(
                    "lease_token mismatch releasing '{host}:{norm_path}'"
                ));
            }
        }
        self.locks.remove(&key);
        Ok(true)
    }

    pub fn snapshot(&mut self, now_ms: u64) -> Vec<WorkspaceLeaseLock> {
        self.prune_expired(now_ms);
        self.locks.values().cloned().collect()
    }
}

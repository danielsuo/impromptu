//! Multi-runner workspace isolation and locally-signed [`OwnerExecutionReceipt`]
//! verification (`specs/multi-user.md` §4 & §`M4.2`).

use crate::backend::{WorkspaceError, WorkspaceInfo};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const META_WORKSPACE_SCOPE: &str = "workspace_scope";
const OWNER_EXEC_RECEIPT_DOMAIN: &[u8] = b"impromptu.owner_exec_receipt.v1";
const HMAC_BLOCK_LEN: usize = 64;

fn hmac_sha256_bytes(secret: &[u8], parts: &[&[u8]]) -> [u8; 32] {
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

fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn validate_non_empty_id(label: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed != raw || trimmed.contains('\0') {
        return Err(format!("invalid {label} '{raw}'"));
    }
    Ok(trimmed.to_string())
}

const RESERVED_MEMBER_IDS: &[&str] = &[
    "store", "system", "plugin", "agent", "role", "human", "owner", "local", "user", "you", "all",
    "personal", "team",
];

fn validate_human_principal(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    let Some(id) = lower.strip_prefix("human:") else {
        return Err(format!("invalid owner principal '{raw}': expected 'human:<id>'"));
    };
    if id.is_empty() || id.len() > 24 || id.contains("--") || RESERVED_MEMBER_IDS.contains(&id) {
        return Err(format!("invalid owner principal '{raw}'"));
    }
    let b = id.as_bytes();
    if (!b[0].is_ascii_lowercase() && !b[0].is_ascii_digit())
        || (!b[b.len() - 1].is_ascii_lowercase() && !b[b.len() - 1].is_ascii_digit())
        || !b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-')
        })
    {
        return Err(format!("invalid owner principal '{raw}'"));
    }
    Ok(format!("human:{id}"))
}

/// Locally-signed approval receipt authorizing a user's personal runner to execute a specific
/// `(store_uid, task_id, task_version)` marked `execution:owner:human:<id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OwnerExecutionReceipt {
    pub store_uid: String,
    pub task_id: String,
    pub task_version: u64,
    pub owner_principal: String,
    pub issued_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
    pub hmac_sha256_hex: String,
}

impl OwnerExecutionReceipt {
    fn compute_mac(
        signing_key: &[u8],
        store_uid: &str,
        task_id: &str,
        task_version: u64,
        owner_principal: &str,
        issued_at_ms: i64,
        expires_at_ms: Option<i64>,
    ) -> [u8; 32] {
        let ver_s = task_version.to_string();
        let issued_s = issued_at_ms.to_string();
        let exp_s = expires_at_ms.map_or_else(String::new, |v| v.to_string());
        hmac_sha256_bytes(
            signing_key,
            &[
                OWNER_EXEC_RECEIPT_DOMAIN,
                &[0],
                store_uid.as_bytes(),
                &[0],
                task_id.as_bytes(),
                &[0],
                ver_s.as_bytes(),
                &[0],
                owner_principal.as_bytes(),
                &[0],
                issued_s.as_bytes(),
                &[0],
                exp_s.as_bytes(),
            ],
        )
    }

    pub fn issue(
        signing_key: &[u8],
        store_uid: &str,
        task_id: &str,
        task_version: u64,
        owner_principal: &str,
        issued_at_ms: i64,
        expires_at_ms: Option<i64>,
    ) -> Result<Self, String> {
        if signing_key.is_empty() {
            return Err("signing_key must not be empty".into());
        }
        let store_uid = validate_non_empty_id("store_uid", store_uid)?;
        let task_id = validate_non_empty_id("task_id", task_id)?;
        let owner_principal = validate_human_principal(owner_principal)?;
        if task_version == 0 {
            return Err("task_version must be >= 1".into());
        }
        let mac = Self::compute_mac(
            signing_key,
            &store_uid,
            &task_id,
            task_version,
            &owner_principal,
            issued_at_ms,
            expires_at_ms,
        );
        Ok(Self {
            store_uid,
            task_id,
            task_version,
            owner_principal,
            issued_at_ms,
            expires_at_ms,
            hmac_sha256_hex: hex::encode(mac),
        })
    }

    pub fn verify(
        &self,
        signing_key: &[u8],
        expected_store_uid: &str,
        expected_task_id: &str,
        expected_task_version: u64,
        expected_owner_principal: &str,
        now_ms: i64,
    ) -> Result<(), String> {
        if signing_key.is_empty() {
            return Err("empty local receipt signing key".into());
        }
        let _ = validate_non_empty_id("store_uid", &self.store_uid)?;
        let _ = validate_non_empty_id("task_id", &self.task_id)?;
        let _ = validate_non_empty_id("expected_store_uid", expected_store_uid)?;
        let _ = validate_non_empty_id("expected_task_id", expected_task_id)?;
        if self.task_version == 0 || expected_task_version == 0 {
            return Err("task_version must be >= 1".into());
        }
        let exp_owner = validate_human_principal(expected_owner_principal)?;
        let rec_owner = validate_human_principal(&self.owner_principal)?;
        if self.store_uid != expected_store_uid {
            return Err(format!(
                "receipt store_uid mismatch ('{}' != '{expected_store_uid}')",
                self.store_uid
            ));
        }
        if self.task_id != expected_task_id {
            return Err(format!(
                "receipt task_id mismatch ('{}' != '{expected_task_id}')",
                self.task_id
            ));
        }
        if self.task_version != expected_task_version {
            return Err(format!(
                "receipt task_version mismatch ({} != {expected_task_version})",
                self.task_version
            ));
        }
        if rec_owner != exp_owner {
            return Err(format!("receipt owner mismatch ('{rec_owner}' != '{exp_owner}')"));
        }
        if let Some(exp) = self.expires_at_ms {
            if now_ms >= exp {
                return Err(format!("receipt expired (expires_at_ms={exp}, now_ms={now_ms})"));
            }
        }
        let got = hex::decode(self.hmac_sha256_hex.trim())
            .map_err(|e| format!("invalid receipt signature hex: {e}"))?;
        let expected = Self::compute_mac(
            signing_key,
            &self.store_uid,
            &self.task_id,
            self.task_version,
            &rec_owner,
            self.issued_at_ms,
            self.expires_at_ms,
        );
        if !ct_eq_bytes(&got, &expected) {
            return Err("invalid owner execution receipt signature".into());
        }
        Ok(())
    }
}

/// In-memory local receipt store for a single personal runner instance.
#[derive(Clone, Default)]
pub struct LocalOwnerReceiptStore {
    signing_key: Vec<u8>,
    receipts: BTreeMap<(String, String, u64), OwnerExecutionReceipt>,
}

impl std::fmt::Debug for LocalOwnerReceiptStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalOwnerReceiptStore")
            .field("signing_key", &"<redacted>")
            .field("receipts_count", &self.receipts.len())
            .finish()
    }
}

impl LocalOwnerReceiptStore {
    pub fn new(signing_key: Vec<u8>) -> Result<Self, String> {
        if signing_key.is_empty() {
            return Err("signing_key must not be empty".into());
        }
        Ok(Self { signing_key, receipts: BTreeMap::new() })
    }

    pub fn signing_key(&self) -> &[u8] {
        &self.signing_key
    }

    pub fn approve_task(
        &mut self,
        store_uid: &str,
        task_id: &str,
        task_version: u64,
        owner_principal: &str,
        issued_at_ms: i64,
        expires_at_ms: Option<i64>,
    ) -> Result<OwnerExecutionReceipt, String> {
        let rec = OwnerExecutionReceipt::issue(
            &self.signing_key,
            store_uid,
            task_id,
            task_version,
            owner_principal,
            issued_at_ms,
            expires_at_ms,
        )?;
        self.receipts
            .insert((rec.store_uid.clone(), rec.task_id.clone(), rec.task_version), rec.clone());
        Ok(rec)
    }

    pub fn insert_verified(
        &mut self,
        receipt: OwnerExecutionReceipt,
        now_ms: i64,
    ) -> Result<(), String> {
        receipt.verify(
            &self.signing_key,
            &receipt.store_uid,
            &receipt.task_id,
            receipt.task_version,
            &receipt.owner_principal,
            now_ms,
        )?;
        self.receipts.insert(
            (receipt.store_uid.clone(), receipt.task_id.clone(), receipt.task_version),
            receipt,
        );
        Ok(())
    }

    pub fn verify_for(
        &self,
        store_uid: &str,
        task_id: &str,
        task_version: u64,
        owner_principal: &str,
        now_ms: i64,
    ) -> Result<&OwnerExecutionReceipt, String> {
        let key = (store_uid.to_string(), task_id.to_string(), task_version);
        let rec = self.receipts.get(&key).ok_or_else(|| {
            format!(
                "missing local owner execution receipt for ({store_uid}, {task_id}@v{task_version})"
            )
        })?;
        rec.verify(
            &self.signing_key,
            store_uid,
            task_id,
            task_version,
            owner_principal,
            now_ms,
        )?;
        Ok(rec)
    }
}

/// Execution-domain isolation scope stamped onto managed workspaces (`WorkspaceInfo.meta`)
/// to prevent cross-task, cross-runner, and unapproved host-repo access.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceIsolationScope {
    Shared {
        store_uid: String,
        task_id: String,
        runner_id: String,
        fencing_token: u64,
        allowed_source_roots: Vec<PathBuf>,
    },
    Personal {
        owner_principal: String,
        store_uid: String,
        task_id: String,
        task_version: u64,
        receipt: Option<OwnerExecutionReceipt>,
        local_only: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "domain", rename_all = "snake_case")]
enum StoredWorkspaceScopeKind {
    Shared { store_uid: String, task_id: String, runner_id: String, fencing_token: u64 },
    Personal { owner_principal: String, store_uid: String, task_id: String, task_version: u64 },
}

impl WorkspaceIsolationScope {
    fn to_stored(&self) -> Result<StoredWorkspaceScopeKind, WorkspaceError> {
        match self {
            Self::Shared { store_uid, task_id, runner_id, fencing_token, .. } => {
                Ok(StoredWorkspaceScopeKind::Shared {
                    store_uid: store_uid.clone(),
                    task_id: task_id.clone(),
                    runner_id: runner_id.clone(),
                    fencing_token: *fencing_token,
                })
            }
            Self::Personal { owner_principal, store_uid, task_id, task_version, .. } => {
                let owner_principal = validate_human_principal(owner_principal)
                    .map_err(WorkspaceError::PermissionDenied)?;
                Ok(StoredWorkspaceScopeKind::Personal {
                    owner_principal,
                    store_uid: store_uid.clone(),
                    task_id: task_id.clone(),
                    task_version: *task_version,
                })
            }
        }
    }

    pub fn authorize_create(
        &self,
        source_cwd: &Path,
        signing_key: Option<&[u8]>,
        now_ms: i64,
    ) -> Result<(), WorkspaceError> {
        match self {
            Self::Shared { store_uid, task_id, runner_id, fencing_token, allowed_source_roots } => {
                let _ = validate_non_empty_id("store_uid", store_uid)
                    .map_err(WorkspaceError::InvalidInput)?;
                let _ = validate_non_empty_id("task_id", task_id)
                    .map_err(WorkspaceError::InvalidInput)?;
                let _ = validate_non_empty_id("runner_id", runner_id)
                    .map_err(WorkspaceError::InvalidInput)?;
                if *fencing_token == 0 {
                    return Err(WorkspaceError::PermissionDenied(
                        "shared workspace requires fencing_token >= 1".into(),
                    ));
                }
                if allowed_source_roots.is_empty() {
                    return Err(WorkspaceError::PermissionDenied(format!(
                        "shared runner '{runner_id}' requires at least one allowed_source_root"
                    )));
                }
                let canon_src = std::fs::canonicalize(source_cwd).map_err(|e| {
                    WorkspaceError::PermissionDenied(format!(
                        "cannot canonicalize source_cwd '{}': {e}",
                        source_cwd.display()
                    ))
                })?;
                let within_allowed = allowed_source_roots.iter().any(|root| {
                    std::fs::canonicalize(root)
                        .map(|cr| canon_src.starts_with(&cr))
                        .unwrap_or(false)
                });
                if !within_allowed {
                    return Err(WorkspaceError::PermissionDenied(format!(
                        "shared runner '{runner_id}' cannot materialize workspace from '{}'",
                        source_cwd.display()
                    )));
                }
                Ok(())
            }
            Self::Personal {
                owner_principal,
                store_uid,
                task_id,
                task_version,
                receipt,
                local_only,
            } => {
                let owner = validate_human_principal(owner_principal)
                    .map_err(WorkspaceError::PermissionDenied)?;
                let _ = validate_non_empty_id("store_uid", store_uid)
                    .map_err(WorkspaceError::InvalidInput)?;
                let _ = validate_non_empty_id("task_id", task_id)
                    .map_err(WorkspaceError::InvalidInput)?;
                if *task_version == 0 {
                    return Err(WorkspaceError::InvalidInput("task_version must be >= 1".into()));
                }
                if *local_only {
                    return Ok(());
                }
                let Some(rec) = receipt.as_ref() else {
                    return Err(WorkspaceError::PermissionDenied(format!(
                        "personal runner ({owner}) requires local OwnerExecutionReceipt for remote task '{task_id}'"
                    )));
                };
                let Some(key) = signing_key else {
                    return Err(WorkspaceError::PermissionDenied(format!(
                        "personal runner ({owner}) missing local signing_key to verify receipt"
                    )));
                };
                rec.verify(key, store_uid, task_id, *task_version, &owner, now_ms)
                    .map_err(WorkspaceError::PermissionDenied)
            }
        }
    }

    pub fn stamp_meta(&self, meta: &mut Value) {
        if !meta.is_object() {
            *meta = json!({});
        }
        if let Some(obj) = meta.as_object_mut() {
            let encoded = self
                .to_stored()
                .ok()
                .and_then(|stored| serde_json::to_value(stored).ok())
                .unwrap_or(Value::Null);
            obj.insert(META_WORKSPACE_SCOPE.to_string(), encoded);
        }
    }

    pub fn authorize_access(&self, ws: &WorkspaceInfo) -> Result<(), WorkspaceError> {
        let expected = self.to_stored()?;
        let Some(raw_scope) = ws.meta.get(META_WORKSPACE_SCOPE) else {
            return Err(WorkspaceError::PermissionDenied(format!(
                "workspace '{}' is missing isolation scope metadata",
                ws.id
            )));
        };
        let mut stored: StoredWorkspaceScopeKind =
            serde_json::from_value(raw_scope.clone()).map_err(|e| {
                WorkspaceError::PermissionDenied(format!(
                    "workspace '{}' has malformed isolation scope metadata: {e}",
                    ws.id
                ))
            })?;
        if let StoredWorkspaceScopeKind::Personal { ref mut owner_principal, .. } = stored {
            *owner_principal = validate_human_principal(owner_principal)
                .map_err(WorkspaceError::PermissionDenied)?;
        }
        if stored != expected {
            return Err(WorkspaceError::PermissionDenied(format!(
                "workspace '{}' isolation scope mismatch (cross-task/runner access denied)",
                ws.id
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod m42_isolation_tests {
    use super::*;
    use crate::{Workspace, WorkspaceConfig, WorkspaceCreateReq, WorkspaceDiffReq, WorkspaceGcReq};
    use tempfile::TempDir as ScratchDir;

    #[test]
    fn owner_execution_receipt_issue_and_fail_closed_checks() {
        let key = b"alice-local-host-secret-key";
        let rec = OwnerExecutionReceipt::issue(
            key,
            "team-store-1",
            "task-42",
            3,
            "human:alice",
            1_000,
            Some(10_000),
        )
        .unwrap();

        rec.verify(key, "team-store-1", "task-42", 3, "human:alice", 2_000).unwrap();

        // Wrong version, store_uid, task_id, owner, key, expiry, or forged signature fail closed.
        assert!(rec.verify(key, "team-store-1", "task-42", 4, "human:alice", 2_000).is_err());
        assert!(rec.verify(key, "team-store-2", "task-42", 3, "human:alice", 2_000).is_err());
        assert!(rec.verify(key, "team-store-1", "task-99", 3, "human:alice", 2_000).is_err());
        assert!(rec.verify(key, "team-store-1", "task-42", 3, "human:bob", 2_000).is_err());
        assert!(rec.verify(b"wrong-key", "team-store-1", "task-42", 3, "human:alice", 2_000).is_err());
        assert!(rec.verify(key, "team-store-1", "task-42", 3, "human:alice", 10_000).is_err());

        let mut forged = rec.clone();
        forged.hmac_sha256_hex = "00".repeat(32);
        assert!(forged.verify(key, "team-store-1", "task-42", 3, "human:alice", 2_000).is_err());
    }

    #[tokio::test]
    async fn scoped_workspace_enforces_receipt_source_roots_and_task_isolation() {
        let dir = ScratchDir::new().unwrap();
        let ws = Workspace::new(WorkspaceConfig {
            root_dir: dir.path().join("ws_root"),
            command_timeout_ms: 10_000,
            max_copy_bytes: 1024 * 1024,
        });
        let team_repo = dir.path().join("team_repo");
        let alice_repo = dir.path().join("alice_private_repo");
        std::fs::create_dir_all(&team_repo).unwrap();
        std::fs::create_dir_all(&alice_repo).unwrap();
        std::fs::write(team_repo.join("lib.rs"), "pub fn team() {}\n").unwrap();
        std::fs::write(alice_repo.join("secret.txt"), "alice-ssh\n").unwrap();

        // Shared runner cannot fork Alice's private repo outside allowed_source_roots.
        let shared_t1 = WorkspaceIsolationScope::Shared {
            store_uid: "team-1".into(),
            task_id: "t-1".into(),
            runner_id: "runner-shared-1".into(),
            fencing_token: 1,
            allowed_source_roots: vec![team_repo.clone()],
        };
        let err = ws
            .create_scoped(
                WorkspaceCreateReq {
                    backend: Some("tempdir".into()),
                    source_cwd: Some(alice_repo.clone()),
                    fork: true,
                    ..Default::default()
                },
                &shared_t1,
                None,
                1_000,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, WorkspaceError::PermissionDenied(_)), "{err:?}");

        // Shared runner succeeds inside allowed_source_roots.
        let info_t1 = ws
            .create_scoped(
                WorkspaceCreateReq {
                    backend: Some("tempdir".into()),
                    source_cwd: Some(team_repo.clone()),
                    fork: true,
                    ..Default::default()
                },
                &shared_t1,
                None,
                1_000,
            )
            .await
            .unwrap();

        // A second task or runner cannot access t-1's workspace.
        let shared_t2 = WorkspaceIsolationScope::Shared {
            store_uid: "team-1".into(),
            task_id: "t-2".into(),
            runner_id: "runner-shared-2".into(),
            fencing_token: 1,
            allowed_source_roots: vec![team_repo.clone()],
        };
        let cross_err = ws
            .diff_scoped(WorkspaceDiffReq { id: info_t1.id.clone(), ..Default::default() }, &shared_t2)
            .await
            .unwrap_err();
        assert!(matches!(cross_err, WorkspaceError::PermissionDenied(_)), "{cross_err:?}");

        // Personal runner for remote Shared Store task refuses without Alice's receipt.
        let key = b"alice-signing-key";
        let unapproved = WorkspaceIsolationScope::Personal {
            owner_principal: "human:alice".into(),
            store_uid: "team-1".into(),
            task_id: "t-owner".into(),
            task_version: 2,
            receipt: None,
            local_only: false,
        };
        let err = ws
            .create_scoped(
                WorkspaceCreateReq {
                    backend: Some("tempdir".into()),
                    source_cwd: Some(alice_repo.clone()),
                    fork: true,
                    ..Default::default()
                },
                &unapproved,
                Some(key),
                1_500,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, WorkspaceError::PermissionDenied(_)), "{err:?}");

        // With Alice's verified receipt for (team-1, t-owner, v2), personal workspace succeeds.
        let rec = OwnerExecutionReceipt::issue(
            key,
            "team-1",
            "t-owner",
            2,
            "human:alice",
            1_000,
            Some(5_000),
        )
        .unwrap();
        let approved = WorkspaceIsolationScope::Personal {
            owner_principal: "human:alice".into(),
            store_uid: "team-1".into(),
            task_id: "t-owner".into(),
            task_version: 2,
            receipt: Some(rec),
            local_only: false,
        };
        let info_owner = ws
            .create_scoped(
                WorkspaceCreateReq {
                    backend: Some("tempdir".into()),
                    source_cwd: Some(alice_repo),
                    fork: true,
                    ..Default::default()
                },
                &approved,
                Some(key),
                1_500,
            )
            .await
            .unwrap();
        ws.gc_scoped(WorkspaceGcReq { id: Some(info_owner.id), force: true, ..Default::default() }, &approved)
            .await
            .unwrap();
    }

    const EXPECTED_RESERVED_MEMBER_IDS: &[&str] = &[
        "store", "system", "plugin", "agent", "role", "human", "owner", "local", "user", "you",
        "all", "personal", "team",
    ];

    fn make_raw_signed_receipt(
        key: &[u8],
        store_uid: &str,
        task_id: &str,
        task_version: u64,
        owner_principal: &str,
    ) -> OwnerExecutionReceipt {
        let norm_owner = owner_principal.trim().to_ascii_lowercase();
        let mac = OwnerExecutionReceipt::compute_mac(
            key,
            store_uid,
            task_id,
            task_version,
            &norm_owner,
            1_000,
            Some(10_000),
        );
        OwnerExecutionReceipt {
            store_uid: store_uid.to_string(),
            task_id: task_id.to_string(),
            task_version,
            owner_principal: owner_principal.to_string(),
            issued_at_ms: 1_000,
            expires_at_ms: Some(10_000),
            hmac_sha256_hex: hex::encode(mac),
        }
    }

    fn dummy_ws_info(meta: Value) -> WorkspaceInfo {
        WorkspaceInfo {
            id: "ws-test".into(),
            uri: "workspace://tempdir/ws-test".into(),
            backend: "tempdir".into(),
            path: PathBuf::from("/tmp/ws-test"),
            source_cwd: None,
            base_rev: None,
            head_rev: None,
            branch: None,
            dirty: false,
            created_at_ms: 1_000,
            meta,
        }
    }

    #[test]
    fn receipt_rejects_nul_padded_empty_ids_and_zero_version_in_issue_verify_and_insert() {
        let key = b"alice-local-host-secret-key";
        let mut store = LocalOwnerReceiptStore::new(key.to_vec()).unwrap();
        let bad_cases = [
            ("a\0b", "c", 1u64),
            ("a", "b\0c", 1),
            ("", "t-1", 1),
            ("   ", "t-1", 1),
            ("team-store-1", "", 1),
            ("team-store-1", "   ", 1),
            (" team-store-1", "t-1", 1),
            ("team-store-1 ", "t-1", 1),
            ("team-store-1", " t-1", 1),
            ("team-store-1", "t-1\n", 1),
            ("team-store-1", "t-1", 0),
        ];
        for (store_uid, task_id, ver) in bad_cases {
            assert!(
                OwnerExecutionReceipt::issue(
                    key,
                    store_uid,
                    task_id,
                    ver,
                    "human:alice",
                    1_000,
                    Some(10_000),
                )
                .is_err(),
                "issue must reject ({store_uid:?}, {task_id:?}, {ver})"
            );
            // Even with a valid HMAC over the raw tuple, verify and insert_verified must reject.
            let raw = make_raw_signed_receipt(key, store_uid, task_id, ver, "human:alice");
            assert!(
                raw.verify(key, store_uid, task_id, ver, "human:alice", 2_000).is_err(),
                "verify must reject ({store_uid:?}, {task_id:?}, {ver})"
            );
            assert!(
                store.insert_verified(raw, 2_000).is_err(),
                "insert_verified must reject ({store_uid:?}, {task_id:?}, {ver})"
            );
        }
    }

    #[test]
    fn reserved_member_ids_fail_closed_for_receipts_and_personal_workspace_scopes() {
        let dir = ScratchDir::new().unwrap();
        let key = b"local-signing-key";
        let mut store = LocalOwnerReceiptStore::new(key.to_vec()).unwrap();
        assert_eq!(EXPECTED_RESERVED_MEMBER_IDS.len(), 13);
        assert_eq!(RESERVED_MEMBER_IDS, EXPECTED_RESERVED_MEMBER_IDS);
        for &tok in EXPECTED_RESERVED_MEMBER_IDS {
            let mut chars = tok.chars();
            let mixed = match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            };
            for principal in [
                format!("human:{tok}"),
                format!("human:{mixed}"),
                format!(" HUMAN:{} ", tok.to_ascii_uppercase()),
            ] {
                assert!(
                    OwnerExecutionReceipt::issue(
                        key,
                        "team-store-1",
                        "t-1",
                        1,
                        &principal,
                        1_000,
                        Some(10_000),
                    )
                    .is_err(),
                    "issue must reject '{principal}'"
                );
                let raw = make_raw_signed_receipt(key, "team-store-1", "t-1", 1, &principal);
                assert!(
                    raw.verify(key, "team-store-1", "t-1", 1, &principal, 2_000).is_err(),
                    "verify must reject '{principal}'"
                );
                assert!(
                    store.insert_verified(raw, 2_000).is_err(),
                    "insert_verified must reject '{principal}'"
                );

                let scope = WorkspaceIsolationScope::Personal {
                    owner_principal: principal.clone(),
                    store_uid: "team-store-1".into(),
                    task_id: "t-1".into(),
                    task_version: 1,
                    receipt: None,
                    local_only: true,
                };
                assert!(
                    matches!(
                        scope.authorize_create(dir.path(), None, 1_000),
                        Err(WorkspaceError::PermissionDenied(_))
                    ),
                    "authorize_create must reject '{principal}'"
                );

                let forged_ws = dummy_ws_info(json!({
                    META_WORKSPACE_SCOPE: {
                        "domain": "personal",
                        "owner_principal": principal,
                        "store_uid": "team-store-1",
                        "task_id": "t-1",
                        "task_version": 1,
                    }
                }));
                assert!(
                    matches!(
                        scope.authorize_access(&forged_ws),
                        Err(WorkspaceError::PermissionDenied(_))
                    ),
                    "authorize_access must reject '{principal}'"
                );

                let mut stamped = json!({});
                scope.stamp_meta(&mut stamped);
                assert_eq!(stamped[META_WORKSPACE_SCOPE], Value::Null, "stamp_meta '{principal}'");
                assert!(matches!(
                    scope.authorize_access(&dummy_ws_info(stamped)),
                    Err(WorkspaceError::PermissionDenied(_))
                ));
            }
        }
    }

    #[tokio::test]
    async fn shared_empty_roots_personal_zero_version_and_owner_normalization() {
        let dir = ScratchDir::new().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("lib.rs"), "pub fn ok() {}\n").unwrap();
        let ws = Workspace::new(WorkspaceConfig {
            root_dir: dir.path().join("ws_root"),
            command_timeout_ms: 10_000,
            max_copy_bytes: 1024 * 1024,
        });

        // Empty allowed_source_roots must fail closed with PermissionDenied.
        let empty_roots = WorkspaceIsolationScope::Shared {
            store_uid: "team-1".into(),
            task_id: "t-1".into(),
            runner_id: "runner-shared-1".into(),
            fencing_token: 1,
            allowed_source_roots: vec![],
        };
        assert!(matches!(
            empty_roots.authorize_create(&repo, None, 1_000),
            Err(WorkspaceError::PermissionDenied(_))
        ));
        let create_err = ws
            .create_scoped(
                WorkspaceCreateReq {
                    backend: Some("tempdir".into()),
                    source_cwd: Some(repo.clone()),
                    fork: true,
                    ..Default::default()
                },
                &empty_roots,
                None,
                1_000,
            )
            .await
            .unwrap_err();
        assert!(matches!(create_err, WorkspaceError::PermissionDenied(_)), "{create_err:?}");

        // Personal local_only with task_version == 0 must fail closed.
        let zero_ver = WorkspaceIsolationScope::Personal {
            owner_principal: "human:alice".into(),
            store_uid: "team-1".into(),
            task_id: "t-local".into(),
            task_version: 0,
            receipt: None,
            local_only: true,
        };
        assert!(zero_ver.authorize_create(&repo, None, 1_000).is_err());

        // Mixed-case owner_principal normalizes on create/stamp_meta and authorize_access.
        let mixed_alice = WorkspaceIsolationScope::Personal {
            owner_principal: "human:Alice".into(),
            store_uid: "team-1".into(),
            task_id: "t-local".into(),
            task_version: 1,
            receipt: None,
            local_only: true,
        };
        let lower_alice = WorkspaceIsolationScope::Personal {
            owner_principal: "human:alice".into(),
            store_uid: "team-1".into(),
            task_id: "t-local".into(),
            task_version: 1,
            receipt: None,
            local_only: true,
        };
        let created = ws
            .create_scoped(
                WorkspaceCreateReq {
                    backend: Some("tempdir".into()),
                    source_cwd: Some(repo),
                    fork: true,
                    ..Default::default()
                },
                &mixed_alice,
                None,
                1_000,
            )
            .await
            .unwrap();
        assert_eq!(created.meta[META_WORKSPACE_SCOPE]["owner_principal"], json!("human:alice"));
        lower_alice.authorize_access(&created).unwrap();
        mixed_alice.authorize_access(&created).unwrap();

        // Pre-existing metadata with mixed-case owner also matches normalized caller.
        let legacy_ws = dummy_ws_info(json!({
            META_WORKSPACE_SCOPE: {
                "domain": "personal",
                "owner_principal": " human:Alice ",
                "store_uid": "team-1",
                "task_id": "t-local",
                "task_version": 1,
            }
        }));
        lower_alice.authorize_access(&legacy_ws).unwrap();

        ws.gc_scoped(
            WorkspaceGcReq { id: Some(created.id), force: true, ..Default::default() },
            &lower_alice,
        )
        .await
        .unwrap();
    }
}

//! Exclusive `lease:system:self_update` + `HeadSyncLock` guard, pre-swap SQLite backup,
//! atomic slot swap, configurable `/readyz` + soak health gate, `.failed` quarantine,
//! and automatic LKG rollback with `InboxNode` escalation (`U3`).

use super::staging::{
    copy_executable_0755, detect_postgres_pre_migrate_backup, emit_stage,
    load_layout_upgrade_config, run_postgres_pre_migrate_backup, run_sqlite_backup,
    scrub_update_log_line, sha256_file_hex, stage_candidate_into_slot_timed,
    verify_staged_slot_canary, CanaryCheckOpts, CandidateSource, StagedSlotReport, StepEmitter,
    StepStatus, StepTiming, UpdateStageEvent, UpdateStageKind,
};
use super::{
    atomic_symlink_replace, cleanup_staging_slot_dir, complete_update_journal,
    ensure_private_dir_strict, is_slot_quarantined, list_quarantined_slots, now_epoch_ms,
    promote_slot_with_wal_opts, prune_retired_slots, prune_retired_slots_with_keep,
    read_slot_manifest, read_slot_symlink, read_update_journal, resolve_active_imp_binary,
    rollback_to_lkg, spawn_agent_process, spawn_state_process, spawn_ui_process,
    update_journal_phase, validate_run_id, validate_slot_id, write_slot_manifest,
    BootstrappedSecrets, SlotManifest, SuperviseLayout, SupervisorStatusState, TriadChildren,
    UpdateJournal, UpdateJournalPhase,
};
use impromptu_core::lock_or_recover;
use impromptu_postgres_store::schema::{apply_additive_migrations, has_pending_migrations};
use impromptu_postgres_store::{BackupOptions, BackupReport, Migration, PgDriver};
use impromptu_services::auto_update::{
    acquire_head_sync_lock_async, read_active_head_sync_lock, sanitize_version_text,
    source_build_disabled_error, wait_for_readyz, HeadSyncActivity, HeadSyncLock,
    DEFAULT_RETAIN_SLOTS, MAX_CLOUD_RETAIN_SLOTS,
};
use impromptu_services::inbox::{
    AttentionReason, InboxItemKind, InboxItemStatus, InboxNode, INBOX_NODE_KIND,
};
use impromptu_store::{
    next_numbered_id, Caller, CommitError, CommitOp, LeaseGraphNode, NodeQuery, Precondition,
    Store, StoreServerAuth, TypedNode, DEFAULT_HUMAN_PRINCIPAL, LEASE_NODE_TAG, OMITTED_ACTOR,
};
use impromptu_store_http::{
    BearerToken, HttpStoreBackend, HttpStoreClientConfig, HttpStoreError, LeaseAcquireRequest,
    LeaseReleaseRequest, LeaseRenewRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const SELF_UPDATE_LEASE_NAMESPACE: &str = "system";
pub const SELF_UPDATE_LEASE_KEY: &str = "self_update";
pub const SELF_UPDATE_LEASE_ID: &str = "lease:system:self_update";
pub const MAINTENANCE_NODE_ID: &str = "system:maintenance";
pub const UPDATE_ROLLED_BACK_ATTENTION: &str = "attention:update_rolled_back";
pub const UPDATE_ROLLED_BACK_TAG: &str = "update_rolled_back";
const SUPERVISE_OWNER_PRINCIPAL: &str = "human:owner";

pub const DEFAULT_SELF_UPDATE_LEASE_TTL_MS: i64 = 300_000;
pub const DEFAULT_LEASE_RENEW_INTERVAL: Duration = Duration::from_secs(30);
pub const DEFAULT_CANARY_TIMEOUT: Duration = Duration::from_secs(15);
pub const DEFAULT_READYZ_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_SOAK_DURATION: Duration = Duration::from_secs(60);
pub const DEFAULT_SOAK_POLL_INTERVAL: Duration = Duration::from_millis(250);
pub const DEFAULT_BUILD_TIMEOUT: Duration = Duration::from_secs(900);
const DEFAULT_DRAIN_GRACE: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct SelfUpdateOpts {
    pub run_id: Option<String>,
    pub slot_id: Option<String>,
    pub source: CandidateSource,
    pub expected_version: Option<String>,
    pub expected_sha256: Option<String>,
    pub store_url: Option<String>,
    pub auth_token: Option<Zeroizing<String>>,
    pub lease_ttl_ms: i64,
    pub lease_renew_interval: Duration,
    pub canary_timeout: Duration,
    pub readyz_timeout: Duration,
    pub soak_duration: Duration,
    pub soak_poll_interval: Duration,
    pub build_timeout: Duration,
    pub skip_canary_http: bool,
    pub backup_always: bool,
    pub force_quarantined: bool,
    /// Optional override for `[upgrade].allow_source_build` (can only tighten to `false`).
    pub allow_source_build: Option<bool>,
    /// Optional override for `[upgrade].retain_slots` (defaults to layout config, else `3`).
    pub retain_slots: Option<usize>,
    /// Optional override for `[upgrade].pre_migrate_backup` (defaults to layout config, else `true`).
    pub pre_migrate_backup: Option<bool>,
    /// Optional explicit PostgreSQL backup options (otherwise auto-detected from `layout`).
    pub pg_backup_options: Option<BackupOptions>,
    /// Optional hint indicating whether a PostgreSQL DDL version bump is pending (`Some(false)`
    /// skips the pre-migrate `pg_dump`; `Some(true)` or `None` backs up when PG is configured).
    pub pg_ddl_bump_pending: Option<bool>,
    /// Enable ANSI SGR color in streamed source-build output (`--color always` /
    /// `CARGO_TERM_COLOR=always`). Defaults to `false` so non-TTY/JSON/agent/UI callers stay plain.
    pub color_output: bool,
}

impl SelfUpdateOpts {
    pub fn new(source: CandidateSource) -> Self {
        Self {
            run_id: None,
            slot_id: None,
            source,
            expected_version: None,
            expected_sha256: None,
            store_url: None,
            auth_token: None,
            lease_ttl_ms: DEFAULT_SELF_UPDATE_LEASE_TTL_MS,
            lease_renew_interval: DEFAULT_LEASE_RENEW_INTERVAL,
            canary_timeout: DEFAULT_CANARY_TIMEOUT,
            readyz_timeout: DEFAULT_READYZ_TIMEOUT,
            soak_duration: DEFAULT_SOAK_DURATION,
            soak_poll_interval: DEFAULT_SOAK_POLL_INTERVAL,
            build_timeout: DEFAULT_BUILD_TIMEOUT,
            skip_canary_http: false,
            backup_always: true,
            force_quarantined: false,
            allow_source_build: None,
            retain_slots: None,
            pre_migrate_backup: None,
            pg_backup_options: None,
            pg_ddl_bump_pending: None,
            color_output: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ResolvedUpgradePolicy {
    retain_slots: usize,
    pre_migrate_backup: bool,
}

fn resolve_and_enforce_upgrade_policy(
    layout: &SuperviseLayout,
    opts: &SelfUpdateOpts,
) -> Result<ResolvedUpgradePolicy, String> {
    let cfg = load_layout_upgrade_config(layout)?;
    if matches!(opts.source, CandidateSource::SourceBuild { .. }) {
        if opts.allow_source_build == Some(false) {
            return Err(source_build_disabled_error(
                "local source builds (--repo / cargo build) are disabled by allow_source_build = false",
            ));
        }
        cfg.require_source_build_allowed()?;
    }
    let retain_slots = opts.retain_slots.unwrap_or(cfg.retain_slots);
    if retain_slots == 0 {
        return Err("retain_slots must be >= 1".into());
    }
    let is_cloud = cfg.is_release_artifact_mode()
        || !cfg.allow_source_build
        || opts.allow_source_build == Some(false);
    if is_cloud && retain_slots > MAX_CLOUD_RETAIN_SLOTS {
        return Err(format!(
            "cloud release-binary profile requires retain_slots <= {MAX_CLOUD_RETAIN_SLOTS} (got {retain_slots})"
        ));
    }
    Ok(ResolvedUpgradePolicy {
        retain_slots,
        pre_migrate_backup: opts.pre_migrate_backup.unwrap_or(cfg.pre_migrate_backup),
    })
}

/// Parameters for [`apply_pg_migrations_with_backup`].
pub struct PgMigrateWithBackupRequest<'a> {
    pub pg_schema: &'a str,
    pub scope: &'a str,
    pub migrations: &'a [Migration],
    pub binary_schema_version: u64,
    pub now_ms: i64,
    pub backup_options: Option<&'a BackupOptions>,
}

/// Result of [`apply_pg_migrations_with_backup`].
#[derive(Debug, Clone)]
pub struct PgMigrateWithBackupOutcome {
    pub head_seq: u64,
    pub had_pending_migrations: bool,
    pub backup_report: Option<BackupReport>,
}

/// Checks whether `req.migrations` introduces any unapplied PostgreSQL DDL version, takes a
/// locked verified in-process `pg_dump` backup via [`run_postgres_pre_migrate_backup`] **before**
/// running DDL whenever a bump is pending and `backup_options` is provided, and then executes
/// [`apply_additive_migrations`] (`specs/cloud.md` §5.5, `INV-CLOUD-12`).
pub async fn apply_pg_migrations_with_backup(
    driver: &dyn PgDriver,
    req: PgMigrateWithBackupRequest<'_>,
) -> Result<PgMigrateWithBackupOutcome, String> {
    let had_pending_migrations =
        has_pending_migrations(driver, req.pg_schema, req.migrations).await?;
    let backup_report = if had_pending_migrations {
        if let Some(backup_opts) = req.backup_options.cloned() {
            let rep = tokio::task::spawn_blocking(move || {
                run_postgres_pre_migrate_backup(&backup_opts)
            })
            .await
            .map_err(|e| format!("pre-migrate PostgreSQL backup task failed: {e}"))?
            .map_err(|e| format!("pre-migrate PostgreSQL backup aborted migration: {e}"))?;
            Some(rep)
        } else {
            None
        }
    } else {
        None
    };
    let head_seq = apply_additive_migrations(
        driver,
        req.pg_schema,
        req.scope,
        req.migrations,
        req.binary_schema_version,
        req.now_ms,
    )
    .await?;
    Ok(PgMigrateWithBackupOutcome {
        head_seq,
        had_pending_migrations,
        backup_report,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum SelfUpdateOutcome {
    Applied {
        run_id: String,
        new_slot: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prev_slot: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lkg_slot: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backup_path: Option<PathBuf>,
        store_url: String,
        ui_url: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        steps: Vec<StepTiming>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        build_profile: Option<String>,
    },
    RolledBack {
        run_id: String,
        failed_slot: String,
        restored_slot: String,
        reason: String,
        quarantined: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inbox_node_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        steps: Vec<StepTiming>,
    },
}

impl SelfUpdateOutcome {
    /// Returns the per-phase timings recorded during this self-update run.
    pub fn steps(&self) -> &[StepTiming] {
        match self {
            Self::Applied { steps, .. } | Self::RolledBack { steps, .. } => steps,
        }
    }

    /// Returns the resolved Cargo build profile when this update built from source.
    pub fn build_profile(&self) -> Option<&str> {
        match self {
            Self::Applied { build_profile, .. } => build_profile.as_deref(),
            Self::RolledBack { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfUpdateLeaseSnapshot {
    pub held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_principal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_boot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fencing_token: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeStatusSnapshot {
    pub state_dir: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_slot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkg_prev_slot: Option<String>,
    #[serde(default)]
    pub quarantined_slots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_manifest: Option<SlotManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_journal: Option<UpdateJournal>,
    pub head_sync_busy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sync_holder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_update_lease: Option<SelfUpdateLeaseSnapshot>,
    pub supervisor_live: bool,
}

fn resolve_owner_token(
    layout: &SuperviseLayout,
    explicit: Option<&Zeroizing<String>>,
) -> Result<Zeroizing<String>, String> {
    if let Some(tok) = explicit {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return Ok(Zeroizing::new(trimmed.to_string()));
        }
    }
    let raw = fs::read_to_string(&layout.local_auth_secret_path).map_err(|e| {
        format!("failed reading local auth secret '{}': {e}", layout.local_auth_secret_path.display())
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("local auth secret '{}' is empty", layout.local_auth_secret_path.display()));
    }
    Ok(Zeroizing::new(trimmed.to_string()))
}

async fn connect_http_store(
    layout: &SuperviseLayout,
    store_url: &str,
    explicit_token: Option<&Zeroizing<String>>,
) -> Result<Arc<HttpStoreBackend>, String> {
    let tok = resolve_owner_token(layout, explicit_token)?;
    let bearer = BearerToken::new(tok.as_str()).map_err(|e| format!("invalid bearer token: {e}"))?;
    let cfg = HttpStoreClientConfig::new(store_url.to_string(), bearer);
    let backend = tokio::task::spawn_blocking(move || HttpStoreBackend::connect(cfg))
        .await
        .map_err(|e| format!("store http connect task failed: {e}"))?
        .map_err(|e| format!("failed connecting to Store HTTP '{store_url}': {e}"))?;
    Ok(Arc::new(backend))
}

async fn open_local_store(layout: &SuperviseLayout) -> Result<Store, String> {
    if !layout.store_path.is_file() {
        super::bootstrap_zero_config(layout).await?;
    }
    let auth = StoreServerAuth::from_env().with_config_path(layout.config_path.clone());
    crate::builtins::open_sqlite_http_store(
        layout.store_path.to_string_lossy().into_owned(),
        false,
        auth,
    )
    .await
}

pub async fn open_sqlite_store_at(path: &Path, read_only: bool) -> Result<Store, String> {
    crate::builtins::open_sqlite_http_store(
        path.to_string_lossy().into_owned(),
        read_only,
        StoreServerAuth::unarmed(),
    )
    .await
}

pub async fn connect_supervise_http_store(
    layout: &SuperviseLayout,
    store_url: &str,
) -> Result<Store, String> {
    let backend = connect_http_store(layout, store_url, None).await?;
    Ok(Store::from_backend_unhooked(backend))
}

fn acquire_local_store_lease(
    store: &Store,
    holder_boot_id: &str,
    ttl_ms: i64,
) -> Result<LeaseGraphNode, String> {
    let caller_str = DEFAULT_HUMAN_PRINCIPAL.to_string();
    let caller = Caller::new(&caller_str);
    let now_ms = store.now_ms();
    let clamped_ttl = impromptu_store::clamp_lease_ttl_ms(Some(ttl_ms));
    let expires_at_ms = now_ms.saturating_add(clamped_ttl);
    let existing = store.node_get(SELF_UPDATE_LEASE_ID)?;
    let (expected, op) = match existing {
        None => {
            let rec = LeaseGraphNode {
                holder_principal: caller_str,
                holder_boot_id: holder_boot_id.to_string(),
                fencing_token: 1,
                acquired_at_ms: now_ms,
                expires_at_ms,
                ttl_ms: clamped_ttl,
                completed_at_ms: None,
            };
            (
                0,
                CommitOp::PutNode {
                    id: Some(SELF_UPDATE_LEASE_ID.to_string()),
                    tags: vec![LEASE_NODE_TAG.to_string()],
                    owner: OMITTED_ACTOR.to_string(),
                    body: serde_json::to_value(&rec).map_err(|e| e.to_string())?,
                },
            )
        }
        Some(node) => {
            let prev: LeaseGraphNode = serde_json::from_value(node.body.clone())
                .map_err(|e| format!("corrupt {SELF_UPDATE_LEASE_ID} node: {e}"))?;
            let same_holder =
                prev.holder_principal == caller_str && prev.holder_boot_id == holder_boot_id;
            if !same_holder && now_ms < prev.expires_at_ms {
                return Err(format!(
                    "409 Conflict (E_UPDATE_IN_PROGRESS): {SELF_UPDATE_LEASE_ID} held by '{}' boot '{}'",
                    prev.holder_principal, prev.holder_boot_id
                ));
            }
            let rec = LeaseGraphNode {
                holder_principal: caller_str,
                holder_boot_id: holder_boot_id.to_string(),
                fencing_token: prev.fencing_token.saturating_add(1),
                acquired_at_ms: now_ms,
                expires_at_ms,
                ttl_ms: clamped_ttl,
                completed_at_ms: None,
            };
            (
                node.version,
                CommitOp::PatchNode {
                    id: SELF_UPDATE_LEASE_ID.to_string(),
                    patch: serde_json::to_value(&rec).map_err(|e| e.to_string())?,
                    actor: OMITTED_ACTOR.to_string(),
                },
            )
        }
    };
    let res = store
        .commit_as(
            &caller,
            &[Precondition::NodeVersion { id: SELF_UPDATE_LEASE_ID.to_string(), expected }],
            &[op],
        )
        .map_err(|e| match e {
            CommitError::PreconditionFailed(msg) => {
                format!("409 Conflict (E_UPDATE_IN_PROGRESS): {SELF_UPDATE_LEASE_ID} contended ({msg})")
            }
            other => String::from(other),
        })?;
    let node = res
        .nodes
        .into_iter()
        .find(|n| n.id == SELF_UPDATE_LEASE_ID)
        .ok_or_else(|| format!("missing {SELF_UPDATE_LEASE_ID} in commit result"))?;
    serde_json::from_value(node.body).map_err(|e| e.to_string())
}

fn release_local_store_lease(
    store: &Store,
    holder_boot_id: &str,
    fencing_token: u64,
) -> Result<(), String> {
    let Some(node) = store.node_get(SELF_UPDATE_LEASE_ID)? else {
        return Ok(());
    };
    let prev: LeaseGraphNode = serde_json::from_value(node.body.clone())
        .map_err(|e| format!("corrupt {SELF_UPDATE_LEASE_ID} node: {e}"))?;
    if prev.holder_boot_id != holder_boot_id || prev.fencing_token != fencing_token {
        return Ok(());
    }
    let patch = json!({
        "holder_boot_id": "",
        "expires_at_ms": 0,
        "fencing_token": fencing_token,
    });
    store
        .commit_as(
            &Caller::new(DEFAULT_HUMAN_PRINCIPAL),
            &[Precondition::NodeVersion { id: SELF_UPDATE_LEASE_ID.to_string(), expected: node.version }],
            &[CommitOp::PatchNode {
                id: SELF_UPDATE_LEASE_ID.to_string(),
                patch,
                actor: OMITTED_ACTOR.to_string(),
            }],
        )
        .map(|_| ())
        .map_err(String::from)
}

/// Exclusive update guard holding `HeadSyncLock` (`flock`) + Store `lease:system:self_update`
/// with periodic background renewal.
pub struct SelfUpdateLeaseGuard {
    _head_lock: HeadSyncLock,
    holder_boot_id: String,
    fencing_token: u64,
    store_url: Option<String>,
    http_backend: Option<Arc<HttpStoreBackend>>,
    renew_stop: CancellationToken,
    renew_task: Option<JoinHandle<()>>,
}

impl SelfUpdateLeaseGuard {
    pub async fn acquire(
        layout: &SuperviseLayout,
        run_id: &str,
        store_url: Option<&str>,
        auth_token: Option<&Zeroizing<String>>,
        ttl_ms: i64,
        renew_interval: Duration,
    ) -> Result<Self, String> {
        ensure_private_dir_strict(&layout.run_dir)?;
        let holder = format!("self_update:{run_id}");
        let head_lock =
            acquire_head_sync_lock_async(&layout.head_sync_lock_path, &holder, Duration::ZERO)
                .await
                .map_err(|e| format!("409 Conflict (E_UPDATE_IN_PROGRESS): {e}"))?;

        let holder_boot_id = format!("sup-{run_id}-{}", std::process::id());
        let clamped_ttl = impromptu_store::clamp_lease_ttl_ms(Some(ttl_ms));
        let renew_stop = CancellationToken::new();

        if let Some(url) = store_url {
            let backend = connect_http_store(layout, url, auth_token).await?;
            let req = LeaseAcquireRequest {
                namespace: SELF_UPDATE_LEASE_NAMESPACE.to_string(),
                key: SELF_UPDATE_LEASE_KEY.to_string(),
                holder_boot_id: holder_boot_id.clone(),
                ttl_ms: Some(clamped_ttl),
            };
            let b_acq = Arc::clone(&backend);
            let resp = tokio::task::spawn_blocking(move || b_acq.acquire_lease(&req))
                .await
                .map_err(|e| format!("lease acquire task failed: {e}"))?
                .map_err(|e| match e {
                    HttpStoreError::PreconditionFailed(msg)
                    | HttpStoreError::IdempotencyConflict(msg) => {
                        format!("409 Conflict (E_UPDATE_IN_PROGRESS): {msg}")
                    }
                    other => format!("failed acquiring {SELF_UPDATE_LEASE_ID}: {other}"),
                })?;

            let token = resp.lease.fencing_token;
            let renew_task = spawn_http_lease_renewer(
                Arc::clone(&backend),
                holder_boot_id.clone(),
                token,
                clamped_ttl,
                renew_interval,
                renew_stop.clone(),
            );
            return Ok(Self {
                _head_lock: head_lock,
                holder_boot_id,
                fencing_token: token,
                store_url: Some(url.to_string()),
                http_backend: Some(backend),
                renew_stop,
                renew_task: Some(renew_task),
            });
        }

        let store = open_local_store(layout).await?;
        let boot_copy = holder_boot_id.clone();
        let rec = tokio::task::spawn_blocking(move || {
            acquire_local_store_lease(&store, &boot_copy, clamped_ttl)
        })
        .await
        .map_err(|e| format!("local lease acquire task failed: {e}"))??;

        Ok(Self {
            _head_lock: head_lock,
            holder_boot_id,
            fencing_token: rec.fencing_token,
            store_url: None,
            http_backend: None,
            renew_stop,
            renew_task: None,
        })
    }

    pub fn holder_boot_id(&self) -> &str {
        &self.holder_boot_id
    }

    pub fn fencing_token(&self) -> u64 {
        self.fencing_token
    }

    /// Stops background HTTP renewal before `imp state --http` shuts down for swap,
    /// keeping `lease:system:self_update` held in `store.db` across the restart.
    pub async fn pause_renewal(&mut self) {
        self.renew_stop.cancel();
        if let Some(h) = self.renew_task.take() {
            let _ = h.await;
        }
        self.http_backend = None;
    }

    pub async fn release(
        mut self,
        layout: &SuperviseLayout,
        active_store_url: Option<&str>,
        auth_token: Option<&Zeroizing<String>>,
    ) -> Result<(), String> {
        self.renew_stop.cancel();
        if let Some(h) = self.renew_task.take() {
            let _ = h.await;
        }
        let target_url = active_store_url.or(self.store_url.as_deref());
        if let Some(url) = target_url {
            let backend = match self.http_backend.take() {
                Some(b) => b,
                None => connect_http_store(layout, url, auth_token).await?,
            };
            let req = LeaseReleaseRequest {
                namespace: SELF_UPDATE_LEASE_NAMESPACE.to_string(),
                key: SELF_UPDATE_LEASE_KEY.to_string(),
                holder_boot_id: self.holder_boot_id.clone(),
                fencing_token: self.fencing_token,
                complete: false,
            };
            let res = tokio::task::spawn_blocking(move || backend.release_lease(&req))
                .await
                .map_err(|e| format!("lease release task failed: {e}"))?;
            if let Err(e) = res {
                if !matches!(
                    e,
                    HttpStoreError::NotFound(_)
                        | HttpStoreError::PreconditionFailed(_)
                        | HttpStoreError::IdempotencyConflict(_)
                ) {
                    return Err(format!("failed releasing {SELF_UPDATE_LEASE_ID}: {e}"));
                }
            }
            return Ok(());
        }
        if layout.store_path.is_file() {
            let store = open_local_store(layout).await?;
            let boot = self.holder_boot_id.clone();
            let tok = self.fencing_token;
            tokio::task::spawn_blocking(move || release_local_store_lease(&store, &boot, tok))
                .await
                .map_err(|e| format!("local lease release task failed: {e}"))??;
        }
        Ok(())
    }
}

impl Drop for SelfUpdateLeaseGuard {
    fn drop(&mut self) {
        self.renew_stop.cancel();
    }
}

fn spawn_http_lease_renewer(
    backend: Arc<HttpStoreBackend>,
    holder_boot_id: String,
    fencing_token: u64,
    ttl_ms: i64,
    interval: Duration,
    stop: CancellationToken,
) -> JoinHandle<()> {
    let step = interval.max(Duration::from_millis(200));
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(step);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        tick.tick().await;
        loop {
            tokio::select! {
                biased;
                () = stop.cancelled() => break,
                _ = tick.tick() => {
                    let b = Arc::clone(&backend);
                    let req = LeaseRenewRequest {
                        namespace: SELF_UPDATE_LEASE_NAMESPACE.to_string(),
                        key: SELF_UPDATE_LEASE_KEY.to_string(),
                        holder_boot_id: holder_boot_id.clone(),
                        fencing_token,
                        ttl_ms: Some(ttl_ms),
                    };
                    let _ = tokio::task::spawn_blocking(move || b.renew_lease(&req)).await;
                }
            }
        }
    })
}

pub async fn read_self_update_lease_status(
    layout: &SuperviseLayout,
    store_url: Option<&str>,
    auth_token: Option<&Zeroizing<String>>,
) -> Result<Option<SelfUpdateLeaseSnapshot>, String> {
    let node_opt = if let Some(url) = store_url {
        let backend = connect_http_store(layout, url, auth_token).await?;
        let store = Store::from_backend_unhooked(backend);
        tokio::task::spawn_blocking(move || store.node_get(SELF_UPDATE_LEASE_ID))
            .await
            .map_err(|e| e.to_string())??
    } else if layout.store_path.is_file() {
        let store = open_local_store(layout).await?;
        tokio::task::spawn_blocking(move || store.node_get(SELF_UPDATE_LEASE_ID))
            .await
            .map_err(|e| e.to_string())??
    } else {
        None
    };
    let Some(node) = node_opt else {
        return Ok(None);
    };
    let rec: LeaseGraphNode = serde_json::from_value(node.body)
        .map_err(|e| format!("corrupt {SELF_UPDATE_LEASE_ID}: {e}"))?;
    let now_ms = now_epoch_ms() as i64;
    let held = !rec.holder_boot_id.is_empty() && now_ms < rec.expires_at_ms;
    Ok(Some(SelfUpdateLeaseSnapshot {
        held,
        holder_principal: held.then_some(rec.holder_principal),
        holder_boot_id: held.then_some(rec.holder_boot_id),
        fencing_token: Some(rec.fencing_token),
        expires_at_ms: held.then_some(rec.expires_at_ms),
    }))
}

async fn commit_maintenance_state(
    layout: &SuperviseLayout,
    store_url: Option<&str>,
    auth_token: Option<&Zeroizing<String>>,
    mode: &str,
    run_id: &str,
    target_slot: &str,
) -> Result<(), String> {
    let body = json!({
        "active": mode == "draining",
        "mode": mode,
        "run_id": run_id,
        "target_slot": target_slot,
        "started_at_ms": now_epoch_ms(),
    });
    let store = if let Some(url) = store_url {
        let b = connect_http_store(layout, url, auth_token).await?;
        Store::from_backend_unhooked(b)
    } else if layout.store_path.is_file() {
        open_local_store(layout).await?
    } else {
        return Ok(());
    };
    let caller_principal = if store_url.is_some() {
        SUPERVISE_OWNER_PRINCIPAL
    } else {
        DEFAULT_HUMAN_PRINCIPAL
    };
    tokio::task::spawn_blocking(move || {
        let caller = Caller::new(caller_principal);
        let existing = store.node_get(MAINTENANCE_NODE_ID)?;
        let (expected, op) = match existing {
            None => (
                0,
                CommitOp::PutNode {
                    id: Some(MAINTENANCE_NODE_ID.to_string()),
                    tags: vec!["state".to_string(), "maintenance".to_string()],
                    owner: caller_principal.to_string(),
                    body,
                },
            ),
            Some(node) => (
                node.version,
                CommitOp::PatchNode {
                    id: MAINTENANCE_NODE_ID.to_string(),
                    patch: body,
                    actor: caller_principal.to_string(),
                },
            ),
        };
        store
            .commit_as(
                &caller,
                &[Precondition::NodeVersion { id: MAINTENANCE_NODE_ID.to_string(), expected }],
                &[op],
            )
            .map(|_| ())
            .map_err(String::from)
    })
    .await
    .map_err(|e| format!("maintenance commit task failed: {e}"))?
}

/// Emits a deterministic `InboxNode` (`attention:stalled`, `blocked_kind: "update_rolled_back"`,
/// tag `update_rolled_back`, `payload["attention"] = "attention:update_rolled_back"`) explaining
/// an automatic rollback to `slots/lkg` with all secrets scrubbed (`INV-UPD-07`).
pub async fn emit_rollback_inbox_node(
    layout: &SuperviseLayout,
    store_url: Option<&str>,
    auth_token: Option<&Zeroizing<String>>,
    run_id: &str,
    failed_slot: &str,
    restored_slot: &str,
    reason: &str,
) -> Result<String, String> {
    let scrubbed_reason = sanitize_version_text(reason, 240)
        .unwrap_or_else(|| scrub_update_log_line(reason));
    let store = if let Some(url) = store_url {
        let b = connect_http_store(layout, url, auth_token).await?;
        Store::from_backend_unhooked(b)
    } else {
        open_local_store(layout).await?
    };
    let caller_principal = if store_url.is_some() {
        SUPERVISE_OWNER_PRINCIPAL
    } else {
        DEFAULT_HUMAN_PRINCIPAL
    };
    let run_id = run_id.to_string();
    let failed_slot = failed_slot.to_string();
    let restored_slot = restored_slot.to_string();
    tokio::task::spawn_blocking(move || {
        let existing: Vec<String> = store
            .node_query(NodeQuery { any_tags: vec![INBOX_NODE_KIND.into()], ..Default::default() })?
            .into_iter()
            .map(|n| n.id)
            .collect();
        let node_id = next_numbered_id("inbox_update_rollback", existing.iter().map(String::as_str));
        let mut inbox = InboxNode {
            inbox_kind: InboxItemKind::Digest,
            status: InboxItemStatus::Pending,
            attention_reason: AttentionReason::Stalled,
            blocked_kind: UPDATE_ROLLED_BACK_TAG.to_string(),
            payload: Default::default(),
        };
        inbox.payload.insert("attention".into(), json!(UPDATE_ROLLED_BACK_ATTENTION));
        inbox.payload.insert("title".into(), json!(format!("Self-update rolled back to {restored_slot}")));
        inbox.payload.insert("run_id".into(), json!(run_id));
        inbox.payload.insert("failed_slot".into(), json!(failed_slot));
        inbox.payload.insert("restored_slot".into(), json!(restored_slot));
        inbox.payload.insert("reason".into(), json!(scrubbed_reason));
        inbox.payload.insert("quarantined".into(), json!(true));
        inbox.payload.insert("created_at".into(), json!(now_epoch_ms() as i64));
        let body = inbox.to_body()?;
        let tags = vec![
            INBOX_NODE_KIND.to_string(),
            InboxItemStatus::Pending.status_tag().to_string(),
            AttentionReason::Stalled.to_tag(),
            UPDATE_ROLLED_BACK_TAG.to_string(),
            UPDATE_ROLLED_BACK_ATTENTION.to_string(),
        ];
        let caller = Caller::new(caller_principal);
        store
            .commit_as(
                &caller,
                &[Precondition::NodeVersion { id: node_id.clone(), expected: 0 }],
                &[
                    CommitOp::PutNode {
                        id: Some(node_id.clone()),
                        tags,
                        owner: caller_principal.to_string(),
                        body: body.clone(),
                    },
                    CommitOp::EmitEvent {
                        kind: "update.rolled_back".to_string(),
                        actor: caller_principal.to_string(),
                        target: node_id.clone(),
                        payload: body,
                    },
                ],
            )
            .map_err(String::from)?;
        Ok(node_id)
    })
    .await
    .map_err(|e| format!("emit rollback inbox task failed: {e}"))?
}

/// Verified pre-swap staging + canary + backup bundle ready for `Draining -> Stopping -> Swapping`.
pub struct PreparedSelfUpdate {
    pub run_id: String,
    pub slot_id: String,
    pub staged: StagedSlotReport,
    pub backup_path: Option<PathBuf>,
    pub lease_guard: SelfUpdateLeaseGuard,
    pub steps: Vec<StepTiming>,
    pub build_profile: Option<String>,
}

/// Runs Phases 1–4 (Lock/Lease -> Isolated Staging -> Canary Gate -> Pre-Swap SQLite Backup)
/// completely non-disruptively while the live triad continues serving at full speed (`INV-UPD-02`).
pub async fn prepare_self_update(
    layout: &SuperviseLayout,
    opts: &SelfUpdateOpts,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<PreparedSelfUpdate, String> {
    let policy = resolve_and_enforce_upgrade_policy(layout, opts)?;
    let run_id = opts
        .run_id
        .as_deref()
        .map(validate_run_id)
        .transpose()?
        .unwrap_or_else(|| format!("run-{}", now_epoch_ms()));
    let slot_id = opts
        .slot_id
        .as_deref()
        .map(validate_slot_id)
        .transpose()?
        .unwrap_or_else(|| format!("slot-{}", now_epoch_ms()));

    let cur_slot = read_slot_symlink(&layout.current_slot_link())?;
    let lkg_slot = read_slot_symlink(&layout.lkg_slot_link())?;
    let lkg_prev_slot = read_slot_symlink(&layout.lkg_prev_slot_link())?;
    if [cur_slot.as_deref(), lkg_slot.as_deref(), lkg_prev_slot.as_deref()]
        .into_iter()
        .flatten()
        .any(|s| s == slot_id)
    {
        return Err(format!(
            "refusing slot '{slot_id}': collides with active/LKG slot symlink"
        ));
    }
    if !opts.force_quarantined && is_slot_quarantined(layout, &slot_id) {
        return Err(format!(
            "refusing quarantined slot '{slot_id}' (marked .failed); pass --force to override"
        ));
    }
    if layout.slots_dir.join(&slot_id).exists() {
        if !opts.force_quarantined {
            return Err(format!("target slot '{slot_id}' already exists"));
        }
        if !is_slot_quarantined(layout, &slot_id) {
            return Err(format!(
                "refusing to overwrite existing non-quarantined slot '{slot_id}'"
            ));
        }
    }

    emit_stage(
        progress_tx,
        &run_id,
        UpdateStageKind::AcquiringLock,
        Some(&slot_id),
        format!("acquiring HeadSyncLock and {SELF_UPDATE_LEASE_ID}"),
    );
    let lease_guard = SelfUpdateLeaseGuard::acquire(
        layout,
        &run_id,
        opts.store_url.as_deref(),
        opts.auth_token.as_ref(),
        opts.lease_ttl_ms,
        opts.lease_renew_interval,
    )
    .await?;

    let emitter = StepEmitter { tx: progress_tx, run_id: &run_id, slot_id: &slot_id };
    let staged_res = async {
        let staged_cand = stage_candidate_into_slot_timed(
            layout,
            &run_id,
            &slot_id,
            &opts.source,
            opts.build_timeout,
            opts.color_output,
            progress_tx,
        )
        .await?;
        let staging_dir = staged_cand.staging_dir;
        let mut steps = staged_cand.steps;
        let build_profile = staged_cand.build_profile;

        let canary_started =
            emitter.start(UpdateStageKind::Canary, "canary", "Verifying candidate canary");
        let canary_res = verify_staged_slot_canary(
            layout,
            &staging_dir,
            &run_id,
            &slot_id,
            CanaryCheckOpts {
                expected_version: opts.expected_version.as_deref(),
                expected_sha256: opts.expected_sha256.as_deref(),
                canary_timeout: opts.canary_timeout,
                skip_canary_http: opts.skip_canary_http,
            },
            progress_tx,
        )
        .await;
        let staged = match canary_res {
            Ok(s) => {
                steps.push(emitter.finish(
                    UpdateStageKind::Canary,
                    "canary",
                    "Verified candidate canary",
                    canary_started,
                    StepStatus::Ok,
                ));
                s
            }
            Err(e) => {
                steps.push(emitter.finish(
                    UpdateStageKind::Canary,
                    "canary",
                    "Verifying candidate canary",
                    canary_started,
                    StepStatus::Failed,
                ));
                cleanup_staging_slot_dir(&staging_dir);
                return Err(e);
            }
        };

        let pg_backup_opts = if policy.pre_migrate_backup && opts.pg_ddl_bump_pending != Some(false)
        {
            match opts.pg_backup_options.clone() {
                Some(explicit) => Some(explicit),
                None => match detect_postgres_pre_migrate_backup(layout) {
                    Ok(found) => found,
                    Err(e) => {
                        cleanup_staging_slot_dir(&staging_dir);
                        return Err(e);
                    }
                },
            }
        } else {
            None
        };

        let backup_path = if let Some(pg_opts) = pg_backup_opts {
            let backup_started =
                emitter.start(UpdateStageKind::BackingUp, "backup", "Backing up state");
            emit_stage(
                progress_tx,
                &run_id,
                UpdateStageKind::BackingUp,
                Some(&slot_id),
                format!("taking locked pre-migrate PostgreSQL backup for slot '{slot_id}'"),
            );
            let backup_res = async {
                ensure_private_dir_strict(&layout.backups_dir)
                    .map_err(|e| format!("pre-migrate backup dir failed: {e}"))?;
                tokio::task::spawn_blocking(move || run_postgres_pre_migrate_backup(&pg_opts))
                    .await
                    .map_err(|e| format!("pre-migrate PostgreSQL backup task failed: {e}"))
                    .and_then(|r| r)
                    .map_err(|e| format!("pre-migrate PostgreSQL backup aborted update: {e}"))
            }
            .await;
            match backup_res {
                Ok(r) => {
                    steps.push(emitter.finish(
                        UpdateStageKind::BackingUp,
                        "backup",
                        "Backed up state",
                        backup_started,
                        StepStatus::Ok,
                    ));
                    Some(r.dump_path)
                }
                Err(e) => {
                    steps.push(emitter.finish(
                        UpdateStageKind::BackingUp,
                        "backup",
                        "Backing up state",
                        backup_started,
                        StepStatus::Failed,
                    ));
                    cleanup_staging_slot_dir(&staging_dir);
                    return Err(e);
                }
            }
        } else if opts.backup_always && layout.store_path.is_file() {
            let backup_started =
                emitter.start(UpdateStageKind::BackingUp, "backup", "Backing up state");
            emit_stage(
                progress_tx,
                &run_id,
                UpdateStageKind::BackingUp,
                Some(&slot_id),
                format!("taking pre-swap SQLite VACUUM INTO backup for slot '{slot_id}'"),
            );
            let dst = layout.backups_dir.join(format!("store-pre-migrate-{slot_id}.db"));
            let backup_res = ensure_private_dir_strict(&layout.backups_dir)
                .map_err(|e| format!("pre-swap backup dir failed: {e}"))
                .and_then(|()| {
                    run_sqlite_backup(&layout.store_path, &dst)
                        .map_err(|e| format!("pre-swap SQLite backup aborted update: {e}"))
                });
            if let Err(e) = backup_res {
                steps.push(emitter.finish(
                    UpdateStageKind::BackingUp,
                    "backup",
                    "Backing up state",
                    backup_started,
                    StepStatus::Failed,
                ));
                cleanup_staging_slot_dir(&staging_dir);
                return Err(e);
            }
            steps.push(emitter.finish(
                UpdateStageKind::BackingUp,
                "backup",
                "Backed up state",
                backup_started,
                StepStatus::Ok,
            ));
            Some(dst)
        } else {
            None
        };

        Ok((staged, backup_path, steps, build_profile))
    }
    .await;

    match staged_res {
        Ok((staged, backup_path, steps, build_profile)) => Ok(PreparedSelfUpdate {
            run_id,
            slot_id,
            staged,
            backup_path,
            lease_guard,
            steps,
            build_profile,
        }),
        Err(e) => {
            emit_stage(progress_tx, &run_id, UpdateStageKind::Failed, Some(&slot_id), &e);
            let _ = lease_guard
                .release(layout, opts.store_url.as_deref(), opts.auth_token.as_ref())
                .await;
            Err(e)
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SoakGate {
    readyz_timeout: Duration,
    soak_duration: Duration,
    poll_interval: Duration,
}

pub(super) struct TriadUpdateCtx<'a> {
    pub(super) triad: &'a mut TriadChildren,
    pub(super) boot: &'a BootstrappedSecrets,
    pub(super) status_state: &'a Arc<Mutex<SupervisorStatusState>>,
    pub(super) live_store_url: &'a mut Option<String>,
}

async fn start_and_soak_triad(
    layout: &SuperviseLayout,
    imp_bin: &Path,
    boot: &BootstrappedSecrets,
    triad: &mut TriadChildren,
    status_state: &Arc<Mutex<SupervisorStatusState>>,
    gate: SoakGate,
) -> Result<(String, String), String> {
    let SoakGate { readyz_timeout, soak_duration, poll_interval } = gate;
    let (mut state_proc, store_url) =
        spawn_state_process(imp_bin, layout, Some(boot.ts_bridge_token.as_str()), 0)?;
    if let Err(e) = wait_for_readyz(&format!("{store_url}/readyz"), readyz_timeout, None, None).await {
        triad.state = Some(state_proc);
        triad.stop_all_reverse();
        return Err(format!("candidate imp state failed /readyz: {e}"));
    }
    state_proc.ready = true;
    triad.state = Some(state_proc);

    let (mut ui_proc, ui_url) = match spawn_ui_process(
        imp_bin,
        layout,
        &store_url,
        Some(boot.owner_token.as_str()),
        Some(boot.ts_bridge_token.as_str()),
        0,
    ) {
        Ok(v) => v,
        Err(e) => {
            triad.stop_all_reverse();
            return Err(format!("candidate imp ui spawn failed: {e}"));
        }
    };
    if let Err(e) = wait_for_readyz(&format!("{ui_url}/readyz"), readyz_timeout, None, None).await {
        triad.ui = Some(ui_proc);
        triad.stop_all_reverse();
        return Err(format!("candidate imp ui failed /readyz: {e}"));
    }
    ui_proc.ready = true;
    triad.ui = Some(ui_proc);

    let agent_proc = match spawn_agent_process(
        imp_bin,
        layout,
        &store_url,
        &boot.agent_token,
        0,
        Some(Arc::clone(&triad.setup_notify)),
    ) {
        Ok(a) => a,
        Err(e) => {
            triad.stop_all_reverse();
            return Err(format!("candidate imp agent failed startup: {e}"));
        }
    };
    triad.agent = Some(agent_proc);

    {
        let mut st = lock_or_recover(status_state);
        st.phase = "rehydrating".to_string();
        st.store_url = Some(store_url.clone());
        st.ui_url = Some(ui_url.clone());
        st.procs = triad.snapshots();
    }
    let _ = update_journal_phase(layout, UpdateJournalPhase::Rehydrating, None);

    if !soak_duration.is_zero() {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .map_err(|e| format!("soak HTTP client error: {e}"))?;
        let poll = poll_interval.max(Duration::from_millis(25));
        let deadline = Instant::now() + soak_duration;
        while Instant::now() < deadline {
            if let Some(ref mut c) = triad.state {
                if let Ok(Some(st)) = c.group.try_wait() {
                    triad.stop_all_reverse();
                    return Err(format!("candidate imp state exited during soak ({st})"));
                }
            }
            if let Some(ref mut c) = triad.ui {
                if let Ok(Some(st)) = c.group.try_wait() {
                    triad.stop_all_reverse();
                    return Err(format!("candidate imp ui exited during soak ({st})"));
                }
            }
            if let Some(ref mut c) = triad.agent {
                if let Ok(Some(st)) = c.group.try_wait() {
                    triad.stop_all_reverse();
                    return Err(format!("candidate imp agent exited during soak ({st})"));
                }
            }
            for probe in [format!("{store_url}/readyz"), format!("{ui_url}/readyz")] {
                let ok = client.get(&probe).send().await.is_ok_and(|r| r.status().is_success());
                if !ok {
                    triad.stop_all_reverse();
                    return Err(format!("candidate failed /readyz during soak at {probe}"));
                }
            }
            tokio::time::sleep(poll).await;
        }
    }

    Ok((store_url, ui_url))
}

/// Executes Phases 5–7 (`Draining -> Stopping -> Swapping -> Restarting -> Soaking` +
/// automatic `RollingBack` to `slots/lkg` on any startup, `/readyz`, or soak failure) against
/// a `TriadChildren` group.
pub(super) async fn apply_prepared_update_to_triad(
    layout: &SuperviseLayout,
    mut prepared: PreparedSelfUpdate,
    ctx: TriadUpdateCtx<'_>,
    opts: &SelfUpdateOpts,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<SelfUpdateOutcome, String> {
    let TriadUpdateCtx { triad, boot, status_state, live_store_url } = ctx;
    let run_id = prepared.run_id.clone();
    let slot_id = prepared.slot_id.clone();
    let mut steps = prepared.steps;
    let build_profile = prepared.build_profile;
    let emitter = StepEmitter { tx: progress_tx, run_id: &run_id, slot_id: &slot_id };
    let install_started = emitter.start(
        UpdateStageKind::Swapping,
        "install/reload",
        "Installing slot and reloading server",
    );

    emit_stage(
        progress_tx,
        &run_id,
        UpdateStageKind::Draining,
        Some(&slot_id),
        "entering system:maintenance draining mode",
    );
    let _ = commit_maintenance_state(
        layout,
        live_store_url.as_deref(),
        opts.auth_token.as_ref(),
        "draining",
        &run_id,
        &slot_id,
    )
    .await;
    tokio::time::sleep(DEFAULT_DRAIN_GRACE).await;
    prepared.lease_guard.pause_renewal().await;

    emit_stage(
        progress_tx,
        &run_id,
        UpdateStageKind::Stopping,
        Some(&slot_id),
        "stopping triad processes in reverse order (agent -> ui -> state)",
    );
    {
        let mut st = lock_or_recover(status_state);
        st.phase = "updating".to_string();
        st.procs.clear();
    }
    triad.stop_all_reverse();
    *live_store_url = None;

    emit_stage(
        progress_tx,
        &run_id,
        UpdateStageKind::Swapping,
        Some(&slot_id),
        format!("atomically promoting '{slot_id}' -> slots/current with LKG rotation"),
    );
    let promotion = match promote_slot_with_wal_opts(
        layout,
        &run_id,
        &prepared.staged.staging_dir,
        &slot_id,
        opts.force_quarantined,
    ) {
        Ok(p) => p,
        Err(e) => {
            cleanup_staging_slot_dir(&prepared.staged.staging_dir);
            let mut restored_store_url = None;
            if let Ok(prev_bin) = resolve_active_imp_binary(layout) {
                if let Ok((st_url, ui_url)) = start_and_soak_triad(
                    layout,
                    &prev_bin,
                    boot,
                    triad,
                    status_state,
                    SoakGate {
                        readyz_timeout: opts.readyz_timeout,
                        soak_duration: Duration::ZERO,
                        poll_interval: opts.soak_poll_interval,
                    },
                )
                .await
                {
                    *live_store_url = Some(st_url.clone());
                    let prev_active = read_slot_symlink(&layout.current_slot_link()).ok().flatten();
                    {
                        let mut st = lock_or_recover(status_state);
                        st.phase = "running".to_string();
                        st.active_slot = prev_active.clone();
                        st.store_url = Some(st_url.clone());
                        st.ui_url = Some(ui_url);
                        st.procs = triad.snapshots();
                    }
                    let _ = commit_maintenance_state(
                        layout,
                        Some(&st_url),
                        opts.auth_token.as_ref(),
                        "live",
                        &run_id,
                        prev_active.as_deref().unwrap_or("unknown"),
                    )
                    .await;
                    restored_store_url = Some(st_url);
                }
            }
            let _ = prepared
                .lease_guard
                .release(layout, restored_store_url.as_deref(), opts.auth_token.as_ref())
                .await;
            let _ = emitter.finish(
                UpdateStageKind::Failed,
                "install/reload",
                "Installing slot and reloading server",
                install_started,
                StepStatus::Failed,
            );
            return Err(e);
        }
    };
    let candidate_bin = layout.slots_dir.join(&slot_id).join("bin/imp");

    emit_stage(
        progress_tx,
        &run_id,
        UpdateStageKind::Restarting,
        Some(&slot_id),
        format!("restarting triad on candidate slot '{slot_id}' and gating /readyz + soak"),
    );
    match start_and_soak_triad(
        layout,
        &candidate_bin,
        boot,
        triad,
        status_state,
        SoakGate {
            readyz_timeout: opts.readyz_timeout,
            soak_duration: opts.soak_duration,
            poll_interval: opts.soak_poll_interval,
        },
    )
    .await
    {
        Ok((new_store_url, new_ui_url)) => {
            *live_store_url = Some(new_store_url.clone());
            {
                let mut st = lock_or_recover(status_state);
                st.phase = "running".to_string();
                st.active_slot = Some(slot_id.clone());
                st.store_url = Some(new_store_url.clone());
                st.ui_url = Some(new_ui_url.clone());
                st.procs = triad.snapshots();
            }
            let _ = commit_maintenance_state(
                layout,
                Some(&new_store_url),
                opts.auth_token.as_ref(),
                "live",
                &run_id,
                &slot_id,
            )
            .await;
            let _ = complete_update_journal(layout);
            let retain_slots = resolve_and_enforce_upgrade_policy(layout, opts)
                .map_or(DEFAULT_RETAIN_SLOTS, |p| p.retain_slots);
            match prune_retired_slots(layout, retain_slots) {
                Ok(pruned) if !pruned.is_empty() => {
                    emit_stage(
                        progress_tx,
                        &run_id,
                        UpdateStageKind::Complete,
                        Some(&slot_id),
                        format!(
                            "pruned retired slots (retain_slots={retain_slots}): {}",
                            pruned.join(", ")
                        ),
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    eprintln!(
                        "{}",
                        crate::cli::style::Theme::stderr()
                            .scoped_warning("imp upgrade", &format!("failed pruning retired slots: {e}"))
                    );
                }
            }
            let _ = prepared
                .lease_guard
                .release(layout, Some(&new_store_url), opts.auth_token.as_ref())
                .await;
            steps.push(emitter.finish(
                UpdateStageKind::Complete,
                "install/reload",
                "Installed slot and verified server",
                install_started,
                StepStatus::Ok,
            ));
            emit_stage(
                progress_tx,
                &run_id,
                UpdateStageKind::Complete,
                Some(&slot_id),
                format!("slot '{slot_id}' verified across /readyz + soak"),
            );
            Ok(SelfUpdateOutcome::Applied {
                run_id,
                new_slot: promotion.new_slot,
                prev_slot: promotion.prev_slot,
                lkg_slot: promotion.lkg_slot,
                backup_path: prepared.backup_path,
                store_url: new_store_url,
                ui_url: new_ui_url,
                steps,
                build_profile,
            })
        }
        Err(cause) => {
            steps.push(emitter.finish(
                UpdateStageKind::Failed,
                "install/reload",
                "Installing slot and reloading server",
                install_started,
                StepStatus::Failed,
            ));
            let rollback_started = emitter.start(
                UpdateStageKind::RollingBack,
                "rollback",
                "Rolling back to LKG slot",
            );
            let scrubbed_cause = scrub_update_log_line(&cause);
            emit_stage(
                progress_tx,
                &run_id,
                UpdateStageKind::RollingBack,
                Some(&slot_id),
                format!("candidate failed health/soak gate; rolling back to LKG: {scrubbed_cause}"),
            );
            let _ = update_journal_phase(layout, UpdateJournalPhase::RollingBack, Some(&scrubbed_cause));
            let fail_rollback = || {
                let _ = emitter.finish(
                    UpdateStageKind::Failed,
                    "rollback",
                    "Rolling back to LKG slot",
                    rollback_started,
                    StepStatus::Failed,
                );
            };
            let rb = match rollback_to_lkg(layout, Some(&slot_id), &scrubbed_cause) {
                Ok(r) => r,
                Err(e) => {
                    let _ = prepared
                        .lease_guard
                        .release(layout, None, opts.auth_token.as_ref())
                        .await;
                    fail_rollback();
                    return Err(e);
                }
            };
            let lkg_bin = match resolve_active_imp_binary(layout) {
                Ok(b) => b,
                Err(e) => {
                    let _ = prepared
                        .lease_guard
                        .release(layout, None, opts.auth_token.as_ref())
                        .await;
                    fail_rollback();
                    return Err(e);
                }
            };
            let (restored_store_url, restored_ui_url) = match start_and_soak_triad(
                layout,
                &lkg_bin,
                boot,
                triad,
                status_state,
                SoakGate {
                    readyz_timeout: opts.readyz_timeout,
                    soak_duration: Duration::ZERO,
                    poll_interval: opts.soak_poll_interval,
                },
            )
            .await
            {
                Ok(urls) => urls,
                Err(e) => {
                    let _ = prepared
                        .lease_guard
                        .release(layout, None, opts.auth_token.as_ref())
                        .await;
                    fail_rollback();
                    return Err(e);
                }
            };
            *live_store_url = Some(restored_store_url.clone());
            {
                let mut st = lock_or_recover(status_state);
                st.phase = "running".to_string();
                st.active_slot = Some(rb.restored_slot.clone());
                st.store_url = Some(restored_store_url.clone());
                st.ui_url = Some(restored_ui_url);
                st.procs = triad.snapshots();
            }
            let _ = commit_maintenance_state(
                layout,
                Some(&restored_store_url),
                opts.auth_token.as_ref(),
                "live",
                &run_id,
                &rb.restored_slot,
            )
            .await;
            let retain_slots = resolve_and_enforce_upgrade_policy(layout, opts)
                .map_or(DEFAULT_RETAIN_SLOTS, |p| p.retain_slots);
            if let Err(e) = prune_retired_slots_with_keep(
                layout,
                retain_slots,
                rb.quarantined_slot.as_deref(),
            ) {
                eprintln!(
                    "{}",
                    crate::cli::style::Theme::stderr().scoped_warning(
                        "imp upgrade",
                        &format!("failed pruning retired slots after rollback: {e}")
                    )
                );
            }
            let _ = prepared
                .lease_guard
                .release(layout, Some(&restored_store_url), opts.auth_token.as_ref())
                .await;
            let inbox_node_id = match emit_rollback_inbox_node(
                layout,
                Some(&restored_store_url),
                opts.auth_token.as_ref(),
                &run_id,
                &slot_id,
                &rb.restored_slot,
                &scrubbed_cause,
            )
            .await
            {
                Ok(id) => Some(id),
                Err(e) => {
                    eprintln!(
                        "{}",
                        crate::cli::style::Theme::stderr().scoped_warning(
                            "imp upgrade",
                            &format!("failed recording rollback InboxNode: {e}")
                        )
                    );
                    None
                }
            };

            steps.push(emitter.finish(
                UpdateStageKind::RollingBack,
                "rollback",
                "Rolled back to LKG slot",
                rollback_started,
                StepStatus::Ok,
            ));
            Ok(SelfUpdateOutcome::RolledBack {
                run_id,
                failed_slot: slot_id,
                restored_slot: rb.restored_slot,
                reason: scrubbed_cause,
                quarantined: rb.quarantined_slot.is_some(),
                inbox_node_id,
                steps,
            })
        }
    }
}

/// Canonical initial slot identifier seeded on first `imp up` (`INV-UPD-03`).
pub const INITIAL_SLOT_ID: &str = "slot-initial";

fn write_initial_slot_from(
    layout: &SuperviseLayout,
    slot_dir: &Path,
    exe: &Path,
    version: Option<String>,
) -> Result<(), String> {
    ensure_private_dir_strict(&layout.slots_dir)?;
    let dest_bin = slot_dir.join("bin/imp");
    copy_executable_0755(exe, &dest_bin)?;
    let sha = sha256_file_hex(&dest_bin)?;
    let _ = fs::remove_file(slot_dir.join(".failed"));
    write_slot_manifest(
        slot_dir,
        &SlotManifest {
            schema_version: 1,
            slot_id: INITIAL_SLOT_ID.to_string(),
            version,
            git_sha: None,
            bin_sha256: sha.clone(),
            created_at_ms: now_epoch_ms(),
            files: BTreeMap::from([("bin/imp".to_string(), sha)]),
        },
    )
}

/// Seeds `slots/slot-initial` from `candidate_exe` when `slots/current` is absent, and refreshes
/// `slots/slot-initial/bin/imp` atomically whenever `slots/current` still points to `slot-initial`
/// and `candidate_exe` (outside `layout.slots_dir`) has different byte contents — preventing a
/// stale `slot-initial` copy from shadowing manual `install.sh` or `cargo install` updates.
pub fn ensure_initial_slot_seeded_from(
    layout: &SuperviseLayout,
    candidate_exe: &Path,
) -> Result<String, String> {
    ensure_initial_slot_seeded_inner(layout, candidate_exe, None)
}

fn ensure_initial_slot_seeded_inner(
    layout: &SuperviseLayout,
    candidate_exe: &Path,
    version: Option<String>,
) -> Result<String, String> {
    if let Some(cur) = read_slot_symlink(&layout.current_slot_link())? {
        if cur != INITIAL_SLOT_ID {
            return Ok(cur);
        }
        let slot_dir = layout.slots_dir.join(INITIAL_SLOT_ID);
        let dest_bin = slot_dir.join("bin/imp");
        let canon_cand = fs::canonicalize(candidate_exe).ok();
        let canon_dest = fs::canonicalize(&dest_bin).ok();
        let cand_in_slots = super::slots::is_path_parent_inside_dir(candidate_exe, &layout.slots_dir)
            || canon_cand
                .as_deref()
                .is_some_and(|p| super::slots::is_path_parent_inside_dir(p, &layout.slots_dir));
        if !cand_in_slots && canon_cand.is_some() && canon_cand != canon_dest {
            let matches_existing = dest_bin.is_file()
                && super::slots::files_byte_equal(candidate_exe, &dest_bin).unwrap_or(false);
            if !matches_existing {
                write_initial_slot_from(layout, &slot_dir, candidate_exe, version)?;
            }
        }
        if read_slot_symlink(&layout.lkg_slot_link())?.is_none() {
            atomic_symlink_replace(Path::new(INITIAL_SLOT_ID), &layout.lkg_slot_link())?;
        }
        return Ok(cur);
    }
    let slot_dir = layout.slots_dir.join(INITIAL_SLOT_ID);
    write_initial_slot_from(layout, &slot_dir, candidate_exe, version)?;
    atomic_symlink_replace(Path::new(INITIAL_SLOT_ID), &layout.current_slot_link())?;
    if read_slot_symlink(&layout.lkg_slot_link())?.is_none() {
        atomic_symlink_replace(Path::new(INITIAL_SLOT_ID), &layout.lkg_slot_link())?;
    }
    Ok(INITIAL_SLOT_ID.to_string())
}

/// Seeds `slots/current` from `resolve_active_imp_binary` if no `current` symlink exists yet,
/// ensuring the very first update always has an LKG slot to roll back to (`INV-UPD-03`), and
/// refreshes `slot-initial` when `slots/current -> slot-initial` and `current_exe()` changed.
pub fn ensure_initial_slot_seeded(layout: &SuperviseLayout) -> Result<String, String> {
    if let Some(cur) = read_slot_symlink(&layout.current_slot_link())? {
        if cur != INITIAL_SLOT_ID {
            return Ok(cur);
        }
        let exe = std::env::current_exe()
            .map_err(|e| format!("failed to locate running imp binary: {e}"))?;
        return ensure_initial_slot_seeded_inner(
            layout,
            &exe,
            Some(crate::build_version().to_string()),
        );
    }
    let exe = resolve_active_imp_binary(layout)?;
    ensure_initial_slot_seeded_inner(layout, &exe, Some(crate::build_version().to_string()))
}

/// Derives a unique, validated `slot-sync-<rev>` identifier for promoting an externally built
/// binary (e.g. `head`-channel `install.sh --head`) without colliding with existing slots.
pub fn sync_slot_id_for_rev(
    layout: &SuperviseLayout,
    target_rev: Option<&str>,
    now_ms: u64,
) -> String {
    let raw = target_rev.map(str::trim).unwrap_or("");
    let slug: String = if raw.len() >= 12 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        raw[..12].to_ascii_lowercase()
    } else {
        raw.chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(32)
            .collect()
    };
    let base = if slug.is_empty() || slug.contains("..") {
        format!("slot-sync-{now_ms}")
    } else {
        let candidate = format!("slot-sync-{slug}");
        if validate_slot_id(&candidate).is_ok() {
            candidate
        } else {
            format!("slot-sync-{now_ms}")
        }
    };
    if !layout.slots_dir.join(&base).exists() {
        return base;
    }
    let stamped = format!("{base}-{now_ms}");
    if validate_slot_id(&stamped).is_ok() && !layout.slots_dir.join(&stamped).exists() {
        return stamped;
    }
    let seq = super::TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("slot-sync-{now_ms}-{seq}")
}

/// Returns `true` when `slots/current` exists and `candidate_exe` is a regular file living outside
/// `layout.slots_dir` (not a symlink into a slot) whose bytes differ from `slots/current/bin/imp`.
pub fn is_external_binary_drifted_from_current_slot(
    layout: &SuperviseLayout,
    candidate_exe: &Path,
) -> Result<bool, String> {
    let Some(cur) = read_slot_symlink(&layout.current_slot_link())? else {
        return Ok(false);
    };
    if !candidate_exe.is_file() {
        return Ok(false);
    }
    let Some(canon_cand) = fs::canonicalize(candidate_exe).ok() else {
        return Ok(false);
    };
    if super::slots::is_path_parent_inside_dir(candidate_exe, &layout.slots_dir)
        || super::slots::is_path_parent_inside_dir(&canon_cand, &layout.slots_dir)
    {
        return Ok(false);
    }
    let dest_bin = layout.slots_dir.join(cur).join("bin/imp");
    if fs::canonicalize(&dest_bin).ok().as_deref() == Some(canon_cand.as_path()) {
        return Ok(false);
    }
    if !dest_bin.is_file() {
        return Ok(true);
    }
    Ok(!super::slots::files_byte_equal(candidate_exe, &dest_bin).unwrap_or(false))
}

/// Syncs an externally built `candidate_exe` (outside `layout.slots_dir`) into the active slot
/// layout when `slots/current` already exists and differs byte-for-byte.
///
/// Refreshes `slot-initial` in place when `slots/current -> slot-initial`; when already promoted
/// to another slot (e.g. `slot-v0.0.2713`), stages and atomically promotes a new
/// `slot-sync-<rev>` slot via WAL so the prior slot remains intact as `slots/lkg` (`INV-UPD-03`).
/// Returns `Ok(None)` when `slots/current` is absent or already matches `candidate_exe`.
pub fn sync_active_slot_from_binary(
    layout: &SuperviseLayout,
    candidate_exe: &Path,
    target_rev: Option<&str>,
    retain_slots: usize,
) -> Result<Option<String>, String> {
    let Some(cur) = read_slot_symlink(&layout.current_slot_link())? else {
        return Ok(None);
    };
    if !is_external_binary_drifted_from_current_slot(layout, candidate_exe)? {
        return Ok(None);
    }
    if cur == INITIAL_SLOT_ID {
        let slot = ensure_initial_slot_seeded_from(layout, candidate_exe)?;
        return Ok(Some(slot));
    }
    let now_ms = now_epoch_ms();
    let seq = super::TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let run_id = format!("sync-{now_ms}-{seq}");
    let slot_id = sync_slot_id_for_rev(layout, target_rev, now_ms);
    let staging_dir = super::create_staging_slot_dir(layout, &run_id)?;
    let stage_and_promote = (|| -> Result<(), String> {
        let dest_bin = staging_dir.join("bin/imp");
        copy_executable_0755(candidate_exe, &dest_bin)?;
        let sha = sha256_file_hex(&dest_bin)?;
        let git_sha = target_rev
            .map(str::trim)
            .filter(|r| (7..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_string);
        write_slot_manifest(
            &staging_dir,
            &SlotManifest {
                schema_version: 1,
                slot_id: slot_id.clone(),
                version: None,
                git_sha,
                bin_sha256: sha.clone(),
                created_at_ms: now_ms,
                files: BTreeMap::from([("bin/imp".to_string(), sha)]),
            },
        )?;
        promote_slot_with_wal_opts(layout, &run_id, &staging_dir, &slot_id, false)?;
        complete_update_journal(layout)?;
        Ok(())
    })();
    if let Err(err) = stage_and_promote {
        cleanup_staging_slot_dir(&staging_dir);
        return Err(err);
    }
    let _ = prune_retired_slots(layout, retain_slots.max(1));
    Ok(Some(slot_id))
}

/// Standalone end-to-end `U3` self-update runner (bootstraps zero-config if needed, seeds
/// initial LKG slot if missing, runs `prepare_self_update`, swaps + starts + soaks triad,
/// and rolls back automatically on failure).
pub async fn run_standalone_self_update(
    layout: &SuperviseLayout,
    mut opts: SelfUpdateOpts,
    keep_running_triad: bool,
    progress_tx: Option<&mpsc::UnboundedSender<UpdateStageEvent>>,
) -> Result<SelfUpdateOutcome, String> {
    let _ = resolve_and_enforce_upgrade_policy(layout, &opts)?;
    let boot = super::bootstrap_zero_config(layout).await?;
    ensure_initial_slot_seeded(layout)?;
    if opts.auth_token.is_none() {
        opts.auth_token = Some(boot.owner_token.clone());
    }
    let prepared = prepare_self_update(layout, &opts, progress_tx).await?;
    let mut triad = TriadChildren::new();
    let active_slot = read_slot_symlink(&layout.current_slot_link()).ok().flatten();
    let status_state = Arc::new(Mutex::new(SupervisorStatusState::new(active_slot)));
    let mut live_store_url = opts.store_url.clone();
    let res = apply_prepared_update_to_triad(
        layout,
        prepared,
        TriadUpdateCtx {
            triad: &mut triad,
            boot: &boot,
            status_state: &status_state,
            live_store_url: &mut live_store_url,
        },
        &opts,
        progress_tx,
    )
    .await;
    if !keep_running_triad {
        triad.stop_all_reverse();
    }
    res
}

pub async fn build_upgrade_status_snapshot(
    layout: &SuperviseLayout,
    store_url: Option<&str>,
    auth_token: Option<&Zeroizing<String>>,
    supervisor_live: bool,
) -> Result<UpgradeStatusSnapshot, String> {
    let current_slot = read_slot_symlink(&layout.current_slot_link())?;
    let lkg_slot = read_slot_symlink(&layout.lkg_slot_link())?;
    let lkg_prev_slot = read_slot_symlink(&layout.lkg_prev_slot_link())?;
    let current_manifest = match current_slot.as_deref() {
        Some(s) => read_slot_manifest(&layout.slots_dir.join(s))?,
        None => None,
    };
    let update_journal = read_update_journal(&layout.update_journal_path)?;
    let hs: Option<HeadSyncActivity> = read_active_head_sync_lock(&layout.head_sync_lock_path);
    let lease = read_self_update_lease_status(layout, store_url, auth_token).await.ok().flatten();
    Ok(UpgradeStatusSnapshot {
        state_dir: layout.state_dir.clone(),
        current_slot,
        lkg_slot,
        lkg_prev_slot,
        quarantined_slots: list_quarantined_slots(layout),
        current_manifest,
        update_journal,
        head_sync_busy: hs.is_some(),
        head_sync_holder: hs.map(|a| a.holder),
        self_update_lease: lease,
        supervisor_live,
    })
}

//! Adversarial behavioral tests for `Cloud C4` (`specs/cloud.md` §5, §8 `INV-CLOUD-08..11` /
//! `T-CLOUD-08..11`): zero-`argv` credentials, secret-transfer policy, pure 7-section
//! `imp-state-parity-v1` SHA-256 digest, universal streaming mirror, out-of-band status,
//! atomic 8-step cutover, and lossless 1-command rollback.

mod support;

use impromptu_core::state::{
    jcs_encode_sql_val, jcs_encode_value, write_jcs_f64, ColSpec, ColType, CommitError, CommitMeta,
    CommitOp, CommitResult, Handle, IndexSpec, LeaseGraphNode, OpCompletion, OpReserveResult,
    ParityError, Precondition, SqlVal, StoreBackend, StoreFileAction, StoreFileResult, StoreRead,
    StoreReadResult, TableSpec, DEFAULT_HUMAN_PRINCIPAL, LEASE_NODE_TAG, OMITTED_ACTOR,
    PARITY_ALGORITHM_V1,
};
use impromptu_postgres_store::migrate::{
    load_migrate_manifest, open_postgres_driver_read_only, parse_endpoint_uri,
    passwordless_postgres_uri, read_backend_sync_meta, read_mirror_status, request_mirror_stop,
    run_mirror_follow, run_mirror_once, run_state_cutover, run_state_rollback,
    validate_provider_home_bundle, verify_mirror_status, DefaultMigrateHooks, EndpointKind,
    MigrateCutoverOptions, MigrateCutoverOutcome, MigrateHooks, MigrateRollbackMode,
    MigrateRollbackOptions, MigrationPhase, MirrorEndpoint, MirrorPhase, PendingSecretRef,
    PgBackupConfig, PgSnapshotStrategy, PostgresMirrorEndpoint, ReadyzProbe, SecretTransferHook,
    SecretTransferOutcome, SecretTransferRequest, SecretsMode, SnapshotArtifact, SnapshotKind,
    SqliteMirrorEndpoint, StoreMigratedEvent, StreamMirrorConfig, SwapKind, E_ALREADY_ROLLED_BACK,
    E_APPROVAL_REQUIRED, E_DRAIN_TIMEOUT, E_MIGRATION_IN_PROGRESS, E_NO_BLOBS_MIRROR_NO_CUTOVER,
    E_PARITY_MISMATCH, E_POST_PROMOTE_TARGET_UNREACHABLE, E_READYZ_FAILED,
    E_REDACTED_MIRROR_NO_CUTOVER, E_SAME_ENDPOINT, E_SECRET_TRANSFER_FAILED,
    E_SECRET_TRANSFER_UNAVAILABLE, E_SNAPSHOT_INTEGRITY, E_TARGET_ADVANCED_USE_FREEZE_REVERSE,
    EXIT_AUTH, EXIT_DRAIN_TIMEOUT, EXIT_PARITY_MISMATCH, EXIT_READYZ_FAILED, EXIT_USAGE,
    MAX_PROVIDER_AUTH_BUNDLE_BYTES, MIRROR_STATE_FILENAME, SELF_UPDATE_LEASE_ID,
    STATE_MIGRATE_LEASE_ID, SYSTEM_MAINTENANCE_NODE_ID,
};
use impromptu_postgres_store::{
    clear_read_only_fence, compute_store_parity, load_strict_mirror_env_file,
    read_mirror_fence_state, read_mirror_watermark, redact_endpoint_uri, CoordinatorFenceToken,
    CutoverConfigPatch, MirrorFenceState, MirrorOptions, MirrorReport, MirrorWatermark,
    ParityComputeOptions, PgDriver, PgValue, PostgresBackend, PostgresConfig,
    CUTOVER_CONFIG_BACKUP_FILENAME, CUTOVER_ENV_BACKUP_FILENAME, ENV_MIRROR_FROM_TOKEN,
    ENV_MIRROR_FROM_URL, ENV_MIRROR_TO_TOKEN, ENV_MIRROR_TO_URL, E_MIRROR_TARGET_CONFLICT,
    E_MIRROR_TARGET_READ_ONLY, E_SECRET_IN_ARGV, E_STORE_READ_ONLY_FENCED,
};
use impromptu_store::{
    MemoryBackend, RpcStoreBackend, Store, StoreOpenParams,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{open_fake_backend, FakePgDriver};
use tokio_util::sync::CancellationToken;

fn find_file_under(dir: &Path, name: &str, depth: usize) -> Option<PathBuf> {
    let cand = dir.join(name);
    if cand.is_file() {
        return Some(cand);
    }
    if depth == 0 {
        return None;
    }
    for ent in fs::read_dir(dir).ok()?.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if let Some(found) = find_file_under(&p, name, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn store_bin() -> PathBuf {
    let name = "impromptu-store";
    let exe = std::env::current_exe().ok();
    option_env!("CARGO_BIN_EXE_impromptu-store")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            exe.as_ref().and_then(|e| {
                e.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join(name))
                    .find(|p| p.is_file())
            })
        })
        .or_else(|| {
            std::env::var_os("TEST_SRCDIR")
                .and_then(|d| find_file_under(&PathBuf::from(d), name, 8))
        })
        .unwrap_or_else(|| panic!("could not locate test binary '{name}'"))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

fn write_mode(path: &Path, data: &[u8], mode: u32) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(path, data).unwrap();
    #[cfg(unix)]
    set_mode(path, mode);
    #[cfg(not(unix))]
    let _ = mode;
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn new_pg(scope: &str) -> (Arc<FakePgDriver>, Arc<PostgresBackend>) {
    static NEXT_PG_ID: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT_PG_ID.fetch_add(1, Ordering::Relaxed);
    let drv = Arc::new(FakePgDriver::new());
    let dsn = format!("postgres://imp@127.0.0.1:5432/imp_{id}?scope={scope}");
    let be = open_fake_backend(Arc::clone(&drv), &dsn).expect("open fake pg backend");
    (drv, be)
}

fn pg_ep(be: Arc<PostgresBackend>, uri: &str) -> PostgresMirrorEndpoint {
    PostgresMirrorEndpoint::new(be)
        .with_uri(EndpointKind::Postgres, uri)
        .with_snapshot_strategy(PgSnapshotStrategy::ExportNdjson {
            sqlite_store_bin: None,
        })
}

fn seed_sqlite_owner(path: &Path) {
    let out = std::process::Command::new(store_bin())
        .args(["seed-owner", "--dest"])
        .arg(path)
        .args(["--owner", DEFAULT_HUMAN_PRINCIPAL])
        .output()
        .unwrap();
    assert!(out.status.success(), "seed-owner failed: {}", String::from_utf8_lossy(&out.stderr));
}

fn open_sqlite_rw(path: &Path) -> Store {
    let be = RpcStoreBackend::connect_stdio(
        &store_bin(),
        &[],
        &[("IMP_STORE_TARGET", "")],
        StoreOpenParams {
            target: path.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .expect("open sqlite rw");
    Store::from_backend_unhooked(Arc::new(be))
}

fn read_maintenance_mode(be: &dyn StoreBackend) -> Option<String> {
    match be
        .read(StoreRead::Node {
            id: SYSTEM_MAINTENANCE_NODE_ID.to_string(),
        })
        .unwrap()
    {
        StoreReadResult::Node(Some(n)) => n
            .body
            .get("mode")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        _ => None,
    }
}

fn seed_rich_store(be: &dyn StoreBackend) {
    let t_all = TableSpec {
        name: "all_types".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::nullable("c_null", ColType::Text),
            ColSpec::new("c_bool", ColType::Bool),
            ColSpec::new("c_int", ColType::Int),
            ColSpec::new("c_real", ColType::Real),
            ColSpec::new("c_text", ColType::Text),
            ColSpec::new("c_blob", ColType::Blob),
            ColSpec::new("c_json", ColType::Json),
        ],
        indexes: vec![IndexSpec::new("idx_all_int", vec!["c_int".into()])],
        versioned: true,
    };
    let t_int = TableSpec {
        name: "int_items".into(),
        primary_key: "seq_id".into(),
        columns: vec![
            ColSpec::new("seq_id", ColType::Int),
            ColSpec::new("label", ColType::Text),
        ],
        indexes: vec![],
        versioned: false,
    };
    let t_empty = TableSpec {
        name: "empty_tbl".into(),
        primary_key: "k".into(),
        columns: vec![ColSpec::new("k", ColType::Text)],
        indexes: vec![],
        versioned: false,
    };
    be.ensure_table_spec(&t_all).unwrap();
    be.ensure_table_spec(&t_int).unwrap();
    be.ensure_table_spec(&t_empty).unwrap();

    let mut row1 = BTreeMap::new();
    row1.insert("id".into(), SqlVal::Text("r1".into()));
    row1.insert("c_null".into(), SqlVal::Null);
    row1.insert("c_bool".into(), SqlVal::Bool(true));
    row1.insert("c_int".into(), SqlVal::Int(i64::MAX));
    row1.insert("c_real".into(), SqlVal::Real(-0.0));
    row1.insert("c_text".into(), SqlVal::Text("b64:aGk=".into()));
    row1.insert("c_blob".into(), SqlVal::Blob(b"hi".to_vec()));
    row1.insert(
        "c_json".into(),
        SqlVal::Json(json!({"z": 1.0, "a": 9_007_199_254_740_993_i64, "\u{10000}": 1, "\u{E000}": 2})),
    );
    let mut row2 = BTreeMap::new();
    row2.insert("seq_id".into(), SqlVal::Int(-7));
    row2.insert("label".into(), SqlVal::Text("neg".into()));

    be.commit_with_meta(
        DEFAULT_HUMAN_PRINCIPAL,
        &[],
        &[
            CommitOp::PutNode {
                id: Some("ac:proto-1".into()),
                tags: vec!["ac.protocol".into(), "immutable".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"name": "review", "rev": 1}),
            },
            CommitOp::PutNode {
                id: Some("ac:move-1".into()),
                tags: vec!["ac.move".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"step": 1, "protocol": "ac:proto-1"}),
            },
            CommitOp::PutNode {
                id: Some("n:active".into()),
                tags: vec!["note".into(), "alpha".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"b": 1, "a": "hello", "big": 9_007_199_254_740_993_i64}),
            },
            CommitOp::PutNode {
                id: Some("n:tombstone".into()),
                tags: vec!["note".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"bye": true}),
            },
            CommitOp::PutNode {
                id: Some("policy:rbac".into()),
                tags: vec!["policy".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"enabled": false}),
            },
            CommitOp::PutEdge {
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                src: "ac:move-1".into(),
                dst: Handle::Node("ac:proto-1".into()),
                kind: Some("follows".into()),
            },
            CommitOp::TablePut {
                table: "all_types".into(),
                pk: SqlVal::Text("r1".into()),
                values: row1,
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                silent: false,
            },
            CommitOp::TablePut {
                table: "int_items".into(),
                pk: SqlVal::Int(-7),
                values: row2,
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                silent: false,
            },
        ],
        &CommitMeta::default(),
    )
    .unwrap();

    be.commit_with_meta(
        DEFAULT_HUMAN_PRINCIPAL,
        &[],
        &[CommitOp::DeleteNode {
            id: "n:tombstone".into(),
            actor: DEFAULT_HUMAN_PRINCIPAL.into(),
        }],
        &CommitMeta::default(),
    )
    .unwrap();

    // Compact early events so events_floor_seq > 0.
    let _ = be.prune_events_through(2).unwrap();

    for i in 0..16 {
        let data = format!("blob-payload-{i:02}-{}", "x".repeat(i * 3 + 1)).into_bytes();
        be.file_action(
            &format!("blobs/b{i:02}.bin"),
            StoreFileAction::Write {
                data,
                overwrite: true,
            },
        )
        .unwrap();
    }
}

struct MemorySourceEndpoint {
    be: Arc<MemoryBackend>,
    uri: String,
}

impl MirrorEndpoint for MemorySourceEndpoint {
    fn kind(&self) -> EndpointKind {
        EndpointKind::Sqlite
    }
    fn redacted_uri(&self) -> &str {
        &self.uri
    }
    fn backend(&self) -> Result<Arc<dyn StoreBackend>, String> {
        Ok(Arc::clone(&self.be) as Arc<dyn StoreBackend>)
    }
    fn read_watermark(&self) -> Result<Option<MirrorWatermark>, String> {
        Ok(None)
    }
    fn read_fence_state(&self) -> Result<MirrorFenceState, String> {
        Ok(MirrorFenceState::default())
    }
    fn set_replica_mode(&self, _ro: bool) -> Result<(), String> {
        Err("read-only memory source".into())
    }
    fn engage_read_only_fence(
        &self,
        _t: &CoordinatorFenceToken,
        _m: Option<&str>,
    ) -> Result<u64, String> {
        Err("read-only memory source".into())
    }
    fn clear_read_only_fence(&self, _t: &CoordinatorFenceToken) -> Result<(), String> {
        Err("read-only memory source".into())
    }
    fn commit_coordinator(
        &self,
        _t: &CoordinatorFenceToken,
        _c: &str,
        _p: &[Precondition],
        _o: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        Err(CommitError::Backend("read-only memory source".into()))
    }
    fn mirror_from(&self, _s: &dyn MirrorEndpoint, _o: &MirrorOptions) -> Result<MirrorReport, String> {
        Err("read-only memory source".into())
    }
    fn capture_snapshot(&self, _d: &Path) -> Result<SnapshotArtifact, String> {
        Err("read-only memory source".into())
    }
    fn restore_snapshot(&self, _d: &Path, _a: &SnapshotArtifact) -> Result<u64, String> {
        Err("read-only memory source".into())
    }
}

struct RecordingSecretHook {
    dest_dir: PathBuf,
    calls: Mutex<Vec<SecretTransferRequest>>,
}

impl SecretTransferHook for RecordingSecretHook {
    fn transfer_and_verify(
        &self,
        req: &SecretTransferRequest,
    ) -> Result<SecretTransferOutcome, String> {
        self.calls.lock().unwrap().push(req.clone());
        let homes = req.provider_homes_dir.as_ref().unwrap();
        for f in &req.validated_provider_files {
            let bytes = fs::read(homes.join(&f.provider).join(&f.rel_path))
                .map_err(|e| e.to_string())?;
            let out = self.dest_dir.join(&f.provider).join(&f.rel_path);
            write_mode(&out, &bytes, 0o600);
        }
        Ok(SecretTransferOutcome {
            transferred_keys: req.secret_keys.clone(),
            transferred_providers: req.include_provider_auth.clone(),
            verified: true,
        })
    }
}

struct SecretHooks {
    hook: RecordingSecretHook,
}

impl MigrateHooks for SecretHooks {
    fn secret_transfer(&self) -> Option<&dyn SecretTransferHook> {
        Some(&self.hook)
    }
}

#[test]
fn t_cloud_08_zero_argv_secrets_env_file_and_secret_transfer_policy() {
    for bad in [
        "postgres://user:pw_secret@host:5432/db",
        "postgres://user@host:5432/db?password=pw_secret",
        "https://imp.example/?token=tok_secret",
        "https://imp.example/?%74oken=tok_secret",
        "https://imp.example/#access_token=tok_secret",
        "https://imp.example/?api_key=tok_secret",
        "postgres://u@pool:6543/db?direct_url=postgres%3A%2F%2Fu%3Apw_secret%40dir%3A5432%2Fdb",
    ] {
        let err = parse_endpoint_uri("--from", bad, "IMP_MIRROR_FROM_URL").unwrap_err();
        assert_eq!(err.exit_code, EXIT_USAGE, "{bad}: {err}");
        assert_eq!(err.code, E_SECRET_IN_ARGV, "{bad}: {err}");
        assert!(!err.message.contains("pw_secret") && !err.message.contains("tok_secret"));
        let red = redact_endpoint_uri(bad);
        assert!(!red.contains("pw_secret") && !red.contains("tok_secret"), "{red}");
    }

    // Plain HTTP allowed strictly on loopback.
    let non_loop = parse_endpoint_uri("--to", "http://imp.example:7700", "ENV").unwrap_err();
    assert_eq!(non_loop.exit_code, EXIT_USAGE);
    assert!(parse_endpoint_uri("--to", "http://127.0.0.1:7700", "ENV").unwrap().is_loopback_http);
    assert!(parse_endpoint_uri("--to", "http://[::1]:7700", "ENV").unwrap().is_loopback_http);
    assert_eq!(
        parse_endpoint_uri("--to", "https://imp.tailnet.ts.net/stores/main", "ENV")
            .unwrap()
            .kind,
        EndpointKind::Https
    );
    assert_eq!(
        parse_endpoint_uri("--from", "/tmp/store.db", "ENV")
            .unwrap()
            .kind,
        EndpointKind::Sqlite
    );

    let tmp = tempfile::tempdir().unwrap();
    let env_path = tmp.path().join("mirror.env");
    write_mode(
        &env_path,
        b"IMP_MIRROR_FROM_URL=postgres://u:s1@a/db\n\
          IMP_MIRROR_TO_URL=postgres://u:s2@b/db\n\
          IMP_MIRROR_FROM_TOKEN=ftok\n\
          IMP_MIRROR_TO_TOKEN=ttok\n\
          UNRELATED_SECRET=ignored\n",
        0o644,
    );
    #[cfg(unix)]
    assert!(load_strict_mirror_env_file(&env_path).is_err());
    #[cfg(unix)]
    set_mode(&env_path, 0o600);
    let parsed = load_strict_mirror_env_file(&env_path).unwrap();
    assert_eq!(parsed.get(ENV_MIRROR_FROM_TOKEN).unwrap(), "ftok");
    assert_eq!(parsed.get(ENV_MIRROR_TO_TOKEN).unwrap(), "ttok");
    assert!(parsed.contains_key(ENV_MIRROR_FROM_URL));
    assert!(parsed.contains_key(ENV_MIRROR_TO_URL));
    assert!(!parsed.contains_key("UNRELATED_SECRET"));

    // Provider-home validation: skips cache/logs/history, rejects symlink, 0644, > 256 KiB.
    let homes = tmp.path().join("provider-homes");
    write_mode(&homes.join("claude/credentials.json"), b"CLAUDE_OAUTH_SECRET_99", 0o600);
    write_mode(&homes.join("claude/cache/big.tmp"), &vec![b'x'; 300_000], 0o644);
    write_mode(&homes.join("codex/auth.json"), b"CODEX_OAUTH_SECRET_88", 0o600);
    let ok_files = validate_provider_home_bundle(&homes, "claude").unwrap();
    assert_eq!(ok_files.len(), 1);
    assert_eq!(ok_files[0].rel_path, "credentials.json");

    write_mode(
        &homes.join("gemini/huge.json"),
        &vec![b'a'; (MAX_PROVIDER_AUTH_BUNDLE_BYTES as usize) + 1],
        0o600,
    );
    assert_eq!(
        validate_provider_home_bundle(&homes, "gemini").unwrap_err().code,
        E_SECRET_TRANSFER_FAILED
    );
    #[cfg(unix)]
    {
        write_mode(&homes.join("agy/open.json"), b"x", 0o644);
        assert_eq!(
            validate_provider_home_bundle(&homes, "agy").unwrap_err().code,
            E_SECRET_TRANSFER_FAILED
        );
        std::os::unix::fs::symlink(
            homes.join("codex/auth.json"),
            homes.join("claude/evil_link"),
        )
        .unwrap();
    }

    // Cutover with --secrets=transfer and planted symlink fails closed & unfences source.
    let (_sd, src_be) = new_pg("s");
    let (_td, tgt_be) = new_pg("t");
    let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
    let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
    let run_dir = tmp.path().join("run");
    run_mirror_once(&src, &tgt, &StreamMirrorConfig::new(run_dir.clone())).unwrap();

    let dest_secrets = tmp.path().join("target-provider-homes");
    let hooks = SecretHooks {
        hook: RecordingSecretHook {
            dest_dir: dest_secrets.clone(),
            calls: Mutex::new(Vec::new()),
        },
    };
    #[cfg(unix)]
    {
        let mut opts = MigrateCutoverOptions::new(run_dir.clone(), tmp.path().join("bk-sym"));
        opts.confirmed = true;
        opts.secrets_mode = SecretsMode::Transfer;
        opts.secret_keys = vec!["ANTHROPIC_API_KEY".into()];
        opts.include_provider_auth = vec!["claude".into()];
        opts.provider_homes_dir = Some(homes.clone());
        let err = run_state_cutover(&src, &tgt, &opts, &hooks).unwrap_err();
        assert_eq!(err.code, E_SECRET_TRANSFER_FAILED);
        assert_eq!(read_maintenance_mode(src_be.as_ref()).as_deref(), Some("live"));
        assert!(!read_mirror_fence_state(&src_be).unwrap().is_read_only_fenced());
        assert!(hooks.hook.calls.lock().unwrap().is_empty());
        fs::remove_file(homes.join("claude/evil_link")).unwrap();
    }

    // Without C3 hook wired, --secrets=transfer fails closed in Preflight (before draining).
    let head_before_no_hook = src.sync_meta().unwrap().head_seq;
    let mut opts_no_hook = MigrateCutoverOptions::new(run_dir.clone(), tmp.path().join("bk-nohook"));
    opts_no_hook.confirmed = true;
    opts_no_hook.secrets_mode = SecretsMode::Transfer;
    opts_no_hook.secret_keys = vec!["ANTHROPIC_API_KEY".into()];
    let err = run_state_cutover(&src, &tgt, &opts_no_hook, &DefaultMigrateHooks).unwrap_err();
    assert_eq!(err.code, E_SECRET_TRANSFER_UNAVAILABLE);
    assert_eq!(src.sync_meta().unwrap().head_seq, head_before_no_hook);
    assert!(matches!(
        read_maintenance_mode(src_be.as_ref()).as_deref(),
        None | Some("live")
    ));

    // With hook wired, ONLY selected key + claude OAuth transfer (0600); 0 plaintext in manifest.
    let mut opts_ok = MigrateCutoverOptions::new(run_dir.clone(), tmp.path().join("bk-ok"));
    opts_ok.confirmed = true;
    opts_ok.secrets_mode = SecretsMode::Transfer;
    opts_ok.secret_keys = vec!["ANTHROPIC_API_KEY".into()];
    opts_ok.include_provider_auth = vec!["claude".into()];
    opts_ok.provider_homes_dir = Some(homes.clone());
    let MigrateCutoverOutcome::Committed(rep) =
        run_state_cutover(&src, &tgt, &opts_ok, &hooks).unwrap()
    else {
        panic!("expected committed");
    };
    let st = rep.secret_transfer.unwrap();
    assert_eq!(st.transferred_keys, vec!["ANTHROPIC_API_KEY"]);
    assert_eq!(st.transferred_providers, vec!["claude"]);
    assert!(dest_secrets.join("claude/credentials.json").is_file());
    assert!(!dest_secrets.join("codex").exists());
    assert!(homes.join("claude/credentials.json").is_file(), "source kept");
    #[cfg(unix)]
    {
        assert_eq!(file_mode(&dest_secrets.join("claude/credentials.json")), 0o600);
        assert_eq!(file_mode(Path::new(&rep.manifest_path)), 0o600);
        assert_eq!(file_mode(Path::new(&rep.backup_dir)), 0o700);
    }
    let mraw = fs::read_to_string(&rep.manifest_path).unwrap();
    assert!(!mraw.contains("CLAUDE_OAUTH_SECRET_99"));

    // Default --secrets=skip transfers 0 secrets and reports key names only.
    let (_sd2, src2_be) = new_pg("s2");
    let (_td2, tgt2_be) = new_pg("t2");
    let src2 = pg_ep(src2_be, "postgres://imp@src2/db");
    let tgt2 = pg_ep(tgt2_be, "postgres://imp@tgt2/db");
    let run2 = tmp.path().join("run2");
    let mut opts_skip = MigrateCutoverOptions::new(run2, tmp.path().join("bk-skip"));
    opts_skip.confirmed = true;
    opts_skip.pending_secrets = vec![PendingSecretRef {
        scope: "global".into(),
        key: "OPENAI_API_KEY".into(),
        provider: Some("codex".into()),
    }];
    opts_skip.pending_provider_logins = vec!["claude".into()];
    let before_calls = hooks.hook.calls.lock().unwrap().len();
    let MigrateCutoverOutcome::Committed(rep_skip) =
        run_state_cutover(&src2, &tgt2, &opts_skip, &hooks).unwrap()
    else {
        panic!("expected committed");
    };
    assert_eq!(hooks.hook.calls.lock().unwrap().len(), before_calls);
    assert_eq!(rep_skip.pending_secrets[0].key, "OPENAI_API_KEY");
    assert_eq!(rep_skip.pending_provider_logins, vec!["claude"]);
}

fn exec_pg(drv: &FakePgDriver, sql: &str, params: &[PgValue]) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(drv.execute(sql, params)).unwrap();
}

#[test]
fn t_cloud_09_parity_injectivity_and_cross_store_mirror_convergence() {
    // Pure parity JCS + 7-variant SqlVal injectivity (also executed in integration test runners).
    let mut encoded = BTreeSet::new();
    for v in [
        SqlVal::Null,
        SqlVal::Bool(true),
        SqlVal::Int(1),
        SqlVal::Int(i64::MAX),
        SqlVal::Int(i64::MAX - 1),
        SqlVal::Real(1.0),
        SqlVal::Text("1".into()),
        SqlVal::Text("b64:aGk=".into()),
        SqlVal::Blob(b"hi".to_vec()),
        SqlVal::Json(json!(1)),
    ] {
        assert!(encoded.insert(jcs_encode_sql_val(&v).unwrap()));
    }
    assert_eq!(
        jcs_encode_value(&json!({"\u{E000}": 2, "\u{10000}": 1})).unwrap(),
        "{\"\u{10000}\":1,\"\u{E000}\":2}"
    );
    assert_eq!(jcs_encode_value(&json!(u64::MAX)).unwrap(), "18446744073709551615");
    assert_eq!(jcs_encode_value(&json!(1)).unwrap(), jcs_encode_value(&json!(1.0)).unwrap());
    let mut buf = String::new();
    assert_eq!(write_jcs_f64(f64::NAN, &mut buf), Err(ParityError::NonFiniteFloat));

    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("src/store.db");
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    {
        seed_sqlite_owner(&db_path);
        let sq = open_sqlite_rw(&db_path);
        seed_rich_store(sq.backend().as_ref());
    }

    // 1. SQLite -> PG mirror with out-of-band status & zero self-bumping head_seq.
    let sq_ep = SqliteMirrorEndpoint::new(db_path.clone())
        .with_sqlite_bin(Some(store_bin()))
        .with_read_only_source(true);
    let (pg1_drv, pg1_be) = new_pg("default");
    let pg1_ep = pg_ep(Arc::clone(&pg1_be), "postgres://imp@pg1:5432/imp");
    let src_head_before = sq_ep.sync_meta().unwrap().head_seq;
    assert!(sq_ep.sync_meta().unwrap().events_floor_seq >= 2);

    let run_dir = tmp.path().join("run");
    let mut cfg = StreamMirrorConfig::new(run_dir.clone());
    cfg.batch_size = 3;
    let status = run_mirror_once(&sq_ep, &pg1_ep, &cfg).unwrap();
    assert_eq!(status.phase, MirrorPhase::CaughtUp);
    assert_eq!(status.lag_events, 0);
    assert_eq!(status.lag_ms, 0);
    assert!(status.bytes_synced > 0);
    assert!(status.cutover_eligible, "{status:#?}");
    let parity = status.parity.as_ref().unwrap();
    assert_eq!(parity.algorithm, PARITY_ALGORITHM_V1);
    assert!(parity.matched, "mismatches: {:?}", parity.mismatch_sections);
    assert_eq!(parity.verified_at_seq, src_head_before);
    assert_eq!(status.counts.blobs, 16);
    assert_eq!(status.counts.deleted_nodes, 1);
    assert_eq!(status.counts.policy_nodes, 1);
    assert_eq!(status.counts.ac_protocol_nodes, 1);
    assert_eq!(status.counts.tables, 4);
    #[cfg(unix)]
    assert_eq!(file_mode(&run_dir.join(MIRROR_STATE_FILENAME)), 0o600);

    // Repeated --status & --verify-digest polls never bump head_seq.
    for _ in 0..3 {
        let s = read_mirror_status(&run_dir, Some(&status.mirror_id))
            .unwrap()
            .unwrap();
        assert_eq!(s.source.head_seq, src_head_before);
        let v = verify_mirror_status(&sq_ep, &pg1_ep, &run_dir, Some(&status.mirror_id), 4).unwrap();
        assert!(v.cutover_eligible && v.lag_events == 0);
    }
    assert_eq!(sq_ep.sync_meta().unwrap().head_seq, src_head_before);
    assert_eq!(pg1_ep.sync_meta().unwrap().head_seq, src_head_before);

    // Direct client writes to replica target rejected with 409 E_MIRROR_TARGET_READ_ONLY.
    let werr = pg1_be
        .commit(
            &[],
            &[CommitOp::EmitEvent {
                kind: "rogue".into(),
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                target: "n:active".into(),
                payload: json!({}),
            }],
        )
        .unwrap_err();
    assert!(
        matches!(werr, CommitError::PreconditionFailed(ref m) if m.contains(E_MIRROR_TARGET_READ_ONLY)),
        "{werr:?}"
    );
    let berr = pg1_be
        .file_action(
            "blobs/rogue.bin",
            StoreFileAction::Write {
                data: b"x".to_vec(),
                overwrite: true,
            },
        )
        .unwrap_err();
    assert!(berr.contains(E_MIRROR_TARGET_READ_ONLY), "{berr}");

    // 2. Memory -> PG parity convergence.
    let mem = Arc::new(MemoryBackend::new());
    seed_rich_store(mem.as_ref());
    let mem_ep = MemorySourceEndpoint {
        be: Arc::clone(&mem),
        uri: "sqlite:///mem/test.db".into(),
    };
    let (_mp_drv, mp_be) = new_pg("default");
    let mp_ep = pg_ep(mp_be, "postgres://imp@mp:5432/imp");
    let ms = run_mirror_once(&mem_ep, &mp_ep, &StreamMirrorConfig::new(tmp.path().join("run-mem")))
        .unwrap();
    assert!(ms.cutover_eligible && ms.parity.unwrap().matched);

    // 3. Conflict fencing on redact_secrets / include_blobs / source_store_uid + reset_target.
    let mut bad_cfg = cfg.clone();
    bad_cfg.redact_secrets = true;
    assert_eq!(
        run_mirror_once(&sq_ep, &pg1_ep, &bad_cfg).unwrap_err().code,
        E_MIRROR_TARGET_CONFLICT
    );
    let mut bad_cfg = cfg.clone();
    bad_cfg.include_blobs = false;
    assert_eq!(
        run_mirror_once(&sq_ep, &pg1_ep, &bad_cfg).unwrap_err().code,
        E_MIRROR_TARGET_CONFLICT
    );
    assert_eq!(
        run_mirror_once(&mem_ep, &pg1_ep, &cfg).unwrap_err().code,
        E_MIRROR_TARGET_CONFLICT
    );

    // 4. PG -> PG mid-snapshot crash + idempotent resume + op_dedupe replication.
    pg1_ep.set_replica_mode(false).unwrap();
    let req_hash = sha256_hex(b"one-way-op");
    assert_eq!(
        pg1_be
            .reserve_op(DEFAULT_HUMAN_PRINCIPAL, "op-1", "boot-1", &req_hash)
            .unwrap(),
        OpReserveResult::Reserved
    );
    pg1_be
        .complete_op(
            DEFAULT_HUMAN_PRINCIPAL,
            "op-1",
            "boot-1",
            OpCompletion::Committed {
                seq: Some(src_head_before),
                outcome: json!({"ok": true}),
            },
        )
        .unwrap();

    let (pg2_drv, pg2_be) = new_pg("default");
    let pg2_ep = pg_ep(Arc::clone(&pg2_be), "postgres://imp@pg2:5432/imp");
    pg2_drv.fail_next_statements_query_error(
        "INSERT INTO \"public\".\"edges\"",
        1,
        "simulated mid-snapshot crash",
    );
    let run_pg2 = tmp.path().join("run-pg2");
    assert!(run_mirror_once(&pg1_ep, &pg2_ep, &StreamMirrorConfig::new(run_pg2.clone())).is_err());
    let partial_wm = read_mirror_watermark(&pg2_be).unwrap().expect("v2 checkpoint");
    assert_eq!(partial_wm.schema_version, 2);
    assert!(!partial_wm.snapshot_complete);
    assert!(read_mirror_fence_state(&pg2_be).unwrap().is_replica_read_only());

    let resumed = run_mirror_once(&pg1_ep, &pg2_ep, &StreamMirrorConfig::new(run_pg2.clone())).unwrap();
    assert!(resumed.cutover_eligible && resumed.parity.unwrap().matched);
    assert!(read_mirror_watermark(&pg2_be).unwrap().unwrap().snapshot_complete);
    assert!(pg2_be
        .op_status(DEFAULT_HUMAN_PRINCIPAL, "op-1", "boot-2")
        .unwrap()
        .is_some());

    // 5. Independent 1-byte tamper in each of the 7 sections on target.
    let check_tamper = |tamper: &dyn Fn(&FakePgDriver), expected: &[&str]| {
        let (td, tb) = new_pg("default");
        let te = pg_ep(Arc::clone(&tb), "postgres://imp@tamper/db");
        let rdir = tempfile::tempdir().unwrap();
        run_mirror_once(&pg1_ep, &te, &StreamMirrorConfig::new(rdir.path().to_path_buf())).unwrap();
        tamper(&td);
        let sp = compute_store_parity(pg1_be.as_ref(), &ParityComputeOptions::default()).unwrap();
        let tp = compute_store_parity(tb.as_ref(), &ParityComputeOptions::default()).unwrap();
        let cmp = sp.digest.compare(&tp.digest, sp.sync_meta.head_seq, 0);
        assert!(!cmp.matched, "expected mismatch for {expected:?}");
        assert_eq!(cmp.mismatch_sections, expected, "wrong mismatch_sections");
    };

    check_tamper(
        &|d| {
            exec_pg(
                d,
                "INSERT INTO \"public\".\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (scope, id) DO UPDATE SET body = EXCLUDED.body",
                &[
                    PgValue::text("default"),
                    PgValue::text("n:active"),
                    PgValue::text_array(vec!["alpha".into(), "note".into()]),
                    PgValue::text(DEFAULT_HUMAN_PRINCIPAL),
                    PgValue::jsonb(json!({"b": 1, "a": "helln", "big": 9_007_199_254_740_993_i64})),
                    PgValue::int64(1),
                    PgValue::int64(1),
                    PgValue::bool(false),
                ],
            );
        },
        &["nodes"],
    );
    check_tamper(
        &|d| {
            exec_pg(
                d,
                "INSERT INTO \"public\".\"node_tag_index\" (scope, tag, node_id, source, created_at) \
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT (scope, tag, node_id) DO UPDATE SET source = EXCLUDED.source, created_at = EXCLUDED.created_at",
                &[
                    PgValue::text("default"),
                    PgValue::text("note"),
                    PgValue::text("n:active"),
                    PgValue::text("tampered"),
                    PgValue::int64(999),
                ],
            );
        },
        &["node_tags"],
    );
    check_tamper(
        &|d| {
            exec_pg(
                d,
                "INSERT INTO \"public\".\"edges\" (scope, src, dst, kind, created_at) \
                 VALUES ($1, $2, $3, $4, $5) ON CONFLICT (scope, src, dst, kind) DO UPDATE SET created_at = EXCLUDED.created_at",
                &[
                    PgValue::text("default"),
                    PgValue::text("ac:move-1"),
                    PgValue::text("node:ac:proto-1"),
                    PgValue::text("follows"),
                    PgValue::int64(999_999),
                ],
            );
        },
        &["edges"],
    );
    check_tamper(
        &|d| {
            exec_pg(
                d,
                "INSERT INTO \"public\".\"int_items\" (\"scope\", \"seq_id\", \"label\") \
                 VALUES ($1, $2, $3) ON CONFLICT (\"scope\", \"seq_id\") DO UPDATE SET \"label\" = EXCLUDED.\"label\"",
                &[
                    PgValue::text("default"),
                    PgValue::int64(-7),
                    PgValue::text("neh"),
                ],
            );
        },
        &["tables"],
    );
    // Blob silent bit-rot: flip 1 byte of `data` while keeping `sha256` metadata column identical!
    check_tamper(
        &|d| {
            let orig = b"blob-payload-00-x";
            let mut rotted = orig.to_vec();
            rotted[0] ^= 1;
            exec_pg(
                d,
                "INSERT INTO \"public\".\"blobs\" (scope, path, sha256, data, size_bytes, created_at, updated_at) \
                 VALUES ($1, $2, $3, $4, $5, $6, $6) ON CONFLICT (scope, path) DO UPDATE SET \
                 sha256 = EXCLUDED.sha256, data = EXCLUDED.data, size_bytes = EXCLUDED.size_bytes, updated_at = EXCLUDED.updated_at",
                &[
                    PgValue::text("default"),
                    PgValue::text("blobs/b00.bin"),
                    PgValue::text(sha256_hex(orig)),
                    PgValue::bytes(rotted),
                    PgValue::int64(orig.len() as i64),
                    PgValue::int64(1),
                ],
            );
        },
        &["blobs"],
    );
    check_tamper(
        &|d| {
            exec_pg(
                d,
                "INSERT INTO \"public\".\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (scope, id) DO UPDATE SET body = EXCLUDED.body",
                &[
                    PgValue::text("default"),
                    PgValue::text("policy:rbac"),
                    PgValue::text_array(vec!["policy".into()]),
                    PgValue::text(DEFAULT_HUMAN_PRINCIPAL),
                    PgValue::jsonb(json!({"enabled": true})),
                    PgValue::int64(1),
                    PgValue::int64(1),
                    PgValue::bool(false),
                ],
            );
        },
        &["nodes", "policy"],
    );
    check_tamper(
        &|d| {
            exec_pg(
                d,
                "INSERT INTO \"public\".\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (scope, id) DO UPDATE SET body = EXCLUDED.body",
                &[
                    PgValue::text("default"),
                    PgValue::text("ac:proto-1"),
                    PgValue::text_array(vec!["ac.protocol".into(), "immutable".into()]),
                    PgValue::text(DEFAULT_HUMAN_PRINCIPAL),
                    PgValue::jsonb(json!({"name": "review", "rev": 2})),
                    PgValue::int64(1),
                    PgValue::int64(1),
                    PgValue::bool(false),
                ],
            );
        },
        &["nodes", "ac_protocol"],
    );

    // 6. --follow live tail + graceful --stop preserving watermark.
    let cancel = CancellationToken::new();
    let follow_src = Arc::new(pg_ep(Arc::clone(&pg1_be), "postgres://imp@pg1:5432/imp"));
    let follow_tgt = Arc::new(pg_ep(Arc::clone(&pg2_be), "postgres://imp@pg2:5432/imp"));
    let mut fcfg = StreamMirrorConfig::new(run_pg2.clone());
    fcfg.poll_ms = 100;
    fcfg.mirror_id = Some("mir_follow".into());
    let fs_c = Arc::clone(&follow_src);
    let ft_c = Arc::clone(&follow_tgt);
    let cc = cancel.clone();
    let worker = std::thread::spawn(move || {
        run_mirror_follow(fs_c.as_ref(), ft_c.as_ref(), &fcfg, &cc, None)
    });
    let new_commit = pg1_be
        .commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[CommitOp::PutNode {
                id: Some("n:tailed".into()),
                tags: vec!["note".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"live": true}),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(st) = read_mirror_status(&run_pg2, Some("mir_follow")).unwrap() {
            if st.cutover_eligible && st.target.head_seq == new_commit.head_seq {
                break;
            }
        }
        assert!(Instant::now() < deadline, "follow did not catch up");
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = request_mirror_stop(&run_pg2, Some("mir_follow")).unwrap();
    let stopped = worker.join().unwrap().unwrap();
    assert_eq!(stopped.phase, MirrorPhase::Stopped);
    assert_eq!(
        read_mirror_watermark(&pg2_be).unwrap().unwrap().mirror_events_seq,
        new_commit.head_seq
    );

    // 7. reset_target wipes conflicting target cleanly.
    let mut reset_cfg = StreamMirrorConfig::new(tmp.path().join("run-reset"));
    reset_cfg.reset_target = true;
    let rs = run_mirror_once(&mem_ep, &pg1_ep, &reset_cfg).unwrap();
    assert!(rs.cutover_eligible && rs.parity.unwrap().matched);
    let _ = pg1_drv;
}

struct ParkingDrainHooks {
    park_on_drain: bool,
    fail_drain: bool,
    resumed: AtomicBool,
    migrated: Mutex<Vec<StoreMigratedEvent>>,
}

impl MigrateHooks for ParkingDrainHooks {
    fn wait_for_drain(
        &self,
        endpoint: &dyn MirrorEndpoint,
        _timeout_secs: u64,
        _run_id: &str,
    ) -> Result<(), String> {
        if self.fail_drain {
            return Err("turn refused to park".into());
        }
        if self.park_on_drain {
            let be = endpoint.backend()?;
            if let StoreReadResult::Node(Some(n)) = be.read(StoreRead::Node {
                id: "turn_checkpoint:t1".into(),
            })? {
                be.commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[Precondition::NodeVersion {
                        id: n.id.clone(),
                        expected: n.version,
                    }],
                    &[CommitOp::PatchNode {
                        id: n.id,
                        patch: json!({
                            "phase": "parked",
                            "park_reason": "state_migrate_drain",
                            "clean_shutdown": true,
                        }),
                        actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                    }],
                    &CommitMeta::default(),
                )
                .map_err(String::from)?;
            }
        }
        Ok(())
    }
    fn resume_source_turns(&self, _source: &dyn MirrorEndpoint) {
        self.resumed.store(true, Ordering::SeqCst);
    }
    fn on_store_migrated(&self, event: &StoreMigratedEvent) {
        self.migrated.lock().unwrap().push(event.clone());
    }
}

#[test]
fn t_cloud_10_atomic_cutover_guards_drain_fence_and_op_dedupe() {
    let tmp = tempfile::tempdir().unwrap();
    let (_sd, src_be) = new_pg("default");
    let (_td_red, tgt_red_be) = new_pg("default");
    let (_td_nb, tgt_nb_be) = new_pg("default");
    let (_td, tgt_be) = new_pg("default");

    src_be
        .commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("turn_checkpoint:t1".into()),
                    tags: vec!["turn_checkpoint".into()],
                    owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                    body: json!({"phase": "running", "crash_restarts": 0}),
                },
                CommitOp::PutNode {
                    id: Some("queued_input:q1".into()),
                    tags: vec!["queued_input".into(), "status:queued".into()],
                    owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                    body: json!({"text": "follow up"}),
                },
            ],
            &CommitMeta::default(),
        )
        .unwrap();
    let op_hash = sha256_hex(b"charge-once");
    src_be
        .reserve_op(DEFAULT_HUMAN_PRINCIPAL, "oneway-1", "boot-a", &op_hash)
        .unwrap();
    src_be
        .complete_op(
            DEFAULT_HUMAN_PRINCIPAL,
            "oneway-1",
            "boot-a",
            OpCompletion::Committed {
                seq: Some(1),
                outcome: json!({"charged": true}),
            },
        )
        .unwrap();

    let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
    let head0 = src.sync_meta().unwrap().head_seq;

    // (a) Redacted and --no-blobs mirrors rejected pre-drain without touching source head_seq.
    let run_red = tmp.path().join("run-red");
    let tgt_red = pg_ep(tgt_red_be, "postgres://imp@red/db");
    let mut rcfg = StreamMirrorConfig::new(run_red.clone());
    rcfg.redact_secrets = true;
    run_mirror_once(&src, &tgt_red, &rcfg).unwrap();
    let mut copts = MigrateCutoverOptions::new(run_red, tmp.path().join("bk-red"));
    assert_eq!(
        run_state_cutover(&src, &tgt_red, &copts, &DefaultMigrateHooks)
            .unwrap_err()
            .exit_code,
        EXIT_AUTH
    );
    assert_eq!(
        run_state_cutover(&src, &tgt_red, &copts, &DefaultMigrateHooks)
            .unwrap_err()
            .code,
        E_APPROVAL_REQUIRED
    );
    copts.confirmed = true;
    assert_eq!(
        run_state_cutover(&src, &tgt_red, &copts, &DefaultMigrateHooks)
            .unwrap_err()
            .code,
        E_REDACTED_MIRROR_NO_CUTOVER
    );

    let run_nb = tmp.path().join("run-nb");
    let tgt_nb = pg_ep(tgt_nb_be, "postgres://imp@nb/db");
    let mut nbcfg = StreamMirrorConfig::new(run_nb.clone());
    nbcfg.include_blobs = false;
    run_mirror_once(&src, &tgt_nb, &nbcfg).unwrap();
    let mut nbopts = MigrateCutoverOptions::new(run_nb, tmp.path().join("bk-nb"));
    nbopts.confirmed = true;
    assert_eq!(
        run_state_cutover(&src, &tgt_nb, &nbopts, &DefaultMigrateHooks)
            .unwrap_err()
            .code,
        E_NO_BLOBS_MIRROR_NO_CUTOVER
    );
    assert_eq!(src.sync_meta().unwrap().head_seq, head0);

    // Dry-run emits plan with zero state changes.
    let run_dir = tmp.path().join("run");
    let tgt = PostgresMirrorEndpoint::new(Arc::clone(&tgt_be))
        .with_uri(EndpointKind::Https, "https://imp.tailnet.ts.net")
        .with_snapshot_strategy(PgSnapshotStrategy::ExportNdjson {
            sqlite_store_bin: None,
        });
    run_mirror_once(&src, &tgt, &StreamMirrorConfig::new(run_dir.clone())).unwrap();
    let bk_dry = tmp.path().join("bk-dry");
    let mut dry_opts = MigrateCutoverOptions::new(run_dir.clone(), bk_dry.clone());
    dry_opts.dry_run = true;
    let MigrateCutoverOutcome::DryRun(plan) =
        run_state_cutover(&src, &tgt, &dry_opts, &DefaultMigrateHooks).unwrap()
    else {
        panic!("expected dry run");
    };
    assert_eq!(plan.active_turns, 1);
    assert!(!bk_dry.exists());
    assert_eq!(src.sync_meta().unwrap().head_seq, head0);

    // (b) Mutual exclusion with lease:system:self_update and lease:system:state_migrate.
    for lease_id in [SELF_UPDATE_LEASE_ID, STATE_MIGRATE_LEASE_ID] {
        let now = src_be.now_ms();
        let rec = LeaseGraphNode {
            holder_principal: DEFAULT_HUMAN_PRINCIPAL.into(),
            holder_boot_id: "other-boot".into(),
            fencing_token: 1,
            acquired_at_ms: now,
            expires_at_ms: now + 60_000,
            ttl_ms: 60_000,
            completed_at_ms: None,
        };
        src_be
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PutNode {
                    id: Some(lease_id.into()),
                    tags: vec![LEASE_NODE_TAG.into()],
                    owner: OMITTED_ACTOR.into(),
                    body: serde_json::to_value(&rec).unwrap(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        let mut opts = MigrateCutoverOptions::new(run_dir.clone(), tmp.path().join("bk-lock"));
        opts.confirmed = true;
        let err = run_state_cutover(&src, &tgt, &opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!(err.code, E_MIGRATION_IN_PROGRESS);
        assert!(err.message.contains("409"));
        // Expire lease for next check.
        src_be
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PatchNode {
                    id: lease_id.into(),
                    patch: json!({"holder_boot_id": "", "expires_at_ms": 0}),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
    }

    // Drain timeout -> exit 5, source restored live.
    let fail_hooks = ParkingDrainHooks {
        park_on_drain: false,
        fail_drain: true,
        resumed: AtomicBool::new(false),
        migrated: Mutex::new(Vec::new()),
    };
    let mut to_opts = MigrateCutoverOptions::new(run_dir.clone(), tmp.path().join("bk-timeout"));
    to_opts.confirmed = true;
    let err = run_state_cutover(&src, &tgt, &to_opts, &fail_hooks).unwrap_err();
    assert_eq!((err.code, err.exit_code), (E_DRAIN_TIMEOUT, EXIT_DRAIN_TIMEOUT));
    assert!(fail_hooks.resumed.load(Ordering::SeqCst));
    assert_eq!(read_maintenance_mode(src_be.as_ref()).as_deref(), Some("live"));

    // (c) Full live InstanceSwap cutover.
    let cfg_path = tmp.path().join("config.toml");
    write_mode(&cfg_path, b"[store]\nbackend = \"postgres\"\n", 0o600);
    let hooks = ParkingDrainHooks {
        park_on_drain: true,
        fail_drain: false,
        resumed: AtomicBool::new(false),
        migrated: Mutex::new(Vec::new()),
    };
    let mut opts = MigrateCutoverOptions::new(run_dir, tmp.path().join("bk-live"));
    opts.confirmed = true;
    opts.swap_kind = SwapKind::InstanceSwap;
    opts.config_path = Some(cfg_path.clone());
    let MigrateCutoverOutcome::Committed(rep) =
        run_state_cutover(&src, &tgt, &opts, &hooks).unwrap()
    else {
        panic!("expected committed");
    };
    assert_eq!(rep.promoted_seq, rep.fence_seq + 1);
    assert_eq!(read_maintenance_mode(tgt_be.as_ref()).as_deref(), Some("live"));
    assert_eq!(hooks.migrated.lock().unwrap().len(), 1);
    assert!(fs::read_to_string(&cfg_path)
        .unwrap()
        .contains("https://imp.tailnet.ts.net"));

    // Parked turn + queued_input + op_dedupe preserved on target (OneWay executes strictly once).
    let StoreReadResult::Node(Some(turn)) = tgt_be
        .read(StoreRead::Node {
            id: "turn_checkpoint:t1".into(),
        })
        .unwrap()
    else {
        panic!("missing parked turn");
    };
    assert_eq!(turn.body["phase"], "parked");
    assert_eq!(turn.body["clean_shutdown"], true);
    assert_eq!(turn.body["crash_restarts"], 0);
    let StoreReadResult::Node(Some(qi)) = tgt_be
        .read(StoreRead::Node {
            id: "queued_input:q1".into(),
        })
        .unwrap()
    else {
        panic!("missing queued_input");
    };
    assert!(qi.has_tag("status:queued"));
    assert!(matches!(
        tgt_be
            .reserve_op(DEFAULT_HUMAN_PRINCIPAL, "oneway-1", "boot-b", &op_hash)
            .unwrap(),
        OpReserveResult::Existing { .. }
    ));

    // (d) Post-cutover writes to source fail 503 E_STORE_READ_ONLY_FENCED; reads succeed.
    let serr = src_be
        .commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[CommitOp::EmitEvent {
                kind: "late".into(),
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                target: "queued_input:q1".into(),
                payload: json!({}),
            }],
            &CommitMeta::default(),
        )
        .unwrap_err();
    assert!(serr.to_string().contains(E_STORE_READ_ONLY_FENCED), "{serr}");
    assert!(serr.to_string().contains("https://imp.tailnet.ts.net"), "{serr}");
    assert!(src_be.read(StoreRead::SyncMeta).is_ok());
    // Wrong coordinator token cannot lift the fence.
    assert!(clear_read_only_fence(&src_be, &CoordinatorFenceToken::new("mallory", "x")).is_err());
}

struct FaultTargetEndpoint {
    inner: PostgresMirrorEndpoint,
    drv: Arc<FakePgDriver>,
    tamper_after_mirror: AtomicBool,
    readyz_fail_on_call: AtomicUsize,
    readyz_calls: AtomicUsize,
    fail_engage_fence: AtomicBool,
}

impl MirrorEndpoint for FaultTargetEndpoint {
    fn kind(&self) -> EndpointKind {
        self.inner.kind()
    }
    fn redacted_uri(&self) -> &str {
        self.inner.redacted_uri()
    }
    fn pg_schema(&self) -> Option<&str> {
        self.inner.pg_schema()
    }
    fn scope(&self) -> &str {
        self.inner.scope()
    }
    fn endpoint_identity(&self) -> String {
        self.inner.endpoint_identity()
    }
    fn is_non_empty(&self) -> Result<bool, String> {
        self.inner.is_non_empty()
    }
    fn backend(&self) -> Result<Arc<dyn StoreBackend>, String> {
        self.inner.backend()
    }
    fn as_postgres(&self) -> Option<&PostgresBackend> {
        self.inner.as_postgres()
    }
    fn read_watermark(&self) -> Result<Option<MirrorWatermark>, String> {
        self.inner.read_watermark()
    }
    fn read_fence_state(&self) -> Result<MirrorFenceState, String> {
        self.inner.read_fence_state()
    }
    fn set_replica_mode(&self, ro: bool) -> Result<(), String> {
        self.inner.set_replica_mode(ro)
    }
    fn engage_read_only_fence(
        &self,
        t: &CoordinatorFenceToken,
        m: Option<&str>,
    ) -> Result<u64, String> {
        if self.fail_engage_fence.load(Ordering::SeqCst) {
            return Err("simulated network partition".into());
        }
        self.inner.engage_read_only_fence(t, m)
    }
    fn clear_read_only_fence(&self, t: &CoordinatorFenceToken) -> Result<(), String> {
        self.inner.clear_read_only_fence(t)
    }
    fn commit_coordinator(
        &self,
        t: &CoordinatorFenceToken,
        c: &str,
        p: &[Precondition],
        o: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit_coordinator(t, c, p, o)
    }
    fn mirror_from(&self, s: &dyn MirrorEndpoint, o: &MirrorOptions) -> Result<MirrorReport, String> {
        let rep = self.inner.mirror_from(s, o)?;
        if self.tamper_after_mirror.swap(false, Ordering::SeqCst) {
            exec_pg(
                &self.drv,
                "INSERT INTO \"public\".\"nodes\" (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (scope, id) DO UPDATE SET body = EXCLUDED.body",
                &[
                    PgValue::text("default"),
                    PgValue::text("n:injected"),
                    PgValue::text_array(vec!["note".into()]),
                    PgValue::text(DEFAULT_HUMAN_PRINCIPAL),
                    PgValue::jsonb(json!({"corrupt": true})),
                    PgValue::int64(1),
                    PgValue::int64(1),
                    PgValue::bool(false),
                ],
            );
        }
        Ok(rep)
    }
    fn probe_readyz(&self) -> Result<ReadyzProbe, String> {
        let n = self.readyz_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let mut p = self.inner.probe_readyz()?;
        if n == self.readyz_fail_on_call.load(Ordering::SeqCst) {
            p.status_code = 503;
            p.store_ok = false;
        }
        Ok(p)
    }
    fn capture_snapshot(&self, d: &Path) -> Result<SnapshotArtifact, String> {
        self.inner.capture_snapshot(d)
    }
    fn restore_snapshot(&self, d: &Path, a: &SnapshotArtifact) -> Result<u64, String> {
        self.inner.restore_snapshot(d, a)
    }
}

struct PostPromoteHooks {
    commit_and_fail_heartbeat: bool,
    park_on_target_drain: bool,
    resumed: AtomicBool,
    target_drain_parked: AtomicBool,
}

impl MigrateHooks for PostPromoteHooks {
    fn wait_for_drain(
        &self,
        endpoint: &dyn MirrorEndpoint,
        _timeout_secs: u64,
        _run_id: &str,
    ) -> Result<(), String> {
        if self.park_on_target_drain && endpoint.redacted_uri().contains("tgt") {
            // Proves the temporary probe fence was lifted before freeze-reverse maintenance_drain!
            assert!(
                !endpoint.read_fence_state()?.is_read_only_fenced(),
                "probe fence must be lifted before freeze-reverse drain"
            );
            endpoint
                .backend()?
                .commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("turn_checkpoint:rb-parked".into()),
                        tags: vec!["turn_checkpoint".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: json!({"phase": "parked", "clean_shutdown": true}),
                    }],
                    &CommitMeta::default(),
                )
                .map_err(String::from)?;
            self.target_drain_parked.store(true, Ordering::SeqCst);
        }
        Ok(())
    }
    fn verify_target_heartbeat(&self, target: &dyn MirrorEndpoint) -> Result<(), String> {
        if self.commit_and_fail_heartbeat {
            target
                .backend()?
                .commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("n:post-promote-race".into()),
                        tags: vec!["note".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: json!({"must_survive": true}),
                    }],
                    &CommitMeta::default(),
                )
                .map_err(String::from)?;
            return Err("simulated agent heartbeat loss".into());
        }
        Ok(())
    }
    fn resume_source_turns(&self, _source: &dyn MirrorEndpoint) {
        self.resumed.store(true, Ordering::SeqCst);
    }
}

fn setup_cfg_and_env(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let cfg = dir.join("config.toml");
    let src_env = dir.join("postgres.env");
    let tgt_env = dir.join("target.env");
    write_mode(&cfg, b"[store]\nbackend = \"sqlite\"\npath = \"/old/store.db\"\n", 0o600);
    write_mode(&src_env, b"IMP_POSTGRES_URL=postgres://u:old_pw@src:5432/imp\n", 0o600);
    write_mode(&tgt_env, b"IMP_POSTGRES_URL=postgres://u:new_pw@tgt:5432/imp\n", 0o600);
    (cfg, src_env, tgt_env)
}

#[test]
fn t_cloud_11_fail_closed_auto_rollback_and_all_rollback_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let orig_cfg = "[store]\nbackend = \"sqlite\"\npath = \"/old/store.db\"\n";
    let orig_env = "IMP_POSTGRES_URL=postgres://u:old_pw@src:5432/imp\n";
    let new_env = "IMP_POSTGRES_URL=postgres://u:new_pw@tgt:5432/imp\n";

    // (a) 1-row target mutation before ParityAssert -> exit 6, auto-unfence source.
    {
        let d = tmp.path().join("a");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let (_sd, src_be) = new_pg("default");
        let (td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = FaultTargetEndpoint {
            inner: pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db"),
            drv: td,
            tamper_after_mirror: AtomicBool::new(true),
            readyz_fail_on_call: AtomicUsize::new(0),
            readyz_calls: AtomicUsize::new(0),
            fail_engage_fence: AtomicBool::new(false),
        };
        let hooks = PostPromoteHooks {
            commit_and_fail_heartbeat: false,
            park_on_target_drain: false,
            resumed: AtomicBool::new(false),
            target_drain_parked: AtomicBool::new(false),
        };
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg.clone());
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let err = run_state_cutover(&src, &tgt, &opts, &hooks).unwrap_err();
        assert_eq!((err.code, err.exit_code), (E_PARITY_MISMATCH, EXIT_PARITY_MISMATCH));
        assert!(hooks.resumed.load(Ordering::SeqCst));
        assert_eq!(read_maintenance_mode(src_be.as_ref()).as_deref(), Some("live"));
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_replica_read_only());
        assert_eq!(fs::read_to_string(&cfg).unwrap(), orig_cfg);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
    }

    // (b1) Target /readyz == 503 BEFORE replica_mode clear -> exit 7, backups restored.
    {
        let d = tmp.path().join("b1");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let (_sd, src_be) = new_pg("default");
        let (td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = FaultTargetEndpoint {
            inner: pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db"),
            drv: td,
            tamper_after_mirror: AtomicBool::new(false),
            readyz_fail_on_call: AtomicUsize::new(2), // call 1 = preflight, call 2 = step 7a
            readyz_calls: AtomicUsize::new(0),
            fail_engage_fence: AtomicBool::new(false),
        };
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg.clone());
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let err = run_state_cutover(&src, &tgt, &opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!((err.code, err.exit_code), (E_READYZ_FAILED, EXIT_READYZ_FAILED));
        let m = load_migrate_manifest(&d.join("bk/manifest.json")).unwrap();
        assert!(m.promoted_seq.is_none());
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_replica_read_only());
        assert_eq!(read_maintenance_mode(src_be.as_ref()).as_deref(), Some("live"));
        assert_eq!(fs::read_to_string(&cfg).unwrap(), orig_cfg);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
        #[cfg(unix)]
        assert_eq!(file_mode(&src_env), 0o600);
    }

    // (b2) Post-promotion failure after 1 target commit -> freeze-reverse preserves commit!
    {
        let d = tmp.path().join("b2");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let (_sd, src_be) = new_pg("default");
        let (_td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
        let hooks = PostPromoteHooks {
            commit_and_fail_heartbeat: true,
            park_on_target_drain: true,
            resumed: AtomicBool::new(false),
            target_drain_parked: AtomicBool::new(false),
        };
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg.clone());
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let err = run_state_cutover(&src, &tgt, &opts, &hooks).unwrap_err();
        assert_eq!(err.exit_code, EXIT_READYZ_FAILED);
        assert_eq!(err.detail.unwrap()["rollback_mode"], "freeze_reverse");
        assert!(hooks.target_drain_parked.load(Ordering::SeqCst));
        assert!(matches!(
            src_be
                .read(StoreRead::Node {
                    id: "n:post-promote-race".into()
                })
                .unwrap(),
            StoreReadResult::Node(Some(_))
        ));
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
    }

    // (b3) Post-promotion failure with unreachable target -> fail closed, target stays sole writer.
    {
        let d = tmp.path().join("b3");
        let (_sd, src_be) = new_pg("default");
        let (td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = FaultTargetEndpoint {
            inner: pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db"),
            drv: td,
            tamper_after_mirror: AtomicBool::new(false),
            readyz_fail_on_call: AtomicUsize::new(0),
            readyz_calls: AtomicUsize::new(0),
            fail_engage_fence: AtomicBool::new(true),
        };
        let hooks = PostPromoteHooks {
            commit_and_fail_heartbeat: true,
            park_on_target_drain: false,
            resumed: AtomicBool::new(false),
            target_drain_parked: AtomicBool::new(false),
        };
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        let err = run_state_cutover(&src, &tgt, &opts, &hooks).unwrap_err();
        assert_eq!(err.code, E_POST_PROMOTE_TARGET_UNREACHABLE);
        assert!(read_mirror_fence_state(&src_be).unwrap().is_read_only_fenced());
        assert!(!read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());
        let m = load_migrate_manifest(&d.join("bk/manifest.json")).unwrap();
        assert_eq!(m.phase, MigrationPhase::FailedTargetLive);
    }

    // (c) Valid cutover -> immediate --rollback (auto -> source-resume) in < 2s.
    {
        let d = tmp.path().join("c");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let (_sd, src_be) = new_pg("default");
        let (_td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg.clone());
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let _ = run_state_cutover(&src, &tgt, &opts, &DefaultMigrateHooks).unwrap();
        assert_eq!(fs::read_to_string(&src_env).unwrap(), new_env);
        assert!(d.join("bk").join(CUTOVER_CONFIG_BACKUP_FILENAME).is_file());
        assert!(d.join("bk").join(CUTOVER_ENV_BACKUP_FILENAME).is_file());
        #[cfg(unix)]
        assert_eq!(file_mode(&d.join("bk").join(CUTOVER_ENV_BACKUP_FILENAME)), 0o600);

        let t0 = Instant::now();
        let mut rb_opts = MigrateRollbackOptions::new(d.join("run"));
        rb_opts.confirmed = true;
        let rb = run_state_rollback(&src, Some(&tgt), &rb_opts, &DefaultMigrateHooks).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(2));
        assert_eq!(rb.executed_mode, MigrateRollbackMode::SourceResume);
        assert!(rb.postgres_env_restored && rb.config_restored);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), orig_cfg);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
        #[cfg(unix)]
        assert_eq!(file_mode(&src_env), 0o600);
        assert_eq!(read_maintenance_mode(src_be.as_ref()).as_deref(), Some("live"));
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());
    }

    // (d) Valid cutover -> 50 nodes + 2 blobs + 1 ac.move -> source-resume rejected -> auto freeze-reverse.
    {
        let d = tmp.path().join("d");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let (_sd, src_be) = new_pg("default");
        let (_td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg.clone());
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let _ = run_state_cutover(&src, &tgt, &opts, &DefaultMigrateHooks).unwrap();

        let mut ops: Vec<CommitOp> = (0..50)
            .map(|i| CommitOp::PutNode {
                id: Some(format!("n:post-{i:02}")),
                tags: vec!["note".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"i": i}),
            })
            .collect();
        ops.push(CommitOp::PutNode {
            id: Some("ac:move-post".into()),
            tags: vec!["ac.move".into()],
            owner: DEFAULT_HUMAN_PRINCIPAL.into(),
            body: json!({"ok": true}),
        });
        tgt_be
            .commit_with_meta(DEFAULT_HUMAN_PRINCIPAL, &[], &ops, &CommitMeta::default())
            .unwrap();
        for i in 0..2 {
            tgt_be
                .file_action(
                    &format!("blobs/post-{i}.bin"),
                    StoreFileAction::Write {
                        data: format!("post-blob-{i}").into_bytes(),
                        overwrite: true,
                    },
                )
                .unwrap();
        }
        let head_before_sr = read_backend_sync_meta(tgt_be.as_ref()).unwrap().head_seq;

        let mut sr_opts = MigrateRollbackOptions::new(d.join("run"));
        sr_opts.confirmed = true;
        sr_opts.mode = MigrateRollbackMode::SourceResume;
        let sr_err = run_state_rollback(&src, Some(&tgt), &sr_opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!(sr_err.code, E_TARGET_ADVANCED_USE_FREEZE_REVERSE);
        // Temporary fence lifted and head_seq untouched!
        assert!(!read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());
        assert_eq!(
            read_backend_sync_meta(tgt_be.as_ref()).unwrap().head_seq,
            head_before_sr
        );

        let hooks = PostPromoteHooks {
            commit_and_fail_heartbeat: false,
            park_on_target_drain: true,
            resumed: AtomicBool::new(false),
            target_drain_parked: AtomicBool::new(false),
        };
        let mut auto_opts = MigrateRollbackOptions::new(d.join("run"));
        auto_opts.confirmed = true;
        let rb = run_state_rollback(&src, Some(&tgt), &auto_opts, &hooks).unwrap();
        assert_eq!(rb.executed_mode, MigrateRollbackMode::FreezeReverse);
        assert!(hooks.target_drain_parked.load(Ordering::SeqCst));
        assert!(rb.parity_digest.is_some());
        assert!(rb.postgres_env_restored);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
        for id in ["n:post-00", "n:post-49", "ac:move-post", "turn_checkpoint:rb-parked"] {
            assert!(matches!(
                src_be.read(StoreRead::Node { id: id.into() }).unwrap(),
                StoreReadResult::Node(Some(_))
            ));
        }
        assert_eq!(
            src_be
                .file_action("blobs/post-1.bin", StoreFileAction::Read)
                .unwrap(),
            StoreFileResult::Bytes {
                data: Some(b"post-blob-1".to_vec())
            }
        );
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());
        assert_eq!(read_maintenance_mode(src_be.as_ref()).as_deref(), Some("live"));
    }

    // (e) SQLite -> PG cutover + offline --mode=snapshot rollback (+ tamper rejection).
    {
        let d = tmp.path().join("e");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let db_path = d.join("store/store.db");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            seed_sqlite_owner(&db_path);
            let sq = open_sqlite_rw(&db_path);
            sq.backend()
                .commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("n:sq-1".into()),
                        tags: vec!["note".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: json!({"v": 1}),
                    }],
                    &CommitMeta::default(),
                )
                .unwrap();
            sq.backend()
                .file_action(
                    "blobs/sq.bin",
                    StoreFileAction::Write {
                        data: b"sq-blob".to_vec(),
                        overwrite: true,
                    },
                )
                .unwrap();
        }
        let sq_ep = SqliteMirrorEndpoint::new(db_path.clone()).with_sqlite_bin(Some(store_bin()));
        let (_td, tgt_be) = new_pg("default");
        let tgt = pg_ep(tgt_be, "postgres://imp@tgt/db");
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg.clone());
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let _ = run_state_cutover(&sq_ep, &tgt, &opts, &DefaultMigrateHooks).unwrap();
        assert_eq!(fs::read_to_string(&src_env).unwrap(), new_env);

        let mut snap_opts = MigrateRollbackOptions::new(d.join("run"));
        snap_opts.confirmed = true;
        snap_opts.mode = MigrateRollbackMode::Snapshot;
        let flipped_cfg = fs::read_to_string(&cfg).unwrap();

        // Tampering postgres.env.bak fails closed BEFORE overwriting config.toml or store.db.
        let env_bak_path = d.join("bk").join(CUTOVER_ENV_BACKUP_FILENAME);
        let orig_env_bak = fs::read(&env_bak_path).unwrap();
        write_mode(
            &env_bak_path,
            b"IMP_POSTGRES_URL=postgres://u:tampered@src:5432/imp\n",
            0o600,
        );
        let eerr = run_state_rollback(&sq_ep, None, &snap_opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!(eerr.code, E_SNAPSHOT_INTEGRITY);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), flipped_cfg);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), new_env);
        write_mode(&env_bak_path, &orig_env_bak, 0o600);

        // Tampering 1 byte of store.db.bak fails closed with E_SNAPSHOT_INTEGRITY.
        let bak_path = d.join("bk/store.db.bak");
        let mut bytes = fs::read(&bak_path).unwrap();
        bytes[0] ^= 1;
        fs::write(&bak_path, &bytes).unwrap();
        let terr = run_state_rollback(&sq_ep, None, &snap_opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!(terr.code, E_SNAPSHOT_INTEGRITY);
        bytes[0] ^= 1;
        fs::write(&bak_path, &bytes).unwrap();

        // Missing blobs.bak fails closed with E_SNAPSHOT_INTEGRITY.
        let blobs_bak = d.join("bk/blobs.bak");
        let blobs_aside = d.join("bk/blobs.bak.aside");
        fs::rename(&blobs_bak, &blobs_aside).unwrap();
        let berr = run_state_rollback(&sq_ep, None, &snap_opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!(berr.code, E_SNAPSHOT_INTEGRITY);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), flipped_cfg);
        fs::rename(&blobs_aside, &blobs_bak).unwrap();

        let rb = run_state_rollback(&sq_ep, None, &snap_opts, &DefaultMigrateHooks).unwrap();
        assert_eq!(rb.executed_mode, MigrateRollbackMode::Snapshot);
        assert!(rb.warning.as_deref().unwrap().contains("NOT included"));
        assert!(rb.postgres_env_restored && rb.config_restored);
        assert_eq!(fs::read_to_string(&cfg).unwrap(), orig_cfg);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
        let restored_be = sq_ep.backend().unwrap();
        assert!(matches!(
            restored_be
                .read(StoreRead::Node {
                    id: "n:sq-1".into()
                })
                .unwrap(),
            StoreReadResult::Node(Some(_))
        ));
        assert_eq!(
            restored_be
                .file_action("blobs/sq.bin", StoreFileAction::Read)
                .unwrap(),
            StoreFileResult::Bytes {
                data: Some(b"sq-blob".to_vec())
            }
        );

        // Re-running snapshot rollback on an already-RolledBack manifest fails closed.
        let rerr = run_state_rollback(&sq_ep, None, &snap_opts, &DefaultMigrateHooks).unwrap_err();
        assert_eq!(rerr.code, E_ALREADY_ROLLED_BACK);
    }

    // (f) PostgreSQL PgDump snapshot (run_backup + run_restore_backup) with 0 password in argv.
    #[cfg(unix)]
    {
        let d = tmp.path().join("f");
        let (cfg, src_env, tgt_env) = setup_cfg_and_env(&d);
        let bin_dir = d.join("pg_bin");
        let log_file = d.join("restore_argv.log");
        fs::create_dir_all(&bin_dir).unwrap();
        let dump_sh = "#!/bin/sh\nset -eu\n\
            if [ \"${1:-}\" = \"--version\" ]; then printf 'pg_dump (PostgreSQL) 16.4\\n'; exit 0; fi\n\
            out=\"\"\nfor a in \"$@\"; do case \"$a\" in --file=*) out=\"${a#--file=}\" ;; esac; done\n\
            printf 'PGDMP-FAKE-ARCHIVE' > \"$out\"\n";
        let restore_sh = format!(
            "#!/bin/sh\nset -eu\n\
             if [ \"${{1:-}}\" = \"--list\" ]; then\n\
               printf '220; 1259 16406 TABLE public nodes imp\\n'\n\
               printf '3400; 0 16406 TABLE DATA public nodes imp\\n'\n\
               exit 0\n\
             fi\n\
             printf '%s\\n' \"$@\" > '{}'\n",
            log_file.display()
        );
        write_mode(&bin_dir.join("pg_dump"), dump_sh.as_bytes(), 0o755);
        write_mode(&bin_dir.join("pg_restore"), restore_sh.as_bytes(), 0o755);

        let (_sd, src_be) = new_pg("default");
        let (_td, tgt_be) = new_pg("default");
        let src = PostgresMirrorEndpoint::new(Arc::clone(&src_be))
            .with_uri(EndpointKind::Postgres, "postgres://imp@src/db")
            .with_snapshot_strategy(PgSnapshotStrategy::PgDump(PgBackupConfig {
                env_file: src_env.clone(),
                pg_bin_dir: bin_dir,
                expected_schema: Some("public".into()),
                config_path: None,
            }));
        let tgt = pg_ep(tgt_be, "postgres://imp@tgt/db");
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        opts.config_path = Some(cfg);
        opts.config_patch = Some(CutoverConfigPatch::default());
        opts.source_env_file = Some(src_env.clone());
        opts.target_env_file = Some(tgt_env);
        let _ = run_state_cutover(&src, &tgt, &opts, &DefaultMigrateHooks).unwrap();
        let m = load_migrate_manifest(&d.join("bk/manifest.json")).unwrap();
        assert_eq!(m.snapshot.unwrap().kind, SnapshotKind::PostgresDump);

        let mut snap_opts = MigrateRollbackOptions::new(d.join("run"));
        snap_opts.confirmed = true;
        snap_opts.mode = MigrateRollbackMode::Snapshot;
        let rb = run_state_rollback(&src, None, &snap_opts, &DefaultMigrateHooks).unwrap();
        assert_eq!(rb.executed_mode, MigrateRollbackMode::Snapshot);
        assert!(rb.postgres_env_restored);
        assert_eq!(fs::read_to_string(&src_env).unwrap(), orig_env);
        let argv = fs::read_to_string(&log_file).unwrap();
        assert!(!argv.contains("old_pw") && !argv.contains("new_pw"), "{argv}");
        assert!(argv.contains("--dbname=imp"), "{argv}");
    }
}

struct CountingRestartHooks {
    restarts: AtomicUsize,
}

impl MigrateHooks for CountingRestartHooks {
    fn restart_services(&self) -> Result<(), String> {
        self.restarts.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn t_cloud_r1_safety_and_idempotency_regressions() {
    let tmp = tempfile::tempdir().unwrap();

    // P0.1: Repeat rollback on RolledBack manifest, unfenced source, pre-existing target fence,
    // and bad manifest schema_version.
    {
        let d = tmp.path().join("p0_1");
        let (_sd, src_be) = new_pg("default");
        let (_td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        opts.confirmed = true;
        let _ = run_state_cutover(&src, &tgt, &opts, &DefaultMigrateHooks).unwrap();

        let mut rb_opts = MigrateRollbackOptions::new(d.join("run"));
        rb_opts.confirmed = true;
        let rb = run_state_rollback(&src, Some(&tgt), &rb_opts, &DefaultMigrateHooks).unwrap();
        assert_eq!(rb.executed_mode, MigrateRollbackMode::SourceResume);
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());

        src_be
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PutNode {
                    id: Some("n:after-rb".into()),
                    tags: vec!["note".into()],
                    owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                    body: json!({"keep": true}),
                }],
                &CommitMeta::default(),
            )
            .unwrap();

        for mode in [
            MigrateRollbackMode::Auto,
            MigrateRollbackMode::SourceResume,
            MigrateRollbackMode::FreezeReverse,
            MigrateRollbackMode::Snapshot,
        ] {
            let mut again = rb_opts.clone();
            again.mode = mode;
            let err = run_state_rollback(&src, Some(&tgt), &again, &DefaultMigrateHooks).unwrap_err();
            assert_eq!(err.code, E_ALREADY_ROLLED_BACK, "{mode:?}: {err}");
            assert!(read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());
        }
        assert!(matches!(
            src_be.read(StoreRead::Node { id: "n:after-rb".into() }).unwrap(),
            StoreReadResult::Node(Some(_))
        ));

        // Even if manifest.phase is reset to Committed, unfenced source is rejected.
        let mpath = d.join("bk/manifest.json");
        let mut m = load_migrate_manifest(&mpath).unwrap();
        m.phase = MigrationPhase::Committed;
        fs::write(&mpath, serde_json::to_vec(&m).unwrap()).unwrap();
        assert_eq!(
            run_state_rollback(&src, Some(&tgt), &rb_opts, &DefaultMigrateHooks)
                .unwrap_err()
                .code,
            E_ALREADY_ROLLED_BACK
        );

        // If source is fenced and target was ALREADY fenced at head > promoted_seq, SourceResume
        // rejects WITHOUT lifting the pre-existing target fence.
        let tok = CoordinatorFenceToken::new(&m.coordinator_holder, &m.run_id);
        src.engage_read_only_fence(&tok, None).unwrap();
        let mut sr = rb_opts.clone();
        sr.mode = MigrateRollbackMode::SourceResume;
        assert_eq!(
            run_state_rollback(&src, Some(&tgt), &sr, &DefaultMigrateHooks)
                .unwrap_err()
                .code,
            E_TARGET_ADVANCED_USE_FREEZE_REVERSE
        );
        assert!(read_mirror_fence_state(&tgt_be).unwrap().is_read_only_fenced());

        // Unsupported manifest schema_version is rejected.
        m.schema_version = 99;
        fs::write(&mpath, serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(load_migrate_manifest(&mpath).is_err());
    }

    // P0.2: Same-endpoint guard blocks self-mirror (even with --reset-target) and self-cutover.
    {
        let d = tmp.path().join("p0_2");
        let drv1 = Arc::new(FakePgDriver::new());
        let be1 = open_fake_backend(
            Arc::clone(&drv1),
            "postgres://imp@db.example:5432/prod?scope=main",
        )
        .unwrap();
        be1.commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[CommitOp::PutNode {
                id: Some("n:live".into()),
                tags: vec!["note".into()],
                owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"precious": true}),
            }],
            &CommitMeta::default(),
        )
        .unwrap();
        let ep1 = pg_ep(Arc::clone(&be1), "postgres://imp@alias-a/db");

        // Same resolved (host, port, db, schema, scope) on a distinct driver/alias URI.
        let drv2 = Arc::new(FakePgDriver::new());
        let be2 = open_fake_backend(drv2, "postgres://imp@DB.EXAMPLE:5432/prod?scope=main").unwrap();
        let ep2 = pg_ep(be2, "postgres://imp@alias-b/db");
        let mut rcfg = StreamMirrorConfig::new(d.join("run"));
        rcfg.reset_target = true;
        assert_eq!(run_mirror_once(&ep1, &ep2, &rcfg).unwrap_err().code, E_SAME_ENDPOINT);

        // Same Arc<FakePgDriver> + schema + scope with different DSN.
        let be_same_drv =
            open_fake_backend(Arc::clone(&drv1), "postgres://imp@other:5432/other?scope=main")
                .unwrap();
        let ep_same_drv = pg_ep(be_same_drv, "postgres://imp@other/other");
        assert_eq!(
            run_mirror_once(&ep1, &ep_same_drv, &rcfg).unwrap_err().code,
            E_SAME_ENDPOINT
        );
        let mut copts = MigrateCutoverOptions::new(d.join("run"), d.join("bk"));
        copts.confirmed = true;
        assert_eq!(
            run_state_cutover(&ep1, &ep_same_drv, &copts, &DefaultMigrateHooks)
                .unwrap_err()
                .code,
            E_SAME_ENDPOINT
        );
        assert!(!read_mirror_fence_state(&be1).unwrap().is_replica_read_only());
        assert!(matches!(
            be1.read(StoreRead::Node { id: "n:live".into() }).unwrap(),
            StoreReadResult::Node(Some(_))
        ));

        // Same driver with a DIFFERENT scope is allowed.
        let be_other_scope =
            open_fake_backend(Arc::clone(&drv1), "postgres://imp@db.example:5432/prod?scope=copy")
                .unwrap();
        let ep_other_scope = pg_ep(be_other_scope, "postgres://imp@db.example:5432/prod?scope=copy");
        assert!(run_mirror_once(&ep1, &ep_other_scope, &rcfg).unwrap().cutover_eligible);

        // Same SQLite path (including non-canonical /./ alias) is rejected.
        let sq_path = d.join("store.db");
        fs::create_dir_all(&d).unwrap();
        let _ = open_sqlite_rw(&sq_path);
        let sq_a = SqliteMirrorEndpoint::new(sq_path.clone()).with_sqlite_bin(Some(store_bin()));
        let sq_b = SqliteMirrorEndpoint::new(d.join(".").join("store.db"))
            .with_sqlite_bin(Some(store_bin()));
        assert_eq!(run_mirror_once(&sq_a, &sq_b, &rcfg).unwrap_err().code, E_SAME_ENDPOINT);
        assert!(!sq_a.read_fence_state().unwrap().is_replica_read_only());
    }

    // P1.1: sync_op_dedupe_postgres scrubs outcome_json and error under --redact-secrets.
    {
        let d = tmp.path().join("p1_1");
        let (_sd, src_be) = new_pg("default");
        let (_td, tgt_be) = new_pg("default");
        let h1 = sha256_hex(b"sec-1");
        let h2 = sha256_hex(b"sec-2");
        src_be.reserve_op(DEFAULT_HUMAN_PRINCIPAL, "op-ok", "b1", &h1).unwrap();
        src_be
            .complete_op(
                DEFAULT_HUMAN_PRINCIPAL,
                "op-ok",
                "b1",
                OpCompletion::Committed {
                    seq: Some(0),
                    outcome: json!({"api_key": "top_secret_val_1", "dsn": "postgres://u:pw_out_1@h/db"}),
                },
            )
            .unwrap();
        src_be.reserve_op(DEFAULT_HUMAN_PRINCIPAL, "op-err", "b1", &h2).unwrap();
        src_be
            .complete_op(
                DEFAULT_HUMAN_PRINCIPAL,
                "op-err",
                "b1",
                OpCompletion::Rejected {
                    error: "dial failed: postgres://u:pw_err_2@h/db".into(),
                    outcome: None,
                },
            )
            .unwrap();
        let src = pg_ep(src_be, "postgres://imp@src/db");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
        let mut cfg = StreamMirrorConfig::new(d.join("run"));
        cfg.redact_secrets = true;
        run_mirror_once(&src, &tgt, &cfg).unwrap();
        let st1 = format!(
            "{:?}",
            tgt_be.op_status(DEFAULT_HUMAN_PRINCIPAL, "op-ok", "b2").unwrap().unwrap()
        );
        let st2 = format!(
            "{:?}",
            tgt_be.op_status(DEFAULT_HUMAN_PRINCIPAL, "op-err", "b2").unwrap().unwrap()
        );
        assert!(!st1.contains("top_secret_val_1") && !st1.contains("pw_out_1"), "{st1}");
        assert!(!st2.contains("pw_err_2"), "{st2}");
    }

    // P1.2: BackendSwap install_env_path (new file, same-file no-delete, IMP_MIRROR_TO_URL-only
    // rejected, and PG -> SQLite config.toml patch).
    {
        let d = tmp.path().join("p1_2");
        let cfg = d.join("config.toml");
        let default_env = d.join("config/postgres.env");
        let dst_env = d.join("dst.env");
        let bad_env = d.join("mirror_only.env");
        fs::create_dir_all(default_env.parent().unwrap()).unwrap();
        write_mode(&cfg, b"[store]\nbackend = \"sqlite\"\npath = \"/old/store.db\"\n", 0o600);
        write_mode(&dst_env, b"IMP_POSTGRES_URL=postgres://u:new_pw@tgt:5432/imp\n", 0o600);
        write_mode(&bad_env, b"IMP_MIRROR_TO_URL=postgres://u:new_pw@tgt:5432/imp\n", 0o600);

        let (_sd, src_be) = new_pg("default");
        impromptu_store::seed_store_owner(src_be.as_ref(), DEFAULT_HUMAN_PRINCIPAL).unwrap();
        let (_td, tgt_be) = new_pg("default");
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");

        // IMP_MIRROR_TO_URL-only env file rejected.
        let mut bad_opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk-bad"));
        bad_opts.confirmed = true;
        bad_opts.config_path = Some(cfg.clone());
        bad_opts.config_patch = Some(CutoverConfigPatch::default());
        bad_opts.target_env_file = Some(bad_env);
        bad_opts.install_env_path = Some(default_env.clone());
        assert_eq!(
            run_state_cutover(&src, &tgt, &bad_opts, &DefaultMigrateHooks)
                .unwrap_err()
                .code,
            E_READYZ_FAILED
        );
        assert!(!default_env.exists());

        // No prior default_env -> installed 0600, then removed on rollback.
        let mut ok_opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk-new"));
        ok_opts.confirmed = true;
        ok_opts.config_path = Some(cfg.clone());
        ok_opts.config_patch = Some(CutoverConfigPatch::default());
        ok_opts.target_env_file = Some(dst_env);
        ok_opts.install_env_path = Some(default_env.clone());
        run_state_cutover(&src, &tgt, &ok_opts, &DefaultMigrateHooks).unwrap();
        assert!(default_env.is_file());
        #[cfg(unix)]
        assert_eq!(file_mode(&default_env), 0o600);
        let mut rb_opts = MigrateRollbackOptions::new(d.join("run"));
        rb_opts.confirmed = true;
        run_state_rollback(&src, Some(&tgt), &rb_opts, &DefaultMigrateHooks).unwrap();
        assert!(!default_env.exists());

        // tgt_env == default_env -> NOT deleted on rollback even when source_env_file is None.
        write_mode(&default_env, b"IMP_POSTGRES_URL=postgres://u:keep@tgt:5432/imp\n", 0o600);
        let (_td2, tgt2_be) = new_pg("default");
        let tgt2 = pg_ep(tgt2_be, "postgres://imp@tgt2/db");
        let mut same_opts = MigrateCutoverOptions::new(d.join("run2"), d.join("bk-same"));
        same_opts.confirmed = true;
        same_opts.target_env_file = Some(default_env.clone());
        same_opts.install_env_path = Some(default_env.clone());
        run_state_cutover(&src, &tgt2, &same_opts, &DefaultMigrateHooks).unwrap();
        let mut rb2 = MigrateRollbackOptions::new(d.join("run2"));
        rb2.confirmed = true;
        run_state_rollback(&src, Some(&tgt2), &rb2, &DefaultMigrateHooks).unwrap();
        assert!(default_env.is_file(), "pre-existing tgt_env must survive rollback");

        // PG -> SQLite BackendSwap patches config.toml to backend = "sqlite".
        let sq_dst = d.join("sq_out/store.db");
        fs::create_dir_all(sq_dst.parent().unwrap()).unwrap();
        write_mode(&cfg, b"[store]\nbackend = \"postgres\"\ntarget = \"https://old\"\n", 0o600);
        let sq_ep = SqliteMirrorEndpoint::new(sq_dst.clone()).with_sqlite_bin(Some(store_bin()));
        let mut sq_opts = MigrateCutoverOptions::new(d.join("run3"), d.join("bk-sq"));
        sq_opts.confirmed = true;
        sq_opts.config_path = Some(cfg.clone());
        sq_opts.sqlite_target_path = Some(sq_dst.clone());
        run_state_cutover(&src, &sq_ep, &sq_opts, &DefaultMigrateHooks).unwrap();
        let patched = fs::read_to_string(&cfg).unwrap();
        assert!(patched.contains("backend = \"sqlite\""), "{patched}");
        assert!(patched.contains(&sq_dst.to_string_lossy().to_string()), "{patched}");
        assert!(!patched.contains("https://old"), "{patched}");
    }

    // P1.3: Unrelated live target rejected in Preflight (never locked read-only), and Step 7a
    // /readyz == 503 calls restart_services() again after reverting BackendSwap.
    {
        let d = tmp.path().join("p1_3");
        let (_sd, src_be) = new_pg("default");
        let (_ud, unrel_be) = new_pg("default");
        unrel_be
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PutNode {
                    id: Some("n:other".into()),
                    tags: vec!["note".into()],
                    owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                    body: json!({"v": 1}),
                }],
                &CommitMeta::default(),
            )
            .unwrap();
        let src = pg_ep(Arc::clone(&src_be), "postgres://imp@src/db");
        let unrel = pg_ep(Arc::clone(&unrel_be), "postgres://imp@unrel/db");
        let src_head = src.sync_meta().unwrap().head_seq;
        let mut opts = MigrateCutoverOptions::new(d.join("run"), d.join("bk-unrel"));
        opts.confirmed = true;
        assert_eq!(
            run_state_cutover(&src, &unrel, &opts, &DefaultMigrateHooks)
                .unwrap_err()
                .code,
            E_MIRROR_TARGET_CONFLICT
        );
        assert_eq!(src.sync_meta().unwrap().head_seq, src_head);
        assert!(!read_mirror_fence_state(&unrel_be).unwrap().is_replica_read_only());

        // P2.2: Unconfigured PG snapshot fails fast in Preflight without draining.
        let uncfg_src = PostgresMirrorEndpoint::new(Arc::clone(&src_be));
        let (td, tgt_be) = new_pg("default");
        let tgt = FaultTargetEndpoint {
            inner: pg_ep(tgt_be, "postgres://imp@tgt/db"),
            drv: td,
            tamper_after_mirror: AtomicBool::new(false),
            readyz_fail_on_call: AtomicUsize::new(2),
            readyz_calls: AtomicUsize::new(0),
            fail_engage_fence: AtomicBool::new(false),
        };
        assert!(run_state_cutover(&uncfg_src, &tgt, &opts, &DefaultMigrateHooks).is_err());
        assert_eq!(src.sync_meta().unwrap().head_seq, src_head);

        let hooks = CountingRestartHooks {
            restarts: AtomicUsize::new(0),
        };
        let mut opts2 = MigrateCutoverOptions::new(d.join("run2"), d.join("bk-503"));
        opts2.confirmed = true;
        let err = run_state_cutover(&src, &tgt, &opts2, &hooks).unwrap_err();
        assert_eq!(err.code, E_READYZ_FAILED);
        assert_eq!(hooks.restarts.load(Ordering::SeqCst), 2);
    }

    // P1.4: open_postgres_driver_read_only rejects unmigrated DB without running DDL.
    {
        let fresh = Arc::new(FakePgDriver::new());
        let cfg = PostgresConfig::parse("postgres://imp@127.0.0.1:5432/ro_test?scope=default")
            .unwrap()
            .with_listen_enabled(false);
        assert!(open_postgres_driver_read_only(Arc::clone(&fresh) as Arc<dyn PgDriver>, cfg.clone()).is_err());
        // Still unmigrated on a second read-only attempt.
        assert!(open_postgres_driver_read_only(Arc::clone(&fresh) as Arc<dyn PgDriver>, cfg.clone()).is_err());
        let _migrated =
            open_fake_backend(Arc::clone(&fresh), "postgres://imp@127.0.0.1:5432/ro_test?scope=default")
                .unwrap();
        assert!(open_postgres_driver_read_only(fresh, cfg).is_ok());
    }

    // P1.5: nul_sanitized persists across incremental passes, verify_mirror_status, and cutover.
    {
        let d = tmp.path().join("p1_5");
        let db_path = d.join("store/store.db");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();
        {
            impromptu_store::seed_store_owner_path(&db_path, DEFAULT_HUMAN_PRINCIPAL).unwrap();
            let sq = open_sqlite_rw(&db_path);
            sq.backend()
                .commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("n:nul".into()),
                        tags: vec!["note".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: json!({"text": "before\u{0000}after"}),
                    }],
                    &CommitMeta::default(),
                )
                .unwrap();
        }
        let sq_ep = SqliteMirrorEndpoint::new(db_path.clone()).with_sqlite_bin(Some(store_bin()));
        let (_td, tgt_be) = new_pg("default");
        let tgt = pg_ep(Arc::clone(&tgt_be), "postgres://imp@tgt/db");
        let run_dir = d.join("run");
        let s1 = run_mirror_once(&sq_ep, &tgt, &StreamMirrorConfig::new(run_dir.clone())).unwrap();
        assert!(s1.cutover_eligible && s1.parity.unwrap().matched);
        assert!(read_mirror_watermark(&tgt_be).unwrap().unwrap().nul_sanitized_total > 0);

        {
            let sq = open_sqlite_rw(&db_path);
            sq.backend()
                .commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("n:clean".into()),
                        tags: vec!["note".into()],
                        owner: DEFAULT_HUMAN_PRINCIPAL.into(),
                        body: json!({"text": "clean"}),
                    }],
                    &CommitMeta::default(),
                )
                .unwrap();
        }
        let s2 = run_mirror_once(&sq_ep, &tgt, &StreamMirrorConfig::new(run_dir.clone())).unwrap();
        assert!(s2.cutover_eligible && s2.parity.unwrap().matched);
        let sv = verify_mirror_status(&sq_ep, &tgt, &run_dir, Some(&s2.mirror_id), 16).unwrap();
        assert!(sv.cutover_eligible && sv.parity.unwrap().matched);
        let mut copts = MigrateCutoverOptions::new(run_dir, d.join("bk"));
        copts.confirmed = true;
        assert!(matches!(
            run_state_cutover(&sq_ep, &tgt, &copts, &DefaultMigrateHooks).unwrap(),
            MigrateCutoverOutcome::Committed(_)
        ));
    }

    // P2.4: Redacted PG -> SQLite mirror preserves sensitive-named primary keys (no collision).
    {
        let d = tmp.path().join("p2_4");
        let (_sd, src_be) = new_pg("default");
        src_be
            .ensure_table_spec(&TableSpec {
                name: "tok_tbl".into(),
                primary_key: "api_key".into(),
                columns: vec![
                    ColSpec::new("api_key", ColType::Text),
                    ColSpec::new("secret", ColType::Text),
                ],
                indexes: vec![],
                versioned: false,
            })
            .unwrap();
        for (pk, val) in [("k1", "s1"), ("k2", "s2")] {
            let mut row = BTreeMap::new();
            row.insert("api_key".into(), SqlVal::Text(pk.into()));
            row.insert("secret".into(), SqlVal::Text(val.into()));
            src_be
                .commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[CommitOp::TablePut {
                        table: "tok_tbl".into(),
                        pk: SqlVal::Text(pk.into()),
                        values: row,
                        actor: DEFAULT_HUMAN_PRINCIPAL.into(),
                        silent: false,
                    }],
                    &CommitMeta::default(),
                )
                .unwrap();
        }
        let src = pg_ep(src_be, "postgres://imp@src/db");
        let sq_ep =
            SqliteMirrorEndpoint::new(d.join("out/store.db")).with_sqlite_bin(Some(store_bin()));
        let mut cfg = StreamMirrorConfig::new(d.join("run"));
        cfg.redact_secrets = true;
        let st = run_mirror_once(&src, &sq_ep, &cfg).unwrap();
        assert_eq!(st.counts.table_rows, 2);
    }

    // P2.5 & P2.8: nested direct_url token redaction + passwordless_postgres_uri round-trip.
    let nested = redact_endpoint_uri(
        "postgres://u@pool:6543/db?direct_url=https%3A%2F%2Fh%2F%3Ftoken%3Dsek_nested",
    );
    assert!(!nested.contains("sek_nested"), "{nested}");
    let pg_cfg = PostgresConfig::parse("postgres://u:pw_hidden@db.example:5432/app?scope=s1").unwrap();
    let pwless = passwordless_postgres_uri(&pg_cfg);
    assert!(!pwless.contains("pw_hidden") && !pwless.contains("<redacted>"), "{pwless}");
    assert_eq!(
        parse_endpoint_uri("--from", &pwless, ENV_MIRROR_FROM_URL)
            .unwrap()
            .kind,
        EndpointKind::Postgres
    );
}

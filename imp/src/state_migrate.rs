//! CLI orchestration for `imp state {mirror,migrate,backup}` (and the `imp store` compatibility
//! alias), wiring `sqlite://`, `postgres://`, and `https://` endpoints into
//! [`impromptu_postgres_store::migrate`] with zero secrets in `argv` and deterministic exit codes.

use crate::cli::state::{
    StateArgs, StateBackupArgs, StateBackupBackend, StateMigrateArgs, StateMirrorArgs,
    StateSubcommand,
};
use crate::cli::{EngineOpts, OutputFormat};
use crate::runtime::spawn_signal_shutdown;
use crate::store_cli::run_store_seed_command;
use crate::store_server::read_non_empty_env;
use crate::supervise::SuperviseLayout;
use impromptu_core::state::{
    CommitError, CommitOp, CommitResult, Precondition, StoreBackend, DEFAULT_HUMAN_PRINCIPAL,
};
use impromptu_postgres_store::migrate::{
    generate_run_id, load_migrate_manifest, open_postgres_read_only, parse_endpoint_uri,
    passwordless_postgres_uri, read_backend_sync_meta, read_mirror_status, request_mirror_stop, resolve_latest_manifest_path,
    run_mirror_follow, run_mirror_once, run_state_cutover, run_state_rollback,
    verify_config_and_env_backups, verify_mirror_status, DefaultMigrateHooks, EndpointKind,
    MigrateCutoverOptions, MigrateCutoverOutcome, MigrateError, MigrateRollbackMode,
    MigrateRollbackOptions, MigrationPhase, MirrorEndpoint, MirrorStatus, ParsedEndpointUri,
    PendingSecretRef, PgBackupConfig, PgSnapshotStrategy, PostgresMirrorEndpoint, ReadyzProbe,
    SecretsMode, SnapshotArtifact, SqliteMirrorEndpoint, StreamMirrorConfig, SwapKind,
    E_ALREADY_ROLLED_BACK, E_APPROVAL_REQUIRED, E_REMOTE_IMPORT_UNSUPPORTED, E_SNAPSHOT_INTEGRITY,
    EXIT_AUTH, EXIT_PREFLIGHT,
};
use impromptu_postgres_store::{
    backup_postgres_env_file, format_backup_report, load_strict_mirror_env_file,
    redact_endpoint_uri, run_backup, BackupDefaults, CoordinatorFenceToken, CutoverConfigPatch,
    MirrorFenceState, MirrorOptions, MirrorReport, MirrorWatermark, PostgresBackend,
    PostgresConfig, CUTOVER_ENV_BACKUP_FILENAME, ENV_MIRROR_FROM_TOKEN, ENV_MIRROR_FROM_URL,
    ENV_MIRROR_TO_TOKEN, ENV_MIRROR_TO_URL, ENV_POSTGRES_URL,
};
use impromptu_services::secrets::SecretStore;
use impromptu_store::StoreServerAuth;
use impromptu_store_http::{
    BearerToken, HttpStoreBackend, HttpStoreClientConfig, DISCOVERY_PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{IsTerminal, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle as RtHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const READYZ_TIMEOUT: Duration = Duration::from_secs(5);
const KNOWN_PROVIDER_HOMES: &[&str] = &["claude", "codex", "agy", "gemini", "opencode"];

/// CLI error carrying JSON-mode preference alongside [`MigrateError`].
#[derive(Debug, Clone)]
pub struct StateCliError {
    pub inner: MigrateError,
    pub as_json: bool,
}

impl StateCliError {
    fn new(inner: MigrateError, as_json: bool) -> Self {
        Self { inner, as_json }
    }
}

/// Rewrites `imp store {mirror,migrate,backup} ...` into `imp state {mirror,migrate,backup} ...`
/// so the compatibility alias works without breaking `StoreSubcommand`'s exhaustive ABI.
pub(crate) fn rewrite_store_compat_alias(args: &[OsString]) -> Option<Vec<OsString>> {
    const VALUE_FLAGS: &[&str] = &[
        "--scope",
        "--schema",
        "--config",
        "--listen",
        "--http",
        "--backend",
        "--database-url",
        "--database-url-file",
        "--auth-token-env",
        "--auth-config",
        "--cors-origin",
        "--store",
        "--stack",
        "--timeout",
        "--skills",
        "--bashrc",
        "--output",
        "--output-format",
        "--principal",
    ];
    let mut store_idx = None;
    let mut skip_next = false;
    for (idx, arg) in args.iter().enumerate().skip(1) {
        if skip_next {
            skip_next = false;
            continue;
        }
        let Some(s) = arg.to_str() else { continue };
        if s == "--" {
            break;
        }
        if s == "store" && store_idx.is_none() {
            store_idx = Some(idx);
            continue;
        }
        if let Some(si) = store_idx {
            if s.starts_with('-') {
                if VALUE_FLAGS.contains(&s) {
                    skip_next = true;
                }
                continue;
            }
            if matches!(s, "mirror" | "migrate" | "backup") {
                let mut rewritten = args.to_vec();
                rewritten[si] = OsString::from("state");
                return Some(rewritten);
            }
            return None;
        }
    }
    None
}

/// Formats and exits with the exact `specs/cloud.md` §5.4 exit code on non-zero errors, matching
/// the existing `imp ui` CLI convention in `cli/mod.rs`.
pub fn finish_state_cli_result(res: Result<(), StateCliError>) -> Result<(), String> {
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.inner.exit_code <= 1 && !e.as_json => Err(e.inner.message),
        Err(e) => {
            if e.as_json {
                if let Ok(s) = serde_json::to_string_pretty(&e.inner.to_json_body()) {
                    println!("{s}");
                }
            } else {
                eprintln!("Error: [{}] {}", e.inner.code, e.inner.message);
            }
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            std::process::exit(e.inner.exit_code.max(1));
        }
    }
}

/// Dispatches an `imp state` subcommand (`seed`, `mirror`, `migrate`, `backup`).
pub async fn run_state_subcommand(
    sub: &StateSubcommand,
    parent: &StateArgs,
    engine: &EngineOpts,
) -> Result<(), String> {
    match sub {
        StateSubcommand::Seed(seed) => {
            let store_args = parent.to_store_args();
            run_store_seed_command(seed.as_ref(), &store_args, engine).await
        }
        StateSubcommand::Mirror(args) => {
            let as_json = args.json || engine.output_format == OutputFormat::Json;
            finish_state_cli_result(
                run_state_mirror(args, parent, engine)
                    .await
                    .map_err(|e| StateCliError::new(e, as_json)),
            )
        }
        StateSubcommand::Migrate(args) => {
            let as_json = args.json || engine.output_format == OutputFormat::Json;
            finish_state_cli_result(
                run_state_migrate(args, parent, engine)
                    .await
                    .map_err(|e| StateCliError::new(e, as_json)),
            )
        }
        StateSubcommand::Backup(args) => {
            let as_json = args.json || engine.output_format == OutputFormat::Json;
            finish_state_cli_result(
                run_state_backup(args, parent, engine)
                    .await
                    .map_err(|e| StateCliError::new(e, as_json)),
            )
        }
        StateSubcommand::Scope(args) => {
            if parent.has_server_flags() {
                return Err("server-only state flags cannot be combined with `scope`".into());
            }
            crate::cli::scope::run_scope_command(args, engine).await
        }
    }
}

fn reject_server_flags(parent: &StateArgs, sub_name: &str) -> Result<(), MigrateError> {
    if parent.has_server_flags() {
        return Err(MigrateError::usage(format!(
            "server flags (--listen, --http, --auth-token-env, --auth-config, --cors-origin) cannot be combined with 'imp state {sub_name}'"
        )));
    }
    Ok(())
}

fn confirm_one_way(yes: bool, as_json: bool, prompt: &str) -> Result<bool, MigrateError> {
    if yes {
        return Ok(true);
    }
    if as_json || !std::io::stdin().is_terminal() {
        return Err(MigrateError::new(
            E_APPROVAL_REQUIRED,
            EXIT_AUTH,
            format!("{prompt} (OneWay action; pass --yes to confirm non-interactively)"),
        ));
    }
    eprint!("{prompt} [y/N]: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| MigrateError::new(E_APPROVAL_REQUIRED, EXIT_AUTH, e.to_string()))?;
    let ans = line.trim().to_ascii_lowercase();
    if ans == "y" || ans == "yes" {
        Ok(true)
    } else {
        Err(MigrateError::new(
            E_APPROVAL_REQUIRED,
            EXIT_AUTH,
            "OneWay confirmation declined",
        ))
    }
}

fn load_env_map(path: Option<&Path>) -> Result<BTreeMap<String, String>, MigrateError> {
    match path {
        Some(p) => load_strict_mirror_env_file(p).map_err(MigrateError::preflight),
        None => Ok(BTreeMap::new()),
    }
}

fn lookup_secret(
    env_map: &BTreeMap<String, String>,
    keys: &[&str],
) -> Option<Zeroizing<String>> {
    for key in keys {
        if let Some(v) = env_map.get(*key).filter(|s| !s.trim().is_empty()) {
            return Some(Zeroizing::new(v.trim().to_string()));
        }
    }
    for key in keys {
        if let Some(v) = read_non_empty_env(key) {
            return Some(v);
        }
    }
    None
}

fn probe_http_readyz(
    handle: &RtHandle,
    base_url: &str,
) -> Result<(u16, bool, Option<u32>), String> {
    let trimmed = base_url.trim_end_matches('/').to_string();
    let readyz_url = format!("{trimmed}/readyz");
    let hello_url = format!("{trimmed}/.well-known/impromptu");
    handle.block_on(async move {
        let client = reqwest::Client::builder()
            .timeout(READYZ_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("build readyz HTTP client: {e}"))?;
        let resp = client
            .get(&readyz_url)
            .send()
            .await
            .map_err(|e| format!("GET /readyz failed: {e}"))?;
        let status = resp.status().as_u16();
        let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
        let store_ok = body
            .get("store_ok")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let proto = if status == 200 {
            match client.get(&hello_url).send().await {
                Ok(hr) if hr.status().is_success() => hr
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v.get("protocol_version").and_then(Value::as_u64))
                    .and_then(|n| u32::try_from(n).ok()),
                _ => None,
            }
        } else {
            None
        };
        Ok((status, store_ok, proto))
    })
}

/// [`MirrorEndpoint`] over [`HttpStoreBackend`] for `https://` (and loopback `http://`) sources
/// and readiness/parity inspection. Raw lossless import/fencing over pure HTTP fails closed with
/// [`E_REMOTE_IMPORT_UNSUPPORTED`] unless paired with a direct `postgres://` URL in the env file.
struct HttpMirrorEndpoint {
    uri: String,
    http: Arc<HttpStoreBackend>,
    handle: RtHandle,
}

fn remote_import_unsupported_msg(op: &str) -> String {
    format!(
        "{E_REMOTE_IMPORT_UNSUPPORTED}: remote HTTP store does not yet expose lossless admin {op}; supply a direct postgres:// URL via {ENV_MIRROR_TO_URL} in --to-env-file (or {ENV_MIRROR_FROM_URL} in --from-env-file)"
    )
}

impl MirrorEndpoint for HttpMirrorEndpoint {
    fn kind(&self) -> EndpointKind {
        EndpointKind::Https
    }
    fn redacted_uri(&self) -> &str {
        &self.uri
    }
    fn backend(&self) -> Result<Arc<dyn StoreBackend>, String> {
        Ok(Arc::clone(&self.http) as Arc<dyn StoreBackend>)
    }
    fn has_custom_blob_reader(&self) -> bool {
        true
    }
    fn read_blob(&self, path: &str, sha256: &str) -> Result<Option<Vec<u8>>, String> {
        self.http
            .get_blob(sha256)
            .map_err(|e| format!("remote get_blob '{path}': {e}"))
    }
    fn read_watermark(&self) -> Result<Option<MirrorWatermark>, String> {
        Ok(None)
    }
    fn read_fence_state(&self) -> Result<MirrorFenceState, String> {
        Ok(MirrorFenceState::default())
    }
    fn set_replica_mode(&self, _read_only: bool) -> Result<(), String> {
        Err(remote_import_unsupported_msg("replica_mode"))
    }
    fn engage_read_only_fence(
        &self,
        _token: &CoordinatorFenceToken,
        _migrated_to: Option<&str>,
    ) -> Result<u64, String> {
        Err(remote_import_unsupported_msg("fence_state"))
    }
    fn clear_read_only_fence(&self, _token: &CoordinatorFenceToken) -> Result<(), String> {
        Err(remote_import_unsupported_msg("fence_state"))
    }
    fn commit_coordinator(
        &self,
        _token: &CoordinatorFenceToken,
        _caller: &str,
        _preconditions: &[Precondition],
        _ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        Err(CommitError::Backend(remote_import_unsupported_msg(
            "coordinator commit",
        )))
    }
    fn mirror_from(
        &self,
        _source: &dyn MirrorEndpoint,
        _opts: &MirrorOptions,
    ) -> Result<MirrorReport, String> {
        Err(remote_import_unsupported_msg("mirror import"))
    }
    fn probe_readyz(&self) -> Result<ReadyzProbe, String> {
        let (status_code, store_ok, proto) = probe_http_readyz(&self.handle, &self.uri)?;
        let sm = read_backend_sync_meta(self.http.as_ref())?;
        Ok(ReadyzProbe {
            status_code,
            store_ok,
            store_uid: sm.store_uid,
            head_seq: sm.head_seq,
            schema_version: (sm.schema_version > 0).then_some(sm.schema_version),
            protocol_version: proto,
        })
    }
    fn capture_snapshot(&self, _backup_dir: &Path) -> Result<SnapshotArtifact, String> {
        Err(remote_import_unsupported_msg("snapshot backup"))
    }
    fn restore_snapshot(
        &self,
        _backup_dir: &Path,
        _artifact: &SnapshotArtifact,
    ) -> Result<u64, String> {
        Err(remote_import_unsupported_msg("snapshot restore"))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EndpointRole {
    Source,
    Target,
}

struct EndpointOpenSpec<'a> {
    role: EndpointRole,
    parsed: &'a ParsedEndpointUri,
    env_file: Option<&'a Path>,
    scope: Option<&'a str>,
    schema: Option<&'a str>,
    config_path: Option<&'a Path>,
    readyz_url: Option<&'a str>,
    pg_bin_dir: Option<&'a Path>,
    sqlite_bin: Option<&'a Path>,
    read_only_source: bool,
    handle: &'a RtHandle,
}

fn open_postgres_endpoint(
    dsn: &str,
    spec: &EndpointOpenSpec<'_>,
    display_kind: EndpointKind,
    display_uri: &str,
    readyz_base: Option<&str>,
) -> Result<Arc<dyn MirrorEndpoint>, MigrateError> {
    let mut cfg = PostgresConfig::parse(dsn).map_err(MigrateError::preflight)?;
    if let Some(scp) = spec.scope {
        cfg = cfg.with_scope(scp).map_err(MigrateError::preflight)?;
    }
    if let Some(sch) = spec.schema {
        cfg = cfg.with_pg_schema(sch).map_err(MigrateError::preflight)?;
    }
    let listen = spec.role == EndpointRole::Source;
    let resolved_pg_uri = passwordless_postgres_uri(&cfg);
    let cfg = cfg.with_listen_enabled(listen);
    let be = Arc::new(
        if spec.read_only_source {
            open_postgres_read_only(cfg)
        } else {
            PostgresBackend::open(cfg)
        }
        .map_err(MigrateError::preflight)?,
    );
    let effective_uri = if display_kind == EndpointKind::Postgres {
        resolved_pg_uri.as_str()
    } else {
        display_uri
    };
    let mut ep = PostgresMirrorEndpoint::new(be).with_uri(display_kind, effective_uri);
    if let Some(env_file) = spec.env_file {
        let pg_bin_dir = spec
            .pg_bin_dir
            .map_or_else(|| PathBuf::from("/usr/bin"), Path::to_path_buf);
        ep = ep.with_snapshot_strategy(PgSnapshotStrategy::PgDump(PgBackupConfig {
            env_file: env_file.to_path_buf(),
            pg_bin_dir,
            expected_schema: spec.schema.map(str::to_string),
            config_path: spec.config_path.map(Path::to_path_buf),
        }));
    }
    if let Some(base) = readyz_base {
        let base_owned = base.to_string();
        let handle = spec.handle.clone();
        ep = ep.with_readyz_probe(Arc::new(move |pg| {
            let (status_code, store_ok, protocol_version) =
                probe_http_readyz(&handle, &base_owned)?;
            let sm = read_backend_sync_meta(pg)?;
            Ok(ReadyzProbe {
                status_code,
                store_ok,
                store_uid: sm.store_uid,
                head_seq: sm.head_seq,
                schema_version: (sm.schema_version > 0).then_some(sm.schema_version),
                protocol_version,
            })
        }));
    }
    Ok(Arc::new(ep))
}

fn open_endpoint(spec: &EndpointOpenSpec<'_>) -> Result<Arc<dyn MirrorEndpoint>, MigrateError> {
    let env_map = load_env_map(spec.env_file)?;
    let (url_key, tok_key) = match spec.role {
        EndpointRole::Source => (ENV_MIRROR_FROM_URL, ENV_MIRROR_FROM_TOKEN),
        EndpointRole::Target => (ENV_MIRROR_TO_URL, ENV_MIRROR_TO_TOKEN),
    };
    match spec.parsed.kind {
        EndpointKind::Sqlite => {
            let path = spec
                .parsed
                .sqlite_path
                .clone()
                .ok_or_else(|| MigrateError::usage("missing sqlite file path"))?;
            let handle = spec.handle.clone();
            let ep = SqliteMirrorEndpoint::new(path)
                .with_sqlite_bin(spec.sqlite_bin.map(Path::to_path_buf))
                .with_config_path(spec.config_path.map(Path::to_path_buf))
                .with_read_only_source(spec.read_only_source)
                .with_open_fn(Arc::new(move |p, ro| {
                    let target = p.to_string_lossy().into_owned();
                    let store = handle.block_on(crate::builtins::open_sqlite_http_store(
                        target,
                        ro,
                        StoreServerAuth::default(),
                    ))?;
                    Ok(Arc::clone(store.backend()))
                }))
                .with_backup_fn(Arc::new(crate::builtins::backup_sqlite_store_file));
            Ok(Arc::new(ep))
        }
        EndpointKind::Postgres => {
            // Read `IMP_POSTGRES_URL` only from the explicit role-scoped env file (never ambient
            // process env) so a shell-wide `IMP_POSTGRES_URL` cannot alias `--from` and `--to`.
            let dsn = env_map
                .get(url_key)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| env_map.get(ENV_POSTGRES_URL).filter(|s| !s.trim().is_empty()))
                .map(|s| Zeroizing::new(s.trim().to_string()))
                .or_else(|| read_non_empty_env(url_key))
                .unwrap_or_else(|| Zeroizing::new(spec.parsed.uri.clone()));
            open_postgres_endpoint(
                dsn.as_str(),
                spec,
                EndpointKind::Postgres,
                &spec.parsed.uri,
                spec.readyz_url,
            )
        }
        EndpointKind::Https => {
            if let Some(direct_pg) = lookup_secret(&env_map, &[url_key])
                .filter(|u| impromptu_postgres_store::is_postgres_url(u.as_str()))
            {
                return open_postgres_endpoint(
                    direct_pg.as_str(),
                    spec,
                    EndpointKind::Https,
                    &spec.parsed.uri,
                    Some(spec.readyz_url.unwrap_or(&spec.parsed.uri)),
                );
            }
            let raw_tok = lookup_secret(&env_map, &[tok_key]).ok_or_else(|| {
                MigrateError::new(
                    E_APPROVAL_REQUIRED,
                    EXIT_AUTH,
                    format!(
                        "missing Bearer token for '{}'; set {tok_key} or supply it in a 0600 env file",
                        redact_endpoint_uri(&spec.parsed.uri)
                    ),
                )
            })?;
            let token = BearerToken::new(raw_tok.as_str())
                .map_err(|e| MigrateError::new(E_APPROVAL_REQUIRED, EXIT_AUTH, e.to_string()))?;
            let cfg = HttpStoreClientConfig::new(spec.parsed.uri.clone(), token);
            let http = Arc::new(
                HttpStoreBackend::connect(cfg)
                    .map_err(|e| MigrateError::preflight(format!("connect remote store: {e}")))?,
            );
            Ok(Arc::new(HttpMirrorEndpoint {
                uri: spec.parsed.uri.clone(),
                http,
                handle: spec.handle.clone(),
            }))
        }
    }
}

fn collect_pending_secrets(state_dir: &Path) -> (Vec<PendingSecretRef>, Vec<String>) {
    let secrets_dir = state_dir.join("secrets");
    let store = SecretStore::vault_only(if secrets_dir.is_dir() {
        secrets_dir
    } else {
        state_dir.to_path_buf()
    });
    let mut pending = Vec::new();
    if let Ok(list) = store.list_secrets() {
        for meta in list {
            pending.push(PendingSecretRef {
                scope: meta.scope.label(),
                key: meta.key,
                provider: meta.owner_plugin,
            });
        }
    }
    pending.sort_by(|a, b| (&a.scope, &a.key).cmp(&(&b.scope, &b.key)));

    let mut logins = Vec::new();
    let homes = state_dir.join("provider-homes");
    if homes.is_dir() {
        for name in KNOWN_PROVIDER_HOMES {
            if homes.join(name).is_dir() {
                logins.push((*name).to_string());
            }
        }
    }
    (pending, logins)
}

fn emit_mirror_status(status: &MirrorStatus, as_json: bool) -> Result<(), MigrateError> {
    if as_json {
        let s = serde_json::to_string_pretty(status)
            .map_err(|e| MigrateError::preflight(e.to_string()))?;
        println!("{s}");
    } else {
        let parity_str = match status.parity.as_ref() {
            Some(p) if p.matched => format!("match ({})", p.source_digest),
            Some(p) => format!("MISMATCH {:?}", p.mismatch_sections),
            None => "pending".to_string(),
        };
        println!(
            "mirror id={} phase={:?} lag_events={} lag_ms={} bytes_synced={} cutover_eligible={} parity={}",
            status.mirror_id,
            status.phase,
            status.lag_events,
            status.lag_ms,
            status.bytes_synced,
            status.cutover_eligible,
            parity_str,
        );
    }
    Ok(())
}

/// Runs `imp state mirror` (start/follow, `--once`, `--status`, or `--stop`).
pub async fn run_state_mirror(
    args: &StateMirrorArgs,
    parent: &StateArgs,
    engine: &EngineOpts,
) -> Result<(), MigrateError> {
    reject_server_flags(parent, "mirror")?;
    if let Some(ref f) = args.from {
        let _ = parse_endpoint_uri(
            "--from",
            f,
            "IMP_MIRROR_FROM_URL / IMP_MIRROR_FROM_TOKEN or --from-env-file",
        )?;
    }
    if let Some(ref t) = args.to {
        let _ = parse_endpoint_uri(
            "--to",
            t,
            "IMP_MIRROR_TO_URL / IMP_MIRROR_TO_TOKEN or --to-env-file",
        )?;
    }
    let as_json = args.json || engine.output_format == OutputFormat::Json;
    let layout = SuperviseLayout::resolve(
        engine.config.as_deref(),
        engine.store.as_deref(),
        args.data_dir.as_deref(),
        None,
    )
    .map_err(MigrateError::preflight)?;
    let run_dir = layout.run_dir.clone();

    if args.stop {
        let status = request_mirror_stop(&run_dir, args.mirror_id.as_deref())?;
        return emit_mirror_status(&status, as_json);
    }

    if args.status {
        let status = read_mirror_status(&run_dir, args.mirror_id.as_deref())
            .map_err(MigrateError::preflight)?
            .ok_or_else(|| {
                MigrateError::preflight(format!(
                    "no mirror status found in '{}'",
                    run_dir.display()
                ))
            })?;
        if !args.verify_digest {
            return emit_mirror_status(&status, as_json);
        }
        let from_raw = args.from.as_deref().unwrap_or(&status.source.uri);
        let to_raw = args.to.as_deref().unwrap_or(&status.target.uri);
        let from_p = parse_endpoint_uri("--from", from_raw, ENV_MIRROR_FROM_URL)?;
        let to_p = parse_endpoint_uri("--to", to_raw, ENV_MIRROR_TO_URL)?;
        let args_c = args.clone();
        let cfg_path = layout.config_path.clone();
        let scope = args.scope.clone().or_else(|| Some(status.target.scope.clone()));
        let schema = args.schema.clone().or_else(|| status.target.schema.clone());
        let handle = RtHandle::current();
        let verified = tokio::task::spawn_blocking(move || {
            let src = open_endpoint(&EndpointOpenSpec {
                role: EndpointRole::Source,
                parsed: &from_p,
                env_file: args_c.from_env_file.as_deref(),
                scope: scope.as_deref(),
                schema: schema.as_deref(),
                config_path: cfg_path.as_deref(),
                readyz_url: None,
                pg_bin_dir: None,
                sqlite_bin: args_c.sqlite_store_bin.as_deref(),
                read_only_source: true,
                handle: &handle,
            })?;
            let tgt = open_endpoint(&EndpointOpenSpec {
                role: EndpointRole::Target,
                parsed: &to_p,
                env_file: args_c.to_env_file.as_deref(),
                scope: scope.as_deref(),
                schema: schema.as_deref(),
                config_path: cfg_path.as_deref(),
                readyz_url: None,
                pg_bin_dir: None,
                sqlite_bin: args_c.sqlite_store_bin.as_deref(),
                read_only_source: true,
                handle: &handle,
            })?;
            verify_mirror_status(
                src.as_ref(),
                tgt.as_ref(),
                &run_dir,
                args_c.mirror_id.as_deref(),
                args_c.batch_size,
            )
        })
        .await
        .map_err(|e| MigrateError::preflight(format!("mirror status task failed: {e}")))??;
        return emit_mirror_status(&verified, as_json);
    }

    let from_raw = args
        .from
        .as_deref()
        .ok_or_else(|| MigrateError::usage("imp state mirror requires --from <SRC_URI>"))?;
    let to_raw = args
        .to
        .as_deref()
        .ok_or_else(|| MigrateError::usage("imp state mirror requires --to <DST_URI>"))?;
    let from_p = parse_endpoint_uri(
        "--from",
        from_raw,
        "IMP_MIRROR_FROM_URL / IMP_MIRROR_FROM_TOKEN or --from-env-file",
    )?;
    let to_p = parse_endpoint_uri(
        "--to",
        to_raw,
        "IMP_MIRROR_TO_URL / IMP_MIRROR_TO_TOKEN or --to-env-file",
    )?;

    let cfg = StreamMirrorConfig {
        run_dir,
        mirror_id: args.mirror_id.clone(),
        include_blobs: !args.no_blobs,
        redact_secrets: args.redact_secrets,
        batch_size: args.batch_size,
        poll_ms: args.poll_ms,
        dry_run: args.dry_run,
        reset_target: args.reset_target,
        emit_progress: !as_json,
    };
    cfg.validate()?;

    if args.reset_target && !args.dry_run {
        let _ = confirm_one_way(
            args.yes,
            as_json,
            &format!("Wipe conflicting target '{}' before mirroring?", to_p.uri),
        )?;
    }

    let cancel = CancellationToken::new();
    let sig_task = (!args.once && !args.dry_run).then(|| spawn_signal_shutdown(&cancel));
    let args_c = args.clone();
    let scope = args.scope.clone().or_else(|| parent.scope.clone());
    let cfg_path = layout.config_path.clone();
    let handle = RtHandle::current();
    let cancel_c = cancel.clone();
    let status = tokio::task::spawn_blocking(move || {
        let src = open_endpoint(&EndpointOpenSpec {
            role: EndpointRole::Source,
            parsed: &from_p,
            env_file: args_c.from_env_file.as_deref(),
            scope: scope.as_deref(),
            schema: args_c.schema.as_deref(),
            config_path: cfg_path.as_deref(),
            readyz_url: None,
            pg_bin_dir: None,
            sqlite_bin: args_c.sqlite_store_bin.as_deref(),
            read_only_source: true,
            handle: &handle,
        })?;
        let tgt = open_endpoint(&EndpointOpenSpec {
            role: EndpointRole::Target,
            parsed: &to_p,
            env_file: args_c.to_env_file.as_deref(),
            scope: scope.as_deref(),
            schema: args_c.schema.as_deref(),
            config_path: cfg_path.as_deref(),
            readyz_url: None,
            pg_bin_dir: None,
            sqlite_bin: args_c.sqlite_store_bin.as_deref(),
            read_only_source: args_c.dry_run,
            handle: &handle,
        })?;
        if args_c.once || args_c.dry_run {
            run_mirror_once(src.as_ref(), tgt.as_ref(), &cfg)
        } else {
            run_mirror_follow(src.as_ref(), tgt.as_ref(), &cfg, &cancel_c, None)
        }
    })
    .await
    .map_err(|e| MigrateError::preflight(format!("mirror task failed: {e}")))?;
    if let Some(t) = sig_task {
        t.abort();
    }
    emit_mirror_status(&status?, as_json)
}

/// Runs `imp state migrate --cutover` or `imp state migrate --rollback`.
pub async fn run_state_migrate(
    args: &StateMigrateArgs,
    parent: &StateArgs,
    engine: &EngineOpts,
) -> Result<(), MigrateError> {
    reject_server_flags(parent, "migrate")?;
    if !args.cutover && !args.rollback {
        return Err(MigrateError::usage(
            "imp state migrate requires either --cutover or --rollback",
        ));
    }
    if args.rollback && args.dry_run {
        return Err(MigrateError::usage(
            "--dry-run is supported only with --cutover, not --rollback",
        ));
    }
    if let Some(ref f) = args.from {
        let _ = parse_endpoint_uri(
            "--from",
            f,
            "IMP_MIRROR_FROM_URL / IMP_MIRROR_FROM_TOKEN or --from-env-file",
        )?;
    }
    if let Some(ref t) = args.to {
        let _ = parse_endpoint_uri(
            "--to",
            t,
            "IMP_MIRROR_TO_URL / IMP_MIRROR_TO_TOKEN or --to-env-file",
        )?;
    }
    if let Some(ref ru) = args.readyz_url {
        let parsed_ru = parse_endpoint_uri("--readyz-url", ru, ENV_MIRROR_TO_TOKEN)?;
        if parsed_ru.kind != EndpointKind::Https {
            return Err(MigrateError::usage(
                "--readyz-url must be an https:// URL (or loopback http://)",
            ));
        }
    }
    let as_json = args.json || engine.output_format == OutputFormat::Json;
    let layout = SuperviseLayout::resolve(
        engine.config.as_deref(),
        engine.store.as_deref(),
        args.data_dir.as_deref(),
        None,
    )
    .map_err(MigrateError::preflight)?;
    let caller = engine
        .principal
        .clone()
        .unwrap_or_else(|| DEFAULT_HUMAN_PRINCIPAL.to_string());

    if args.rollback {
        let manifest_path = match args.manifest.clone() {
            Some(p) => p,
            None => resolve_latest_manifest_path(&layout.run_dir)?,
        };
        let manifest = load_migrate_manifest(&manifest_path)?;
        if matches!(
            manifest.phase,
            MigrationPhase::RolledBack | MigrationPhase::Aborted
        ) {
            return Err(MigrateError::new(
                E_ALREADY_ROLLED_BACK,
                EXIT_PREFLIGHT,
                format!(
                    "manifest '{}' is already in terminal phase {:?}; refusing repeat rollback to protect live source",
                    manifest_path.display(),
                    manifest.phase
                ),
            ));
        }
        let confirmed = confirm_one_way(
            args.yes,
            as_json,
            &format!(
                "Roll back cutover '{}' (mode={:?}) to '{}'?",
                manifest.run_id, args.mode, manifest.source_uri_redacted
            ),
        )?;
        let from_raw = args.from.as_deref().unwrap_or(&manifest.source_uri_redacted);
        let from_p = parse_endpoint_uri("--from", from_raw, ENV_MIRROR_FROM_URL)?;
        let to_p = if args.mode == MigrateRollbackMode::Snapshot {
            None
        } else {
            let to_raw = args.to.as_deref().unwrap_or(&manifest.target_uri_redacted);
            Some(parse_endpoint_uri("--to", to_raw, ENV_MIRROR_TO_URL)?)
        };
        let args_c = args.clone();
        let run_dir = layout.run_dir.clone();
        let cfg_path = layout.config_path.clone();
        let scope = args.scope.clone().or_else(|| Some(manifest.target_scope.clone()));
        let schema = args.schema.clone().or_else(|| manifest.target_schema.clone());
        let handle = RtHandle::current();
        let manifest_c = manifest.clone();
        let report = tokio::task::spawn_blocking(move || {
            if let Some(bdir) = manifest_path.parent() {
                verify_config_and_env_backups(bdir, &manifest_c)
                    .map_err(|e| MigrateError::new(E_SNAPSHOT_INTEGRITY, EXIT_PREFLIGHT, e))?;
            }
            let src_env = args_c.from_env_file.clone().or_else(|| {
                manifest_c.postgres_env_sha256.as_ref()?;
                manifest_path
                    .parent()
                    .map(|d| d.join(CUTOVER_ENV_BACKUP_FILENAME))
                    .filter(|p| p.is_file())
            });
            let tgt_env = args_c.to_env_file.clone().or_else(|| {
                manifest_c
                    .installed_env_path
                    .as_deref()
                    .map(PathBuf::from)
                    .filter(|p| p.is_file())
            });
            let src = open_endpoint(&EndpointOpenSpec {
                role: EndpointRole::Source,
                parsed: &from_p,
                env_file: src_env.as_deref(),
                scope: scope.as_deref(),
                schema: schema.as_deref(),
                config_path: cfg_path.as_deref(),
                readyz_url: None,
                pg_bin_dir: args_c.pg_bin_dir.as_deref(),
                sqlite_bin: args_c.sqlite_store_bin.as_deref(),
                read_only_source: false,
                handle: &handle,
            })?;
            let tgt = match to_p.as_ref() {
                Some(tp) => Some(open_endpoint(&EndpointOpenSpec {
                    role: EndpointRole::Target,
                    parsed: tp,
                    env_file: tgt_env.as_deref(),
                    scope: scope.as_deref(),
                    schema: schema.as_deref(),
                    config_path: cfg_path.as_deref(),
                    readyz_url: args_c.readyz_url.as_deref(),
                    pg_bin_dir: args_c.pg_bin_dir.as_deref(),
                    sqlite_bin: args_c.sqlite_store_bin.as_deref(),
                    read_only_source: false,
                    handle: &handle,
                })?),
                None => None,
            };
            let rb_opts = MigrateRollbackOptions {
                run_dir,
                manifest_path: Some(manifest_path),
                mode: args_c.mode,
                drain_timeout_secs: args_c.drain_timeout_secs,
                batch_size: args_c.batch_size,
                confirmed,
                caller_principal: caller,
            };
            run_state_rollback(
                src.as_ref(),
                tgt.as_deref(),
                &rb_opts,
                &DefaultMigrateHooks,
            )
        })
        .await
        .map_err(|e| MigrateError::preflight(format!("rollback task failed: {e}")))??;
        if as_json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report)
                    .map_err(|e| MigrateError::preflight(e.to_string()))?
            );
        } else {
            if let Some(ref w) = report.warning {
                eprintln!("WARNING: {w}");
            }
            println!(
                "rollback ok run_id={} mode={:?} restored_head_seq={} env_restored={} config_restored={}",
                report.run_id,
                report.executed_mode,
                report.restored_head_seq,
                report.postgres_env_restored,
                report.config_restored,
            );
        }
        return Ok(());
    }

    let (from_raw, to_raw, saved_scope, saved_schema) =
        match (args.from.as_deref(), args.to.as_deref()) {
            (Some(f), Some(t)) => (f.to_string(), t.to_string(), None, None),
            (None, None) => {
                let st = read_mirror_status(&layout.run_dir, args.mirror_id.as_deref())
                    .map_err(MigrateError::preflight)?
                    .ok_or_else(|| {
                        MigrateError::usage(
                            "imp state migrate --cutover requires --mirror-id <SLUG> (with active mirror state) or --from <SRC_URI> --to <DST_URI>",
                        )
                    })?;
                (
                    st.source.uri,
                    st.target.uri,
                    Some(st.target.scope),
                    st.target.schema,
                )
            }
            _ => {
                return Err(MigrateError::usage(
                    "--from and --to must be supplied together",
                ));
            }
        };
    let from_p = parse_endpoint_uri(
        "--from",
        &from_raw,
        "IMP_MIRROR_FROM_URL / IMP_MIRROR_FROM_TOKEN or --from-env-file",
    )?;
    let to_p = parse_endpoint_uri(
        "--to",
        &to_raw,
        "IMP_MIRROR_TO_URL / IMP_MIRROR_TO_TOKEN or --to-env-file",
    )?;

    let confirmed = if args.dry_run {
        false
    } else {
        let extra = if args.secrets == SecretsMode::Transfer {
            " (INCLUDING --secrets=transfer)"
        } else {
            ""
        };
        confirm_one_way(
            args.yes,
            as_json,
            &format!("Cut over '{}' -> '{}'{extra}?", from_p.uri, to_p.uri),
        )?
    };

    let run_id = generate_run_id();
    let backup_dir = args
        .backup_dir
        .clone()
        .unwrap_or_else(|| layout.backups_dir.join(format!("cutover-{run_id}")));
    let scope = args
        .scope
        .clone()
        .or_else(|| parent.scope.clone())
        .or(saved_scope);
    let schema = args.schema.clone().or(saved_schema);
    let swap_kind = if to_p.kind == EndpointKind::Https {
        SwapKind::InstanceSwap
    } else {
        SwapKind::BackendSwap
    };
    let (pending_secrets, pending_provider_logins) = collect_pending_secrets(&layout.state_dir);
    let default_env = layout.config_dir.join("postgres.env");
    let default_env_existing = default_env.is_file().then(|| default_env.clone());
    // Back up and restore the active service `EnvironmentFile=` (`config/postgres.env`) rather
    // than overwriting a caller's distinct `--from-env-file`.
    let source_env_file = default_env_existing.clone();
    let install_env_path = (swap_kind == SwapKind::BackendSwap && to_p.kind == EndpointKind::Postgres)
        .then_some(default_env);
    let src_open_env = args.from_env_file.clone().or_else(|| {
        (from_p.kind == EndpointKind::Postgres)
            .then_some(default_env_existing)
            .flatten()
    });
    let provider_homes_dir = {
        let p = layout.state_dir.join("provider-homes");
        p.is_dir().then_some(p)
    };
    let config_patch = (swap_kind == SwapKind::BackendSwap && to_p.kind == EndpointKind::Postgres)
        .then(|| CutoverConfigPatch {
            schema: schema.clone(),
            scope: scope.clone(),
            ..Default::default()
        });
    let sqlite_target_path =
        (swap_kind == SwapKind::BackendSwap && to_p.kind == EndpointKind::Sqlite)
            .then(|| to_p.sqlite_path.clone())
            .flatten();
    let args_c = args.clone();
    let run_dir = layout.run_dir.clone();
    let cfg_path = layout.config_path.clone();
    let handle = RtHandle::current();

    let outcome = tokio::task::spawn_blocking(move || {
        let src = open_endpoint(&EndpointOpenSpec {
            role: EndpointRole::Source,
            parsed: &from_p,
            env_file: src_open_env.as_deref(),
            scope: scope.as_deref(),
            schema: schema.as_deref(),
            config_path: cfg_path.as_deref(),
            readyz_url: None,
            pg_bin_dir: args_c.pg_bin_dir.as_deref(),
            sqlite_bin: args_c.sqlite_store_bin.as_deref(),
            read_only_source: args_c.dry_run,
            handle: &handle,
        })?;
        let tgt = open_endpoint(&EndpointOpenSpec {
            role: EndpointRole::Target,
            parsed: &to_p,
            env_file: args_c.to_env_file.as_deref(),
            scope: scope.as_deref(),
            schema: schema.as_deref(),
            config_path: cfg_path.as_deref(),
            readyz_url: args_c.readyz_url.as_deref(),
            pg_bin_dir: args_c.pg_bin_dir.as_deref(),
            sqlite_bin: args_c.sqlite_store_bin.as_deref(),
            read_only_source: args_c.dry_run,
            handle: &handle,
        })?;
        let opts = MigrateCutoverOptions {
            run_dir,
            backup_dir,
            mirror_id: args_c.mirror_id.clone(),
            run_id: Some(run_id),
            swap_kind,
            drain_timeout_secs: args_c.drain_timeout_secs,
            max_preflight_lag_events: args_c.max_preflight_lag_events,
            batch_size: args_c.batch_size,
            expected_protocol_version: Some(DISCOVERY_PROTOCOL_VERSION),
            config_path: cfg_path,
            config_patch,
            sqlite_target_path,
            source_env_file,
            target_env_file: args_c.to_env_file.clone(),
            install_env_path,
            secrets_mode: args_c.secrets,
            secret_keys: args_c.secret_keys,
            include_provider_auth: args_c.include_provider_auth,
            provider_homes_dir,
            pending_secrets,
            pending_provider_logins,
            dry_run: args_c.dry_run,
            confirmed,
            caller_principal: caller,
        };
        run_state_cutover(src.as_ref(), tgt.as_ref(), &opts, &DefaultMigrateHooks)
    })
    .await
    .map_err(|e| MigrateError::preflight(format!("cutover task failed: {e}")))??;

    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome)
                .map_err(|e| MigrateError::preflight(e.to_string()))?
        );
    } else {
        match outcome {
            MigrateCutoverOutcome::DryRun(plan) => println!(
                "cutover dry-run eligible={} mirror_id={} lag_events={} active_turns={} secrets={:?}",
                plan.eligible, plan.mirror_id, plan.lag_events, plan.active_turns, plan.secrets_mode
            ),
            MigrateCutoverOutcome::Committed(rep) => println!(
                "cutover committed run_id={} fence_seq={} promoted_seq={} parity={} manifest={}",
                rep.run_id, rep.fence_seq, rep.promoted_seq, rep.parity_digest, rep.manifest_path
            ),
        }
    }
    Ok(())
}

/// Runs in-process `imp state backup` for PostgreSQL (`impromptu_postgres_store::run_backup`) or
/// SQLite (WAL-safe SHA-256-verified `store.db.bak` + `blobs.bak/`), also saving a `0600`
/// `postgres.env.bak` whenever a `postgres.env` file is present.
pub async fn run_state_backup(
    args: &StateBackupArgs,
    parent: &StateArgs,
    engine: &EngineOpts,
) -> Result<(), MigrateError> {
    reject_server_flags(parent, "backup")?;
    let as_json = args.json || engine.output_format == OutputFormat::Json;
    let layout = SuperviseLayout::resolve(
        engine.config.as_deref(),
        engine.store.as_deref(),
        args.data_dir.as_deref(),
        None,
    )
    .map_err(MigrateError::preflight)?;

    let default_env = layout.config_dir.join("postgres.env");
    let backend = args.backend.unwrap_or_else(|| {
        if args.source.is_some() {
            StateBackupBackend::Sqlite
        } else if args.postgres.env_file.is_some()
            || args.postgres.pg_bin_dir.is_some()
            || args.postgres.expected_schema.is_some()
            || default_env.is_file()
        {
            StateBackupBackend::Postgres
        } else {
            StateBackupBackend::Sqlite
        }
    });

    match backend {
        StateBackupBackend::Postgres => {
            let defaults = BackupDefaults {
                env_file: default_env.is_file().then_some(default_env),
                pg_bin_dir: Some(PathBuf::from("/usr/bin")),
                out_dir: Some(layout.backups_dir.join("postgres")),
                config_path: layout.config_path.clone(),
            };
            let opts = args
                .postgres
                .resolve(&defaults)
                .map_err(MigrateError::usage)?;
            let (report, env_bak_sha) = tokio::task::spawn_blocking(move || {
                let rep = run_backup(&opts).map_err(MigrateError::preflight)?;
                let env_sha = if !opts.dry_run && opts.env_file.is_file() {
                    Some(
                        backup_postgres_env_file(&opts.env_file, &opts.out_dir)
                            .map_err(MigrateError::preflight)?,
                    )
                } else {
                    None
                };
                Ok::<_, MigrateError>((rep, env_sha))
            })
            .await
            .map_err(|e| MigrateError::preflight(format!("backup task failed: {e}")))??;
            if as_json {
                let mut val = serde_json::to_value(&report)
                    .map_err(|e| MigrateError::preflight(e.to_string()))?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("postgres_env_bak_sha256".into(), json!(env_bak_sha));
                }
                println!(
                    "{}",
                    serde_json::to_string(&val)
                        .map_err(|e| MigrateError::preflight(e.to_string()))?
                );
            } else {
                let line =
                    format_backup_report(&report, false).map_err(MigrateError::preflight)?;
                println!("{line}");
            }
            Ok(())
        }
        StateBackupBackend::Sqlite => {
            let src_path = args.source.clone().unwrap_or_else(|| layout.store_path.clone());
            if !src_path.is_file() {
                return Err(MigrateError::new(
                    impromptu_postgres_store::migrate::E_PREFLIGHT_FAILED,
                    EXIT_PREFLIGHT,
                    format!("sqlite source store not found: '{}'", src_path.display()),
                ));
            }
            let out_dir = args
                .postgres
                .out_dir
                .clone()
                .unwrap_or_else(|| layout.backups_dir.join(format!("sqlite-{}", generate_run_id())));
            let env_file = args
                .postgres
                .env_file
                .clone()
                .or_else(|| default_env.is_file().then_some(default_env));
            if args.postgres.dry_run {
                let payload = json!({
                    "ok": true,
                    "dry_run": true,
                    "backend": "sqlite",
                    "source": src_path,
                    "out_dir": out_dir,
                });
                println!("{payload}");
                return Ok(());
            }
            let handle = RtHandle::current();
            let (artifact, env_bak_sha) = tokio::task::spawn_blocking(move || {
                let ep = SqliteMirrorEndpoint::new(src_path)
                    .with_read_only_source(true)
                    .with_open_fn(Arc::new(move |p, ro| {
                        let target = p.to_string_lossy().into_owned();
                        let store = handle.block_on(crate::builtins::open_sqlite_http_store(
                            target,
                            ro,
                            StoreServerAuth::default(),
                        ))?;
                        Ok(Arc::clone(store.backend()))
                    }))
                    .with_backup_fn(Arc::new(crate::builtins::backup_sqlite_store_file));
                let art = ep
                    .capture_snapshot(&out_dir)
                    .map_err(MigrateError::preflight)?;
                let env_sha = match env_file.as_deref().filter(|p| p.is_file()) {
                    Some(ef) => Some(
                        backup_postgres_env_file(ef, &out_dir).map_err(MigrateError::preflight)?,
                    ),
                    None => None,
                };
                Ok::<_, MigrateError>((art, env_sha))
            })
            .await
            .map_err(|e| MigrateError::preflight(format!("sqlite backup task failed: {e}")))??;
            if as_json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": true,
                        "backend": "sqlite",
                        "snapshot": artifact,
                        "postgres_env_bak_sha256": env_bak_sha,
                    }))
                    .map_err(|e| MigrateError::preflight(e.to_string()))?
                );
            } else {
                println!(
                    "backup-sqlite ok file={} size_bytes={} sha256={} head_seq={} blobs={}",
                    artifact.path,
                    artifact.size_bytes,
                    artifact.sha256,
                    artifact.fence_seq,
                    artifact.blob_count,
                );
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{AgentCli, EngineCommand};
    use clap::Parser;

    #[test]
    fn rewrites_store_compat_alias_only_for_mirror_migrate_backup() {
        let to_os = |xs: &[&str]| -> Vec<OsString> { xs.iter().map(OsString::from).collect() };
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&["imp", "store", "mirror", "--status"])),
            Some(to_os(&["imp", "state", "mirror", "--status"]))
        );
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&["imp", "store", "migrate", "--rollback", "-y"])),
            Some(to_os(&["imp", "state", "migrate", "--rollback", "-y"]))
        );
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&["imp", "store", "backup", "--json"])),
            Some(to_os(&["imp", "state", "backup", "--json"]))
        );
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&["imp", "store", "seed", "--dry-run"])),
            None
        );
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&["imp", "store", "--http", "127.0.0.1:7700"])),
            None
        );
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&[
                "imp", "store", "--scope", "foo", "mirror", "--status"
            ])),
            Some(to_os(&[
                "imp", "state", "--scope", "foo", "mirror", "--status"
            ]))
        );
        assert_eq!(
            rewrite_store_compat_alias(&to_os(&["imp", "store", "--scope", "mirror"])),
            None
        );
    }

    #[test]
    fn rollback_rejects_dry_run_with_exit_2() {
        let err = AgentCli::try_parse_from([
            "imp",
            "state",
            "migrate",
            "--rollback",
            "--mode",
            "snapshot",
            "--dry-run",
            "--yes",
        ])
        .expect_err("--rollback --dry-run must conflict");
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn state_cli_parses_and_redacts_debug_uris() {
        let cli = AgentCli::try_parse_from([
            "imp",
            "state",
            "mirror",
            "--from",
            "postgres://u:supersecret@db.example:5432/imp",
            "--to",
            "https://imp.example/?token=toksecret&direct_url=https%3A%2F%2Fh%2F%3Ftoken%3Dnestedsek",
            "--once",
            "--json",
        ])
        .expect("parse state mirror");
        let Some(EngineCommand::State(args)) = cli.command else {
            panic!("expected EngineCommand::State");
        };
        let dbg = format!("{args:?}");
        assert!(!dbg.contains("supersecret"), "{dbg}");
        assert!(!dbg.contains("toksecret"), "{dbg}");
        assert!(!dbg.contains("nestedsek"), "{dbg}");
    }
}

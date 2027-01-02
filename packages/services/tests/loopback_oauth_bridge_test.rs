//! Adversarial tests for Cloud C3 (`specs/cloud.md` §4, `INV-CLOUD-06..08`, `T-CLOUD-06`,
//! `T-CLOUD-07`): volatile `P-256` HPKE `system:host_seal_key`, Direct-Store
//! `setup.{secret_set_sealed,auth_callback_sealed}`, 10-point raw pre-`Url::parse` zero-SSRF
//! PGID+port+state loopback OAuth callback bridge, spawn-piped `oob_code` bridge, `0600`
//! `provider-homes/*` scoping + `HpkeSecretTransfer`, and provider `[setup.auth]` metadata.

#![forbid(unsafe_code)]

#[path = "support/spec.rs"]
mod spec_support;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use impromptu_core::plugin::{parse_plugin_manifest_str, validate_manifest_setup, PluginSpec};
use impromptu_core::redact::redact_secrets;
use impromptu_core::state::{
    epoch_now_ms, Caller, CommandContext, CommandHandlerRegistry, CommitError, CommitMeta,
    CommitOp, CommitResult, DefaultCommandHandlerRegistry, EventQuery, Handle, Node, NodeQuery,
    Precondition, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema,
    TableSpec, E_APPROVAL_REQUIRED, STORE_PRINCIPAL,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::BoxFut;
use impromptu_services::plugin_setup::{
    api_put_plugin_secret, api_setup_auth_action, api_setup_auth_callback,
    api_setup_secret_set_sealed, execute_setup_verify, validate_callback_url, validate_oob_code,
    EffectiveAccess, HostRecipeExecutor, HostSetupProbe, HttpPutSecretBody, HttpSetupAuthBody,
    HttpSetupAuthCallbackBody, LoopbackCallbackBinding, SealedAuthCallbackPayload,
    SealedCommandMeta, SealedSecretScope, SealedSecretSetPayload, SetupApiEnv, SetupAuthAction,
    SetupAuthCallbackMode, SetupAuthCallbackOptions, SetupAuthExecOptions, SetupAuthManager,
    SetupAuthSessionState, SetupProbe, SetupVerifyOptions, SetupVerifyRequest, SetupVerifyStatus,
    SetupVerifyTarget, ValidatedCallback, VerifyDnsResolver, VerifyHttpError, VerifyHttpRequest,
    VerifyHttpTransport, E_CALLBACK_ALREADY_REDEEMED, E_CALLBACK_FORBIDDEN, E_CALLBACK_HOST_DENIED,
    E_CALLBACK_LISTENER_GONE, E_CALLBACK_LOCKED, E_CALLBACK_MALFORMED, E_CALLBACK_OAUTH_ERROR,
    E_CALLBACK_PARAM_DENIED, E_CALLBACK_PATH_MISMATCH, E_CALLBACK_PORT_MISMATCH,
    E_CALLBACK_SCHEME_DENIED, E_CALLBACK_STATE_MISMATCH, RESERVED_LOOPBACK_PORTS,
};
use impromptu_services::secrets::{
    build_host_seal_aad, ensure_provider_home_dir, normalize_provider_home_modes,
    seal_host_envelope, HostSealAad, HostSealKeyring, HostSealPublicKey, HpkeSecretTransfer,
    InstallTransferRequest, OneWayGate, SealedSecretTransferPackage, SecretStore,
    SecretTransferHook, SecretTransferOutcome, SecretTransferRequest, SetSecretOptions,
    ENC_ALG_HPKE_P256_AES256GCM, E_SEALED_ALG_UNSUPPORTED, E_SEALED_ENVELOPE_EXPIRED,
    E_SEALED_ENVELOPE_INVALID, E_SEALED_ENVELOPE_REPLAY, E_SEALED_FORBIDDEN, E_SEALED_KEY_UNKNOWN,
    HOST_SEAL_KEY_NODE_ID, HOST_SEAL_KEY_TTL_MS, HOST_SEAL_KEY_WRITER_PRINCIPAL,
    MAX_PROVIDER_AUTH_BUNDLE_BYTES, SEALED_ENVELOPE_MAX_TTL_MS, VAULT_KEY_FILENAME,
};
use impromptu_services::{
    ensure_store_members_table, register_services_command_handlers, upsert_store_member,
    PluginCommandRuntime, PrincipalRole, Rbac, RbacConfig, StoreMember, StoreMemberRole,
    StoreMemberStatus, StoreRoster, TrustedContext, OP_SETUP_AUTH_CALLBACK_SEALED,
    OP_SETUP_SECRET_SET_SEALED,
};
use impromptu_store::policy::STORE_META_NODE_ID;
use impromptu_store::{MemoryBackend, Store};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const VALID_STATE: &str = "ST_VALID_12345678";
const SECRET_CODE: &str = "SECRET_CODE_99";
const FAKE_CLI_CFG_ENV: &str = "IMP_C3_FAKE_CLI_CFG";

fn make_tempdir(prefix: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(
            std::env::var_os("TEST_TMPDIR")
                .or_else(|| std::env::var_os("TMPDIR"))
                .unwrap_or_else(|| "/tmp".into()),
        )
        .expect("tempdir")
}

fn find_repo_root(base: &Path, depth: usize) -> Option<PathBuf> {
    if base.join("packages/claude/plugin.toml").is_file()
        && base.join("packages/acp/plugin.toml").is_file()
    {
        return Some(base.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    for entry in fs::read_dir(base).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_repo_root(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = manifest_dir.parent().and_then(Path::parent) {
        if root.join("packages/claude/plugin.toml").is_file() {
            return root.to_path_buf();
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_repo_root(Path::new(&srcdir), 8) {
            return found;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_repo_root(&cwd, 6) {
            return found;
        }
    }
    panic!("could not locate workspace packages/*/plugin.toml");
}

fn load_fixture_spec(root: &Path, name: &str, toml_src: &str) -> PluginSpec {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("mkdir plugin");
    fs::write(dir.join("plugin.toml"), toml_src).expect("write plugin.toml");
    spec_support::load_spec_with_grant(&dir, None, true).expect("load fixture spec")
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::symlink_metadata(path).expect("stat").permissions().mode() & 0o777
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

#[cfg(unix)]
fn pid_is_alive(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else { return false };
    nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None).is_ok()
}

async fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(s) = fs::read_to_string(path) {
            if !s.trim().is_empty() {
                return s;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn wait_for_state(
    mgr: &SetupAuthManager,
    plugin: &str,
    pred: impl Fn(SetupAuthSessionState) -> bool,
    timeout: Duration,
) -> impromptu_services::plugin_setup::SetupAuthSessionView {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(v) = mgr.get_session(plugin) {
            if pred(v.state) {
                return v;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for session state on '{plugin}'; last={:?}",
            mgr.get_session(plugin)
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn spawn_counting_listener(listener: TcpListener) -> (u16, Arc<AtomicUsize>, CancellationToken) {
    let port = listener.local_addr().expect("local_addr").port();
    listener.set_nonblocking(true).expect("nonblocking");
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = CancellationToken::new();
    let hits_c = Arc::clone(&hits);
    let stop_c = stop.clone();
    std::thread::spawn(move || {
        while !stop_c.is_cancelled() {
            match listener.accept() {
                Ok((_stream, _)) => {
                    hits_c.fetch_add(1, Ordering::SeqCst);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (port, hits, stop)
}

fn assert_store_contains_none(store: &Store, needles: &[&str]) {
    let nodes = store.node_query(NodeQuery::default()).expect("node_query");
    let nodes_json = serde_json::to_string(&nodes).expect("serialize nodes");
    let events = store
        .events_query(EventQuery { since_seq: 0, limit: Some(10_000), ..Default::default() })
        .expect("events_query");
    let events_json = serde_json::to_string(&events).expect("serialize events");
    for needle in needles {
        assert!(!nodes_json.contains(needle), "Store nodes leaked '{needle}'");
        assert!(!events_json.contains(needle), "Store events leaked '{needle}'");
    }
}

fn put_command_node(
    store: &Store,
    cmd_id: &str,
    owner: &str,
    op: &str,
    client_op_id: &str,
    params: &Value,
) -> CommandContext {
    let caller = Caller::new(owner);
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(cmd_id.to_string()),
                tags: vec!["agent_command".into(), "status:queued".into()],
                owner: owner.to_string(),
                body: json!({
                    "id": cmd_id,
                    "op": op,
                    "door": "two_way",
                    "status": "queued",
                    "client_op_id": client_op_id,
                    "params": params,
                }),
            }],
        )
        .expect("put command node");
    CommandContext {
        store_id: "test-store".into(),
        store: store.backend().clone(),
        agent_id: None,
        agent_name: "lead".into(),
        agent_principal: HOST_SEAL_KEY_WRITER_PRINCIPAL.into(),
        role: Some("lead".into()),
        boot_id: "boot-1".into(),
        command_id: cmd_id.to_string(),
        op: op.to_string(),
        door: DoorClass::TwoWay,
        fencing_token: 1,
        client_op_id: Some(client_op_id.to_string()),
        cancellation: CancellationToken::new(),
        now_ms: 1_700_000_000_000,
    }
}

/// Hermetic self-re-exec synthetic CLI entrypoint (no-op during normal test execution).
#[test]
fn fake_cli_helper_entrypoint() {
    let Ok(cfg_path) = std::env::var(FAKE_CLI_CFG_ENV) else {
        return;
    };
    let raw = fs::read_to_string(&cfg_path).expect("read fake cli cfg");
    let cfg: Value = serde_json::from_str(&raw).expect("parse fake cli cfg");
    let mode = cfg["mode"].as_str().expect("mode");
    if let Some(pid_file) = cfg["pid_file"].as_str() {
        fs::write(pid_file, std::process::id().to_string()).expect("write pid");
    }
    if let Some(env_file) = cfg["env_file"].as_str() {
        let mut lines: Vec<String> = std::env::vars().map(|(k, v)| format!("{k}={v}")).collect();
        lines.sort();
        fs::write(env_file, lines.join("\n")).expect("write env");
    }
    match mode {
        "loopback" => {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let port = listener.local_addr().expect("addr").port();
            if let Some(pf) = cfg["port_file"].as_str() {
                fs::write(pf, port.to_string()).expect("write port");
            }
            let host = cfg["redirect_host"].as_str().unwrap_or("localhost");
            let path = cfg["redirect_path"].as_str().unwrap_or("/callback");
            let state = cfg["state"].as_str().unwrap_or(VALID_STATE);
            let enc_path = path.replace('/', "%2F");
            println!(
                "Open https://auth.example.com/oauth/authorize?redirect_uri=http%3A%2F%2F{host}%3A{port}{enc_path}&state={state}"
            );
            let _ = std::io::stdout().flush();

            if let Some(stdin_eof_file) = cfg["stdin_eof_file"].as_str() {
                let mut buf = [0u8; 16];
                let n = std::io::stdin().read(&mut buf).unwrap_or(0);
                fs::write(stdin_eof_file, format!("eof:{n}")).expect("write stdin eof");
            }

            if let Some(close_signal) = cfg["close_signal"].as_str() {
                let closed_ack = cfg["closed_ack"].as_str().expect("closed_ack");
                while !Path::new(close_signal).exists() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                drop(listener);
                fs::write(closed_ack, "closed").expect("write closed ack");
                std::thread::sleep(Duration::from_secs(30));
                std::process::exit(0);
            }

            let (mut stream, _) = listener.accept().expect("accept callback");
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req_buf = [0u8; 8192];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req_text = String::from_utf8_lossy(&req_buf[..n]).into_owned();
            if let Some(rf) = cfg["req_file"].as_str() {
                fs::write(rf, &req_text).expect("write req");
            }
            if let Some(loc) = cfg["redirect_location"].as_str() {
                let body = "SHOULD_NOT_REFLECT_BODY";
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {loc}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            } else {
                let body = "ok";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
            let _ = stream.flush();
            drop(stream);

            if cfg["echo_secret"].as_bool() == Some(true) {
                println!("received {SECRET_CODE} and {state}");
                let _ = std::io::stdout().flush();
            }
            if let Some(home_env) = cfg["write_cred_env"].as_str() {
                if let Ok(home) = std::env::var(home_env) {
                    let cred = PathBuf::from(home).join("credentials.json");
                    fs::write(&cred, r#"{"ok":true}"#).expect("write cred");
                    #[cfg(unix)]
                    set_mode(&cred, 0o644);
                }
            }
            if let Some(flag) = cfg["auth_flag"].as_str() {
                fs::write(flag, "1").expect("write auth flag");
            }
            if let Some(delay_ms) = cfg["exit_delay_ms"].as_u64() {
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            std::process::exit(0);
        }
        "advertise_foreign" => {
            let port = cfg["foreign_port"].as_u64().expect("foreign_port");
            println!(
                "Open https://auth.example.com/oauth/authorize?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fcallback&state={VALID_STATE}"
            );
            let _ = std::io::stdout().flush();
            std::thread::sleep(Duration::from_secs(30));
            std::process::exit(0);
        }
        "oob" => {
            println!("Open https://auth.example.com/oauth/oob and paste the code below.");
            let _ = std::io::stdout().flush();
            let mut input = String::new();
            let _ = std::io::stdin().read_to_string(&mut input);
            if let Some(out) = cfg["stdin_file"].as_str() {
                fs::write(out, &input).expect("write stdin");
            }
            if !input.is_empty() {
                println!("echoed {}", input.trim());
                let _ = std::io::stdout().flush();
                if let Some(flag) = cfg["auth_flag"].as_str() {
                    fs::write(flag, "1").expect("write auth flag");
                }
            }
            std::process::exit(0);
        }
        other => panic!("unknown fake cli mode: {other}"),
    }
}

#[cfg(unix)]
fn write_fake_cli_wrapper(dir: &Path, name: &str, cfg_path: &Path, auth_flag: &Path) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let script = dir.join(name);
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nset -eu\ncase \"${{1:-}}\" in\n  --version) echo \"2.5.0\" ;;\n  status)\n    if [ -f '{flag}' ]; then echo '{{\"loggedIn\":true}}'; else echo '{{\"loggedIn\":false}}'; fi\n    ;;\n  login)\n    export {env}='{cfg}'\n    exec '{exe}' --exact --nocapture fake_cli_helper_entrypoint\n    ;;\n  *) exit 2 ;;\nesac\n",
            flag = auth_flag.display(),
            env = FAKE_CLI_CFG_ENV,
            cfg = cfg_path.display(),
            exe = exe.display(),
        ),
    )
    .expect("write wrapper");
    set_mode(&script, 0o755);
    script
}

struct StaticPublicDns;
impl VerifyDnsResolver for StaticPublicDns {
    fn resolve(&self, _host: &str, port: u16) -> BoxFut<Result<Vec<SocketAddr>, String>> {
        Box::pin(async move { Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)), port)]) })
    }
}

struct StaticStatusHttp(u16);
impl VerifyHttpTransport for StaticStatusHttp {
    fn get_status(&self, _req: VerifyHttpRequest) -> BoxFut<Result<u16, VerifyHttpError>> {
        let code = self.0;
        Box::pin(async move { Ok(code) })
    }
}

#[tokio::test]
async fn t_cloud_06_hpke_sealed_secret_rbac_and_command_handler() {
    let tmp = make_tempdir("imp-c3-hpke-");
    let now_ms = 1_700_000_000_000i64;
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let store_uid = store.sync_meta().expect("sync_meta").store_uid;
    let secrets = Arc::new(SecretStore::vault_only(tmp.path().join("secrets")));
    let mgr = Arc::new(SetupAuthManager::default());
    let ring = mgr.seal_keyring();

    // 1. Only `agent:lead` may publish `system:host_seal_key`.
    let denied = ring
        .publish_to_store(&store, &Caller::new("agent:worker1"), "boot-1", now_ms)
        .expect_err("worker must not publish seal key");
    assert_eq!((denied.status, denied.code), (403, E_SEALED_FORBIDDEN));

    let pub_key = ring
        .publish_to_store(&store, &Caller::new(HOST_SEAL_KEY_WRITER_PRINCIPAL), "boot-1", now_ms)
        .expect("lead publishes seal key");
    assert_eq!(pub_key.alg, ENC_ALG_HPKE_P256_AES256GCM);
    assert_eq!(pub_key.alg, "hpke-p256-hkdf-sha256-aes256gcm");
    assert_eq!(pub_key.expires_at_ms, now_ms + HOST_SEAL_KEY_TTL_MS);

    let node = store
        .node_get(HOST_SEAL_KEY_NODE_ID)
        .expect("get")
        .expect("system:host_seal_key exists");
    assert!(node.tags.iter().any(|t| t == "visibility:owner_only"));
    let parsed_pk: HostSealPublicKey = serde_json::from_value(node.body).expect("parse pub key");
    assert_eq!(parsed_pk, pub_key);

    // RBAC enforces `agent:lead`-only writes & mandatory `visibility:owner_only`.
    let rbac = Rbac::new(RbacConfig::default());
    let valid_put = [CommitOp::PutNode {
        id: Some(HOST_SEAL_KEY_NODE_ID.into()),
        tags: vec!["kind:system".into(), "visibility:owner_only".into()],
        owner: HOST_SEAL_KEY_WRITER_PRINCIPAL.into(),
        body: serde_json::to_value(&pub_key).expect("json"),
    }];
    let pre = [Precondition::NodeVersion { id: HOST_SEAL_KEY_NODE_ID.into(), expected: 1 }];
    let sf = Some(impromptu_store::store_read_state_fn(
        std::sync::Arc::clone(store.backend()),
        impromptu_store::STORE_PRINCIPAL,
    ));
    assert!(rbac
        .validate_commit_with_preconditions("agent:lead", &pre, &valid_put, &json!({}), &sf)
        .await
        .is_ok());
    assert!(rbac
        .validate_commit("agent:worker1", &valid_put, &json!({}), &None)
        .await
        .is_err());
    assert!(rbac
        .validate_commit("human:owner", &valid_put, &json!({}), &None)
        .await
        .is_err());
    let public_put = [CommitOp::PutNode {
        id: Some(HOST_SEAL_KEY_NODE_ID.into()),
        tags: vec!["kind:system".into()],
        owner: HOST_SEAL_KEY_WRITER_PRINCIPAL.into(),
        body: serde_json::to_value(&pub_key).expect("json"),
    }];
    assert!(rbac
        .validate_commit("agent:lead", &public_put, &json!({}), &None)
        .await
        .is_err());
    let strip_tag = [CommitOp::RemoveTags {
        id: HOST_SEAL_KEY_NODE_ID.into(),
        tags: vec!["visibility:owner_only".into()],
        actor: "agent:lead".into(),
    }];
    assert!(rbac
        .validate_commit("agent:lead", &strip_tag, &json!({}), &None)
        .await
        .is_err());

    // 2. NUL in AAD segment is rejected (injective framing).
    assert!(build_host_seal_aad(HostSealAad {
        store_uid: "a\0b",
        key_id: "k",
        client_op_id: "op",
        op: OP_SETUP_SECRET_SET_SEALED,
    })
    .is_err());

    // 3. Direct-Store `setup.secret_set_sealed` + `api_put_plugin_secret`.
    let claude_spec = load_fixture_spec(
        &tmp.path().join("packages"),
        "claude",
        r#"
name = "claude"
version = "0.1.0"
[setup]
[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
optional = false
validate = { kind = "http_get", url = "https://api.anthropic.com/v1/models", header = "x-api-key" }
"#,
    );
    let codex_spec = load_fixture_spec(
        &tmp.path().join("packages"),
        "codex",
        r#"
name = "codex"
version = "0.1.0"
[setup]
[[setup.secrets]]
key = "OPENAI_API_KEY"
optional = false
validate = { kind = "http_get", url = "https://api.openai.com/v1/models", header = "Authorization: Bearer" }
"#,
    );
    let entries = vec![(claude_spec.clone(), true), (codex_spec.clone(), true)];
    let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let exec = HostRecipeExecutor;
    let lead_caller = Caller::new(HOST_SEAL_KEY_WRITER_PRINCIPAL);
    let ant_val = "sk-ant-fixture-c3-7711";
    let oai_val = "sk-oai-fixture-c3-8822";

    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: secrets.as_ref(),
        probe: probe.as_ref(),
        executor: &exec,
        store: Some((&store, &lead_caller)),
    };
    let put_res = api_put_plugin_secret(
        &env,
        "claude",
        HttpPutSecretBody {
            key: "ANTHROPIC_API_KEY".into(),
            value: Some(Zeroizing::new(ant_val.into())),
            global: false,
            grant_existing: false,
            confirmed: true,
        },
    )
    .expect("put anthropic key");
    assert!(put_res.ok);
    assert!(!serde_json::to_string(&put_res).unwrap().contains(ant_val));

    let mut rt_raw = PluginCommandRuntime::default()
        .with_secret_store(Arc::clone(&secrets))
        .with_probe(Arc::clone(&probe))
        .with_plugins_override(entries.clone());
    rt_raw.setup_auth = Arc::clone(&mgr);
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::new(rt_raw)).expect("register");
    let handler = reg.resolve(OP_SETUP_SECRET_SET_SEALED).expect("sealed secret handler");

    let make_env = |pk: &HostSealPublicKey, op_id: &str, exp_ms: i64, nonce: &str, val: &str| {
        let payload = SealedSecretSetPayload {
            plugin: "codex".into(),
            key: "OPENAI_API_KEY".into(),
            scope: SealedSecretScope::Plugin,
            value: Zeroizing::new(val.into()),
            exp_ms,
            nonce: nonce.into(),
        };
        let bytes = serde_json::to_vec(&payload).expect("serialize payload");
        seal_host_envelope(pk, &store_uid, op_id, OP_SETUP_SECRET_SET_SEALED, &bytes)
            .expect("seal")
    };

    // Valid envelope at exact upper boundary `now_ms + 60_000`.
    store.seed_owner("human:owner").unwrap();
    let valid_env = make_env(
        &pub_key,
        "op-seal-1",
        now_ms + SEALED_ENVELOPE_MAX_TTL_MS,
        "nonce-1",
        oai_val,
    );
    let params = serde_json::to_value(&valid_env).expect("env json");
    let ctx = put_command_node(
        &store,
        "cmd:seal-1",
        "human:owner",
        OP_SETUP_SECRET_SET_SEALED,
        "op-seal-1",
        &params,
    );
    let out = handler.execute(&ctx, params.clone()).await.expect("execute sealed set");
    assert_eq!(out["ok"], true);
    assert!(!out.to_string().contains(oai_val));

    // Replay of same envelope -> 409 E_SEALED_ENVELOPE_REPLAY.
    let replay_err = handler
        .execute(&ctx, params.clone())
        .await
        .expect_err("replay must fail");
    assert_eq!(replay_err.code, E_SEALED_ENVELOPE_REPLAY);
    assert_eq!(replay_err.details.as_ref().unwrap()["status"], 409);

    // Expired & over-long envelopes -> 400 E_SEALED_ENVELOPE_EXPIRED.
    for (i, bad_exp) in [0, now_ms - 1, now_ms, now_ms + 60_001, now_ms + 61_000, i64::MAX]
        .into_iter()
        .enumerate()
    {
        let op_id = format!("op-exp-{i}");
        let bad = make_env(&pub_key, &op_id, bad_exp, &format!("n-exp-{i}"), oai_val);
        let err = api_setup_secret_set_sealed(
            &env,
            ring,
            &bad,
            SealedCommandMeta { store_uid: &store_uid, client_op_id: &op_id, now_ms },
        )
        .expect_err("bad exp_ms must fail");
        assert_eq!((err.status, err.code), (400, E_SEALED_ENVELOPE_EXPIRED), "exp={bad_exp}");
    }

    // Uppercase & mixed-case `alg` -> 400 E_SEALED_ALG_UNSUPPORTED.
    for bad_alg in ["HPKE-P256-HKDF-SHA256-AES256GCM", "Hpke-p256-hkdf-sha256-aes256gcm"] {
        let mut bad = make_env(&pub_key, "op-alg", now_ms + 10_000, "n-alg", oai_val);
        bad.alg = bad_alg.into();
        let err = api_setup_secret_set_sealed(
            &env,
            ring,
            &bad,
            SealedCommandMeta { store_uid: &store_uid, client_op_id: "op-alg", now_ms },
        )
        .expect_err("uppercase alg must fail");
        assert_eq!((err.status, err.code), (400, E_SEALED_ALG_UNSUPPORTED));
    }

    // Tampered ciphertext, tampered enc, wrong store_uid, wrong client_op_id, wrong op.
    let mut bad_ct = make_env(&pub_key, "op-ct", now_ms + 10_000, "n-ct", oai_val);
    let mut ct_raw = URL_SAFE_NO_PAD.decode(&bad_ct.ciphertext_b64).expect("decode ct");
    ct_raw[0] ^= 0x01;
    bad_ct.ciphertext_b64 = URL_SAFE_NO_PAD.encode(ct_raw);
    let err = api_setup_secret_set_sealed(
        &env,
        ring,
        &bad_ct,
        SealedCommandMeta { store_uid: &store_uid, client_op_id: "op-ct", now_ms },
    )
    .expect_err("tampered ct");
    assert_eq!((err.status, err.code), (400, E_SEALED_ENVELOPE_INVALID));

    let mut bad_enc = make_env(&pub_key, "op-enc", now_ms + 10_000, "n-enc", oai_val);
    let mut enc_raw = URL_SAFE_NO_PAD.decode(&bad_enc.enc_b64).expect("decode enc");
    enc_raw[1] ^= 0x01;
    bad_enc.enc_b64 = URL_SAFE_NO_PAD.encode(enc_raw);
    assert_eq!(
        api_setup_secret_set_sealed(
            &env,
            ring,
            &bad_enc,
            SealedCommandMeta { store_uid: &store_uid, client_op_id: "op-enc", now_ms },
        )
        .unwrap_err()
        .code,
        E_SEALED_ENVELOPE_INVALID
    );

    let aad_env = make_env(&pub_key, "op-aad", now_ms + 10_000, "n-aad", oai_val);
    assert_eq!(
        api_setup_secret_set_sealed(
            &env,
            ring,
            &aad_env,
            SealedCommandMeta { store_uid: "other-store", client_op_id: "op-aad", now_ms },
        )
        .unwrap_err()
        .code,
        E_SEALED_ENVELOPE_INVALID
    );
    assert_eq!(
        api_setup_secret_set_sealed(
            &env,
            ring,
            &aad_env,
            SealedCommandMeta { store_uid: &store_uid, client_op_id: "other-op", now_ms },
        )
        .unwrap_err()
        .code,
        E_SEALED_ENVELOPE_INVALID
    );

    // Non-Owner human in multi-user store is rejected with 403 E_SEALED_FORBIDDEN.
    let boot_tenancy = StoreRoster::new(
        ["human:alice"],
        BTreeMap::from([("human:bob".into(), PrincipalRole::Member)]),
    );
    let alice_ctx = TrustedContext::for_turn(
        "human:alice",
        "human:alice",
        None,
        false,
        boot_tenancy,
    );
    ensure_store_members_table(&store).expect("members table");
    store.seed_owner("human:alice").unwrap();
    upsert_store_member(
        &store,
        &alice_ctx,
        StoreMember::new("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active, now_ms),
        None,
        now_ms,
    )
    .expect("upsert owner");
    upsert_store_member(
        &store,
        &alice_ctx,
        StoreMember::new("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active, now_ms),
        None,
        now_ms,
    )
    .expect("upsert member");
    let bob_env = make_env(&pub_key, "op-bob", now_ms + 10_000, "n-bob", oai_val);
    let bob_params = serde_json::to_value(&bob_env).expect("json");
    let bob_ctx = put_command_node(
        &store,
        "cmd:bob",
        "human:bob",
        OP_SETUP_SECRET_SET_SEALED,
        "op-bob",
        &bob_params,
    );
    let bob_err = handler.execute(&bob_ctx, bob_params).await.expect_err("non-owner denied");
    assert_eq!(bob_err.code, E_SEALED_FORBIDDEN);

    // Agent-owned command is rejected.
    let agent_ctx = put_command_node(
        &store,
        "cmd:agent",
        "agent:worker1",
        OP_SETUP_SECRET_SET_SEALED,
        "op-agent",
        &params,
    );
    assert!(handler.execute(&agent_ctx, params).await.is_err());

    // Vault & key modes are 0600, redaction registered, zero plaintext in Store.
    #[cfg(unix)]
    {
        assert_eq!(file_mode(&secrets.vault_path()), 0o600);
        assert_eq!(file_mode(&secrets.state_dir().join(VAULT_KEY_FILENAME)), 0o600);
    }
    assert!(!redact_secrets(&format!("k={ant_val} o={oai_val}")).contains(ant_val));
    assert!(!redact_secrets(&format!("k={ant_val} o={oai_val}")).contains(oai_val));
    assert_store_contains_none(&store, &[ant_val, oai_val]);

    // Live `setup.verify` with mock HTTP 200 reports Verified + ApiKey access.
    let mut vopts = SetupVerifyOptions::default();
    vopts.dns = Arc::new(StaticPublicDns);
    vopts.http = Arc::new(StaticStatusHttp(200));
    vopts.target = Some(SetupVerifyTarget::Secret);
    for spec in [&claude_spec, &codex_spec] {
        let vr = execute_setup_verify(
            SetupVerifyRequest {
                spec,
                enabled: true,
                secret_key: None,
                secret_store: secrets.as_ref(),
                probe: Arc::clone(&probe),
            },
            &vopts,
        )
        .await
        .expect("verify");
        assert!(vr.ok, "{vr:?}");
        assert_eq!(vr.status, SetupVerifyStatus::Verified);
        assert_eq!(vr.setup.as_ref().expect("setup").effective_access, EffectiveAccess::ApiKey);
    }

    // Rotation on TTL expiry (3,600 s) and on `boot_id` change invalidates prior key_id.
    let same = ring.current_or_rotate("boot-1", now_ms + HOST_SEAL_KEY_TTL_MS - 1).unwrap();
    assert_eq!(same.key_id, pub_key.key_id);
    let rotated_ttl = ring.current_or_rotate("boot-1", now_ms + HOST_SEAL_KEY_TTL_MS).unwrap();
    assert_ne!(rotated_ttl.key_id, pub_key.key_id);
    let rotated_boot = ring.current_or_rotate("boot-2", now_ms + HOST_SEAL_KEY_TTL_MS + 1).unwrap();
    assert_ne!(rotated_boot.key_id, rotated_ttl.key_id);
    let stale_err = api_setup_secret_set_sealed(
        &env,
        ring,
        &aad_env,
        SealedCommandMeta { store_uid: &store_uid, client_op_id: "op-aad", now_ms },
    )
    .expect_err("rotated key rejected");
    assert_eq!((stale_err.status, stale_err.code), (400, E_SEALED_KEY_UNKNOWN));
}

#[cfg(unix)]
#[tokio::test]
async fn t_cloud_06_device_code_scrubbed_env_provider_home_and_pgid_reap() {
    let tmp = make_tempdir("imp-c3-devcode-");
    let homes = tmp.path().join("provider-homes");
    let auth_flag = tmp.path().join("logged_in");
    let finish_flag = tmp.path().join("finish");
    let env_dump = tmp.path().join("env.txt");
    let gc_pid_file = tmp.path().join("gc.pid");
    let cli = tmp.path().join("fake-codex");

    fs::write(
        &cli,
        format!(
            "#!/bin/sh\nset -eu\ncase \"${{1:-}}\" in\n  --version) echo \"0.120.0\" ;;\n  status) [ -f '{flag}' ] ;;\n  login)\n    env > '{env}'\n    sleep 60 &\n    echo $! > '{gc}'\n    echo 'Ignore http://insecure.example/device'\n    echo 'Visit https://auth.example.com/device and enter code: ABCD-1234'\n    while [ ! -f '{fin}' ]; do sleep 0.02; done\n    printf '{{\"ok\":true}}' > \"$CODEX_HOME/auth.json\"\n    chmod 0644 \"$CODEX_HOME/auth.json\"\n    touch '{flag}'\n    ;;\nesac\n",
            flag = auth_flag.display(),
            env = env_dump.display(),
            gc = gc_pid_file.display(),
            fin = finish_flag.display(),
        ),
    )
    .expect("write cli");
    set_mode(&cli, 0o755);

    let mut spec = load_fixture_spec(
        &tmp.path().join("packages"),
        "codex",
        r#"
name = "codex"
version = "0.1.0"
[setup]
[[setup.requires_binaries]]
name = "Codex"
binary = "not-on-path-codex"
config_key = "binary_path"
[setup.auth]
label = "Codex"
probe_cmd = ["not-on-path-codex", "status"]
probe_format = "exit_code"
login_cmd = ["not-on-path-codex", "login"]
device_login_cmd = ["not-on-path-codex", "login", "--device-auth"]
loopback_callback = true
provider_home = "codex"
provider_home_env = "CODEX_HOME"
satisfies_secrets = ["OPENAI_API_KEY"]
[[setup.secrets]]
key = "OPENAI_API_KEY"
optional = true
"#,
    );
    spec.config = json!({ "binary_path": cli.to_string_lossy() });

    std::env::set_var("OPENAI_API_KEY", "canary-oai-must-not-leak");
    std::env::set_var("ANTHROPIC_API_KEY", "canary-ant-must-not-leak");
    let secrets = SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false);
    let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let exec = HostRecipeExecutor;
    let entries = vec![(spec.clone(), true)];
    let env = SetupApiEnv {
        is_untrusted: false,
        plugins: &entries,
        secret_store: &secrets,
        probe: probe.as_ref(),
        executor: &exec,
        store: None,
    };
    let mgr = SetupAuthManager::default().with_provider_homes_dir(homes.clone());

    let start = api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "codex",
        HttpSetupAuthBody {
            action: SetupAuthAction::DeviceLogin,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start device login");
    let sess = start.session.expect("session");
    assert_eq!(sess.state, SetupAuthSessionState::AwaitingUser);
    let ch = sess.challenge.expect("challenge");
    assert_eq!(ch.verification_url.as_deref(), Some("https://auth.example.com/device"));
    assert_eq!(ch.user_code.as_deref(), Some("ABCD-1234"));
    assert_eq!(ch.callback_mode, Some(SetupAuthCallbackMode::DeviceCode));

    let dumped = wait_for_file(&env_dump, Duration::from_secs(2)).await;
    assert!(!dumped.contains("OPENAI_API_KEY="), "leaked OPENAI_API_KEY");
    assert!(!dumped.contains("ANTHROPIC_API_KEY="), "leaked ANTHROPIC_API_KEY");
    assert!(dumped.lines().any(|l| l == "BROWSER=/bin/false"));
    let expected_home = homes.join("codex");
    assert!(dumped.lines().any(|l| l == format!("CODEX_HOME={}", expected_home.display())));
    assert_eq!(file_mode(&expected_home), 0o700);

    let gc1: u32 = wait_for_file(&gc_pid_file, Duration::from_secs(2)).await.trim().parse().unwrap();
    fs::write(&finish_flag, "1").expect("finish");
    let done = wait_for_state(
        &mgr,
        "codex",
        |s| !s.is_active(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(done.state, SetupAuthSessionState::Completed);
    assert_eq!(file_mode(&expected_home.join("auth.json")), 0o600);
    // Clean up background sleep from session 1 if still alive after normal exit.
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(gc1 as i32),
        nix::sys::signal::Signal::SIGKILL,
    );

    // Second session: cancel must reap grandchild PID within 2 s.
    let _ = fs::remove_file(&finish_flag);
    let _ = fs::remove_file(&gc_pid_file);
    let start2 = api_setup_auth_action(
        &env,
        Arc::clone(&probe),
        &mgr,
        "codex",
        HttpSetupAuthBody {
            action: SetupAuthAction::DeviceLogin,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start2");
    let sid2 = start2.session.unwrap().session_id;
    let gc2: u32 = wait_for_file(&gc_pid_file, Duration::from_secs(2)).await.trim().parse().unwrap();
    assert!(pid_is_alive(gc2));
    mgr.cancel_session("codex", Some(&sid2))
        .await
        .expect("cancel");
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!pid_is_alive(gc2), "grandchild PID {gc2} must be reaped on cancel");

    std::env::remove_var("OPENAI_API_KEY");
    std::env::remove_var("ANTHROPIC_API_KEY");
}

#[test]
fn t_cloud_07_pure_pre_parse_ssrf_matrix() {
    let port = 54545u16;
    let binding = LoopbackCallbackBinding {
        expected_host: "localhost".into(),
        bound_loopback_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        expected_port: port,
        expected_path: "/callback".into(),
        expected_state: Zeroizing::new(VALID_STATE.into()),
        child_pgid: 99999,
        redeemed: false,
        failed_attempts: 0,
        max_attempts: 3,
    };
    let extra_reserved = BTreeSet::from([7799u16]);
    let q = format!("code={SECRET_CODE}&state={VALID_STATE}");

    let mut cases: Vec<(String, &'static str)> = vec![
        // Scheme
        (format!("https://localhost:{port}/callback?{q}"), E_CALLBACK_SCHEME_DENIED),
        (format!("HTTP://localhost:{port}/callback?{q}"), E_CALLBACK_SCHEME_DENIED),
        ("file:///etc/passwd".into(), E_CALLBACK_SCHEME_DENIED),
        ("data:text/plain,hi".into(), E_CALLBACK_SCHEME_DENIED),
        ("unix:///tmp/sock".into(), E_CALLBACK_SCHEME_DENIED),
        // Host / WHATWG coercion / IPv6 / IMDS / RFC1918
        (format!("http://169.254.169.254/latest/meta-data/?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://169.254.169.254:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://2130706433:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://0x7f000001:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://0177.0.0.1:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://0.0.0.0:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://10.0.0.1:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://[::1]:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://[::ffff:127.0.0.1]:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://localhost.:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://localhost.evil.test:{port}/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://localhost:{port}\\evil/callback?{q}"), E_CALLBACK_HOST_DENIED),
        (format!("http://localhost:{port}?{q}"), E_CALLBACK_HOST_DENIED),
        // Byte hygiene / userinfo / fragment
        (String::new(), E_CALLBACK_MALFORMED),
        (format!("http://localhost:{port}/callback?{q}#access_token=xyz"), E_CALLBACK_MALFORMED),
        (format!("http://user:pass@localhost:{port}/callback?{q}"), E_CALLBACK_MALFORMED),
        (format!("http://localhost:{port}@evil.test/callback?{q}"), E_CALLBACK_MALFORMED),
        (format!("http://localhost:{port}/callback?{q} "), E_CALLBACK_MALFORMED),
        (format!("http://localhost:{port}/callback?{q}\r\nX-Inject: 1"), E_CALLBACK_MALFORMED),
        (format!("http://localhost:{port}/callback?{q}\0"), E_CALLBACK_MALFORMED),
        (format!("http://localhost:{port}/callback?code={}&state={VALID_STATE}", "a".repeat(4100)), E_CALLBACK_MALFORMED),
        // Port
        (format!("http://localhost/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        (format!("http://127.0.0.1:54546/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        (format!("http://127.0.0.1:01455/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        (format!("http://127.0.0.1:0{port}/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        (format!("http://127.0.0.1:80/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        (format!("http://127.0.0.1:+{port}/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        (format!("http://127.0.0.1:7799/callback?{q}"), E_CALLBACK_PORT_MISMATCH),
        // Path normalization bypasses
        (format!("http://localhost:{port}/callback\\..\\admin?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}//callback?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/./callback?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback/../admin?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback/../callback?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback/.?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback/..?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/%2fcallback?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/%2Fcallback?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback/%2e%2e/callback?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback/%2E?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback%5c?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/callback%00?{q}"), E_CALLBACK_PATH_MISMATCH),
        (format!("http://localhost:{port}/other?{q}"), E_CALLBACK_PATH_MISMATCH),
        // State & query allowlist
        (format!("http://localhost:{port}/callback?code={SECRET_CODE}&state=WRONG_STATE_12345"), E_CALLBACK_STATE_MISMATCH),
        (format!("http://localhost:{port}/callback?code={SECRET_CODE}"), E_CALLBACK_STATE_MISMATCH),
        (format!("http://localhost:{port}/callback?{q}&state={VALID_STATE}"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?{q}&evil=1"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?{q}&code=dup"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?{q}&error=access_denied"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?state={VALID_STATE}&error=a&error=b"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?state={VALID_STATE}"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?code=&state={VALID_STATE}"), E_CALLBACK_PARAM_DENIED),
        (format!("http://localhost:{port}/callback?code={}&state={VALID_STATE}", "c".repeat(2049)), E_CALLBACK_PARAM_DENIED),
    ];
    for &rp in RESERVED_LOOPBACK_PORTS {
        cases.push((format!("http://127.0.0.1:{rp}/callback?{q}"), E_CALLBACK_PORT_MISMATCH));
    }

    for (raw, expected_code) in cases {
        let err = validate_callback_url(&raw, &binding, &extra_reserved)
            .expect_err(&format!("expected rejection for {raw:?}"));
        assert_eq!(err.code, expected_code, "url={raw:?} got={err:?}");
        assert!(!err.message.contains(SECRET_CODE), "error leaked code: {err:?}");
        assert!(!err.message.contains(VALID_STATE), "error leaked state: {err:?}");
    }

    // Valid localhost / LOCALHOST / 127.0.0.1 with allowlisted query keys.
    for host in ["localhost", "LOCALHOST", "127.0.0.1"] {
        let url = format!("http://{host}:{port}/callback?{q}&scope=openid&iss=https%3A%2F%2Fauth.example.com");
        let ok = validate_callback_url(&url, &binding, &extra_reserved).expect("valid");
        assert!(matches!(ok, ValidatedCallback::Replay { .. }));
        assert!(!format!("{ok:?}").contains(SECRET_CODE));
    }

    // OAuth error sanitization (valid state required).
    let err_ok = validate_callback_url(
        &format!("http://localhost:{port}/callback?error=access_denied&state={VALID_STATE}"),
        &binding,
        &extra_reserved,
    )
    .expect("oauth error");
    assert!(matches!(err_ok, ValidatedCallback::OAuthError("access_denied")));
    let err_custom = validate_callback_url(
        &format!("http://localhost:{port}/callback?error={SECRET_CODE}&state={VALID_STATE}"),
        &binding,
        &extra_reserved,
    )
    .expect("custom oauth error");
    assert!(matches!(err_custom, ValidatedCallback::OAuthError("oauth_error")));

    // OOB code validation.
    assert!(validate_oob_code("ABCD1234#xyz._~+/=:-").is_ok());
    assert!(validate_oob_code("short77").is_err());
    assert!(validate_oob_code("ABCD1234\nrm").is_err());
    assert!(validate_oob_code("ABCD1234\r").is_err());
    assert!(validate_oob_code("ABCD 1234").is_err());
    assert!(validate_oob_code(&"a".repeat(1025)).is_err());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn t_cloud_07_live_loopback_lockout_redirect_sealed_and_toctou() {
    let tmp = make_tempdir("imp-c3-loopback-");
    let homes = tmp.path().join("provider-homes");
    let (decoy_port, decoy_hits, decoy_stop) =
        spawn_counting_listener(TcpListener::bind("127.0.0.1:0").expect("decoy"));
    let (imds_port, imds_hits, imds_stop) =
        spawn_counting_listener(TcpListener::bind("127.0.0.1:0").expect("imds"));

    let make_spec = |name: &str, cli_bin: &Path, oob: bool| {
        let mut spec = load_fixture_spec(
            &tmp.path().join("packages"),
            name,
            &format!(
                r#"
name = "{name}"
version = "0.1.0"
[setup]
[[setup.requires_binaries]]
name = "Fake CLI"
binary = "not-on-path-{name}"
config_key = "binary_path"
[setup.auth]
label = "Fake OAuth"
probe_cmd = ["not-on-path-{name}", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["not-on-path-{name}", "login"]
loopback_callback = true
oob_code_stdin = {oob}
provider_home = "claude"
provider_home_env = "CLAUDE_CONFIG_DIR"
satisfies_secrets = ["ANTHROPIC_API_KEY"]
[[setup.secrets]]
key = "ANTHROPIC_API_KEY"
optional = true
"#
            ),
        );
        spec.config = json!({ "binary_path": cli_bin.to_string_lossy() });
        spec
    };

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let store_uid = store.sync_meta().expect("sync_meta").store_uid;
    let secrets = Arc::new(SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false));
    let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let exec = HostRecipeExecutor;
    let caller = Caller::new(HOST_SEAL_KEY_WRITER_PRINCIPAL);
    let mgr = Arc::new(SetupAuthManager::default().with_provider_homes_dir(homes.clone()));

    // ── Session 1: 3-strike adversarial lockout & PGID reap (0 TCP connects) ──
    let s1_cfg = tmp.path().join("s1.json");
    let s1_port_f = tmp.path().join("s1.port");
    let s1_pid_f = tmp.path().join("s1.pid");
    let s1_req_f = tmp.path().join("s1.req");
    let s1_flag = tmp.path().join("s1.flag");
    fs::write(
        &s1_cfg,
        json!({
            "mode": "loopback",
            "port_file": s1_port_f,
            "pid_file": s1_pid_f,
            "req_file": s1_req_f,
            "auth_flag": s1_flag,
        })
        .to_string(),
    )
    .unwrap();
    let s1_cli = write_fake_cli_wrapper(tmp.path(), "s1-cli", &s1_cfg, &s1_flag);
    let s1_spec = make_spec("loop1", &s1_cli, false);
    let s1_entries = vec![(s1_spec, true)];
    let s1_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &s1_entries,
        secret_store: secrets.as_ref(),
        probe: probe.as_ref(),
        executor: &exec,
        store: Some((&store, &caller)),
    };
    api_setup_auth_action(
        &s1_env,
        Arc::clone(&probe),
        &mgr,
        "loop1",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start s1");
    let s1_view = wait_for_state(
        &mgr,
        "loop1",
        |s| s == SetupAuthSessionState::AwaitingCallback || !s.is_active(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(s1_view.state, SetupAuthSessionState::AwaitingCallback, "{s1_view:?}");
    let s1_port: u16 = wait_for_file(&s1_port_f, Duration::from_secs(2)).await.trim().parse().unwrap();
    let s1_pid: u32 = wait_for_file(&s1_pid_f, Duration::from_secs(2)).await.trim().parse().unwrap();

    // Unconfirmed -> 403 (does not spend attempt).
    let unconf = api_setup_auth_callback(
        &s1_env,
        Arc::clone(&probe),
        &mgr,
        "loop1",
        HttpSetupAuthCallbackBody {
            session_id: s1_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://localhost:{s1_port}/callback?code={SECRET_CODE}&state={VALID_STATE}"
            ))),
            authorization_code: None,
            confirmed: false,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("unconfirmed");
    assert_eq!((unconf.status, unconf.code), (403, E_CALLBACK_FORBIDDEN));

    let e1 = api_setup_auth_callback(
        &s1_env,
        Arc::clone(&probe),
        &mgr,
        "loop1",
        HttpSetupAuthCallbackBody {
            session_id: s1_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://127.0.0.1:{decoy_port}/callback?code={SECRET_CODE}&state={VALID_STATE}"
            ))),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("wrong port");
    assert_eq!((e1.status, e1.code, e1.remaining_attempts), (400, E_CALLBACK_PORT_MISMATCH, Some(2)));

    let e2 = api_setup_auth_callback(
        &s1_env,
        Arc::clone(&probe),
        &mgr,
        "loop1",
        HttpSetupAuthCallbackBody {
            session_id: s1_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://2130706433:{s1_port}/callback?code={SECRET_CODE}&state={VALID_STATE}"
            ))),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("integer IP");
    assert_eq!((e2.status, e2.code, e2.remaining_attempts), (400, E_CALLBACK_HOST_DENIED, Some(1)));

    let e3 = api_setup_auth_callback(
        &s1_env,
        Arc::clone(&probe),
        &mgr,
        "loop1",
        HttpSetupAuthCallbackBody {
            session_id: s1_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://localhost:{s1_port}/callback?code={SECRET_CODE}&state=BAD_STATE_1234567"
            ))),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("3rd strike locks");
    assert_eq!((e3.status, e3.code, e3.remaining_attempts), (423, E_CALLBACK_LOCKED, Some(0)));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!pid_is_alive(s1_pid), "locked session must reap child PGID");
    assert!(!s1_req_f.exists(), "child must receive 0 connections");

    let e4 = api_setup_auth_callback(
        &s1_env,
        Arc::clone(&probe),
        &mgr,
        "loop1",
        HttpSetupAuthCallbackBody {
            session_id: s1_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://localhost:{s1_port}/callback?code={SECRET_CODE}&state={VALID_STATE}"
            ))),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("4th stays locked");
    assert_eq!((e4.status, e4.code), (423, E_CALLBACK_LOCKED));

    // ── Session 2: valid replay, 302 NOT followed, unused oob stdin closed, 0600, zero leak ──
    let s2_cfg = tmp.path().join("s2.json");
    let s2_port_f = tmp.path().join("s2.port");
    let s2_req_f = tmp.path().join("s2.req");
    let s2_flag = tmp.path().join("s2.flag");
    let s2_eof_f = tmp.path().join("s2.eof");
    fs::write(
        &s2_cfg,
        json!({
            "mode": "loopback",
            "port_file": s2_port_f,
            "req_file": s2_req_f,
            "auth_flag": s2_flag,
            "stdin_eof_file": s2_eof_f,
            "redirect_location": format!("http://127.0.0.1:{imds_port}/latest/meta-data/"),
            "echo_secret": true,
            "write_cred_env": "CLAUDE_CONFIG_DIR",
        })
        .to_string(),
    )
    .unwrap();
    let s2_cli = write_fake_cli_wrapper(tmp.path(), "s2-cli", &s2_cfg, &s2_flag);
    let s2_spec = make_spec("loop2", &s2_cli, true);
    let s2_entries = vec![(s2_spec, true)];
    let s2_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &s2_entries,
        secret_store: secrets.as_ref(),
        probe: probe.as_ref(),
        executor: &exec,
        store: Some((&store, &caller)),
    };
    api_setup_auth_action(
        &s2_env,
        Arc::clone(&probe),
        &mgr,
        "loop2",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start s2");
    let s2_view = wait_for_state(
        &mgr,
        "loop2",
        |s| s == SetupAuthSessionState::AwaitingCallback || !s.is_active(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(s2_view.state, SetupAuthSessionState::AwaitingCallback, "{s2_view:?}");
    let s2_port: u16 = wait_for_file(&s2_port_f, Duration::from_secs(2)).await.trim().parse().unwrap();
    // Unused piped stdin was closed when loopback redirect_uri bound.
    assert_eq!(wait_for_file(&s2_eof_f, Duration::from_secs(2)).await, "eof:0");
    // `state` appears ONLY in `challenge.verification_url`, never in `output_lines`.
    assert!(s2_view.output_lines.iter().all(|l| !l.contains(VALID_STATE)));
    let ch2 = s2_view.challenge.as_ref().expect("challenge");
    assert_eq!(ch2.callback_mode, Some(SetupAuthCallbackMode::LoopbackUrl));
    assert_eq!(ch2.expected_callback_origin.as_deref(), Some(format!("http://localhost:{s2_port}").as_str()));
    assert_eq!(ch2.expected_callback_path.as_deref(), Some("/callback"));
    assert_eq!(ch2.remaining_attempts, Some(3));
    assert!(ch2.verification_url.as_deref().unwrap().contains(VALID_STATE));

    let valid_cb = format!("http://localhost:{s2_port}/callback?code={SECRET_CODE}&state={VALID_STATE}");
    let ok_res = api_setup_auth_callback(
        &s2_env,
        Arc::clone(&probe),
        &mgr,
        "loop2",
        HttpSetupAuthCallbackBody {
            session_id: s2_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(valid_cb.clone())),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect("valid callback");
    assert!(ok_res.ok && !ok_res.pending, "{ok_res:?}");
    assert_eq!(ok_res.session.as_ref().unwrap().state, SetupAuthSessionState::Completed);
    assert_eq!(ok_res.verify.as_ref().unwrap().status, SetupVerifyStatus::Verified);
    assert_eq!(ok_res.setup.as_ref().unwrap().effective_access, EffectiveAccess::CliLogin);
    assert_eq!(file_mode(&homes.join("claude/credentials.json")), 0o600);

    let resp_json = serde_json::to_string(&ok_res).expect("json");
    assert!(!resp_json.contains(SECRET_CODE), "response leaked code: {resp_json}");
    assert!(!resp_json.contains(VALID_STATE), "response leaked state: {resp_json}");
    assert!(!resp_json.contains("SHOULD_NOT_REFLECT_BODY"), "response reflected body");

    let req_seen = fs::read_to_string(&s2_req_f).expect("req seen");
    let req_low = req_seen.to_ascii_lowercase();
    assert!(req_seen.starts_with(&format!("GET /callback?code={SECRET_CODE}&state={VALID_STATE} ")));
    assert!(req_low.contains(&format!("host: localhost:{s2_port}\r\n")), "{req_seen}");
    assert!(req_low.contains("connection: close\r\n"), "{req_seen}");

    // Second replay -> 409 E_CALLBACK_ALREADY_REDEEMED.
    let dup = api_setup_auth_callback(
        &s2_env,
        Arc::clone(&probe),
        &mgr,
        "loop2",
        HttpSetupAuthCallbackBody {
            session_id: s2_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(valid_cb)),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("duplicate replay");
    assert_eq!((dup.status, dup.code), (409, E_CALLBACK_ALREADY_REDEEMED));

    // ── Session 3: Direct-Store HPKE `setup.auth_callback_sealed` ──
    let s3_cfg = tmp.path().join("s3.json");
    let s3_port_f = tmp.path().join("s3.port");
    let s3_flag = tmp.path().join("s3.flag");
    fs::write(
        &s3_cfg,
        json!({ "mode": "loopback", "port_file": s3_port_f, "auth_flag": s3_flag }).to_string(),
    )
    .unwrap();
    let s3_cli = write_fake_cli_wrapper(tmp.path(), "s3-cli", &s3_cfg, &s3_flag);
    let s3_spec = make_spec("loop3", &s3_cli, false);
    let s3_entries = vec![(s3_spec, true)];
    let s3_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &s3_entries,
        secret_store: secrets.as_ref(),
        probe: probe.as_ref(),
        executor: &exec,
        store: Some((&store, &caller)),
    };
    api_setup_auth_action(
        &s3_env,
        Arc::clone(&probe),
        &mgr,
        "loop3",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start s3");
    let s3_view = wait_for_state(
        &mgr,
        "loop3",
        |s| s == SetupAuthSessionState::AwaitingCallback || !s.is_active(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(s3_view.state, SetupAuthSessionState::AwaitingCallback);
    let s3_port: u16 = wait_for_file(&s3_port_f, Duration::from_secs(2)).await.trim().parse().unwrap();

    let now_ms = 1_700_000_000_000i64;
    let pk = mgr
        .seal_keyring()
        .publish_to_store(&store, &caller, "boot-1", now_ms)
        .expect("publish");
    let cb_payload = SealedAuthCallbackPayload {
        plugin: "loop3".into(),
        session_id: s3_view.session_id.clone(),
        callback_url: Some(Zeroizing::new(format!(
            "http://127.0.0.1:{s3_port}/callback?code={SECRET_CODE}&state={VALID_STATE}"
        ))),
        authorization_code: None,
        confirmed: true,
        exp_ms: now_ms + 30_000,
        nonce: "cb-nonce-1".into(),
    };
    let sealed_cb = seal_host_envelope(
        &pk,
        &store_uid,
        "op-cb-1",
        OP_SETUP_AUTH_CALLBACK_SEALED,
        &serde_json::to_vec(&cb_payload).unwrap(),
    )
    .expect("seal cb");
    let mut rt_raw = PluginCommandRuntime::default()
        .with_secret_store(Arc::clone(&secrets))
        .with_probe(Arc::clone(&probe))
        .with_plugins_override(s3_entries.clone());
    rt_raw.setup_auth = Arc::clone(&mgr);
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::new(rt_raw)).expect("register");
    let cb_handler = reg.resolve(OP_SETUP_AUTH_CALLBACK_SEALED).expect("cb handler");
    let cb_params = serde_json::to_value(&sealed_cb).unwrap();
    let cb_ctx = put_command_node(
        &store,
        "cmd:cb-1",
        "human:owner",
        OP_SETUP_AUTH_CALLBACK_SEALED,
        "op-cb-1",
        &cb_params,
    );
    store.seed_owner("human:owner").unwrap();
    let cb_out = cb_handler.execute(&cb_ctx, cb_params).await.expect("sealed cb ok");
    assert_eq!(cb_out["ok"], true);
    assert!(!cb_out.to_string().contains(SECRET_CODE));
    assert!(!cb_out.to_string().contains(VALID_STATE));

    // ── Session 4: foreign-PID port advertised at capture fails closed ──
    let s4_cfg = tmp.path().join("s4.json");
    let s4_flag = tmp.path().join("s4.flag");
    fs::write(
        &s4_cfg,
        json!({ "mode": "advertise_foreign", "foreign_port": decoy_port }).to_string(),
    )
    .unwrap();
    let s4_cli = write_fake_cli_wrapper(tmp.path(), "s4-cli", &s4_cfg, &s4_flag);
    let s4_spec = make_spec("loop4", &s4_cli, false);
    let s4_entries = vec![(s4_spec, true)];
    let s4_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &s4_entries,
        secret_store: secrets.as_ref(),
        probe: probe.as_ref(),
        executor: &exec,
        store: Some((&store, &caller)),
    };
    api_setup_auth_action(
        &s4_env,
        Arc::clone(&probe),
        &mgr,
        "loop4",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start s4");
    let s4_done = wait_for_state(&mgr, "loop4", |s| !s.is_active(), Duration::from_secs(5)).await;
    assert_eq!(s4_done.state, SetupAuthSessionState::Failed);

    // ── Session 5: TOCTOU (child drops <P>, foreign PID re-binds <P> before replay) ──
    let s5_cfg = tmp.path().join("s5.json");
    let s5_port_f = tmp.path().join("s5.port");
    let s5_close = tmp.path().join("s5.close");
    let s5_closed = tmp.path().join("s5.closed");
    let s5_flag = tmp.path().join("s5.flag");
    fs::write(
        &s5_cfg,
        json!({
            "mode": "loopback",
            "port_file": s5_port_f,
            "close_signal": s5_close,
            "closed_ack": s5_closed,
        })
        .to_string(),
    )
    .unwrap();
    let s5_cli = write_fake_cli_wrapper(tmp.path(), "s5-cli", &s5_cfg, &s5_flag);
    let s5_spec = make_spec("loop5", &s5_cli, false);
    let s5_entries = vec![(s5_spec, true)];
    let s5_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &s5_entries,
        secret_store: secrets.as_ref(),
        probe: probe.as_ref(),
        executor: &exec,
        store: Some((&store, &caller)),
    };
    api_setup_auth_action(
        &s5_env,
        Arc::clone(&probe),
        &mgr,
        "loop5",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start s5");
    let s5_view = wait_for_state(
        &mgr,
        "loop5",
        |s| s == SetupAuthSessionState::AwaitingCallback || !s.is_active(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(s5_view.state, SetupAuthSessionState::AwaitingCallback);
    let s5_port: u16 = wait_for_file(&s5_port_f, Duration::from_secs(2)).await.trim().parse().unwrap();
    fs::write(&s5_close, "1").unwrap();
    let _ = wait_for_file(&s5_closed, Duration::from_secs(2)).await;
    let foreign_listener =
        TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), s5_port))
            .expect("foreign rebind <P>");
    let (_, foreign_hits, foreign_stop) = spawn_counting_listener(foreign_listener);

    let toctou_err = api_setup_auth_callback(
        &s5_env,
        Arc::clone(&probe),
        &mgr,
        "loop5",
        HttpSetupAuthCallbackBody {
            session_id: s5_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://localhost:{s5_port}/callback?code={SECRET_CODE}&state={VALID_STATE}"
            ))),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("TOCTOU must reject");
    assert_eq!((toctou_err.status, toctou_err.code), (410, E_CALLBACK_LISTENER_GONE));

    // Also verify OAuth `error=access_denied` cancels & reaps cleanly with 0 replay.
    let oauth_err = api_setup_auth_callback(
        &s5_env,
        Arc::clone(&probe),
        &mgr,
        "loop5",
        HttpSetupAuthCallbackBody {
            session_id: s5_view.session_id.clone(),
            callback_url: Some(Zeroizing::new(format!(
                "http://localhost:{s5_port}/callback?error=access_denied&state={VALID_STATE}"
            ))),
            authorization_code: None,
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("oauth error");
    assert_eq!((oauth_err.status, oauth_err.code), (400, E_CALLBACK_OAUTH_ERROR));
    assert!(oauth_err.message.contains("access_denied"));

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(decoy_hits.load(Ordering::SeqCst), 0, "decoy received TCP connection");
    assert_eq!(imds_hits.load(Ordering::SeqCst), 0, "302 redirect to IMDS was followed");
    assert_eq!(foreign_hits.load(Ordering::SeqCst), 0, "TOCTOU foreign socket hit");
    assert_store_contains_none(&store, &[SECRET_CODE, VALID_STATE, "SHOULD_NOT_REFLECT_BODY"]);

    decoy_stop.cancel();
    imds_stop.cancel();
    foreign_stop.cancel();
    mgr.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn t_cloud_07_oob_code_bridge_and_stdin_null_default() {
    let tmp = make_tempdir("imp-c3-oob-");
    let secrets = SecretStore::vault_only(tmp.path().join("secrets")).with_env_fallback(false);
    let probe: Arc<dyn SetupProbe> = Arc::new(HostSetupProbe::default());
    let exec = HostRecipeExecutor;
    let mgr = SetupAuthManager::default();

    // 1. `oob_code_stdin = false` spawns with `ChildStdio::Null` (immediate EOF, empty stdin).
    let null_cfg = tmp.path().join("null.json");
    let null_stdin = tmp.path().join("null.stdin");
    let null_flag = tmp.path().join("null.flag");
    fs::write(&null_cfg, json!({ "mode": "oob", "stdin_file": null_stdin }).to_string()).unwrap();
    let null_cli = write_fake_cli_wrapper(tmp.path(), "null-cli", &null_cfg, &null_flag);
    let mut null_spec = load_fixture_spec(
        &tmp.path().join("packages"),
        "ooboff",
        r#"
name = "ooboff"
version = "0.1.0"
[setup]
[[setup.requires_binaries]]
name = "OobOff"
binary = "not-on-path-ooboff"
config_key = "binary_path"
[setup.auth]
label = "OobOff"
probe_cmd = ["not-on-path-ooboff", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["not-on-path-ooboff", "login"]
loopback_callback = true
oob_code_stdin = false
"#,
    );
    null_spec.config = json!({ "binary_path": null_cli.to_string_lossy() });
    let null_entries = vec![(null_spec, true)];
    let null_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &null_entries,
        secret_store: &secrets,
        probe: probe.as_ref(),
        executor: &exec,
        store: None,
    };
    api_setup_auth_action(
        &null_env,
        Arc::clone(&probe),
        &mgr,
        "ooboff",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start ooboff");
    let null_done = wait_for_state(&mgr, "ooboff", |s| !s.is_active(), Duration::from_secs(5)).await;
    assert_eq!(null_done.state, SetupAuthSessionState::Completed);
    assert_eq!(fs::read_to_string(&null_stdin).expect("stdin file"), "");

    // 2. `oob_code_stdin = true` pipes stdin, rejects newline injection, delivers once, zero echo.
    let oob_cfg = tmp.path().join("oob.json");
    let oob_stdin = tmp.path().join("oob.stdin");
    let oob_flag = tmp.path().join("oob.flag");
    fs::write(
        &oob_cfg,
        json!({ "mode": "oob", "stdin_file": oob_stdin, "auth_flag": oob_flag }).to_string(),
    )
    .unwrap();
    let oob_cli = write_fake_cli_wrapper(tmp.path(), "oob-cli", &oob_cfg, &oob_flag);
    let mut oob_spec = load_fixture_spec(
        &tmp.path().join("packages"),
        "oobon",
        r#"
name = "oobon"
version = "0.1.0"
[setup]
[[setup.requires_binaries]]
name = "OobOn"
binary = "not-on-path-oobon"
config_key = "binary_path"
[setup.auth]
label = "OobOn"
probe_cmd = ["not-on-path-oobon", "status"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["not-on-path-oobon", "login"]
oob_code_stdin = true
"#,
    );
    oob_spec.config = json!({ "binary_path": oob_cli.to_string_lossy() });
    let oob_entries = vec![(oob_spec, true)];
    let oob_env = SetupApiEnv {
        is_untrusted: false,
        plugins: &oob_entries,
        secret_store: &secrets,
        probe: probe.as_ref(),
        executor: &exec,
        store: None,
    };
    api_setup_auth_action(
        &oob_env,
        Arc::clone(&probe),
        &mgr,
        "oobon",
        HttpSetupAuthBody {
            action: SetupAuthAction::Login,
            confirmed: true,
            session_id: None,
            headless: Some(true),
            preset: None,
        },
        &SetupAuthExecOptions { headless_or_remote: true, on_complete: None },
    )
    .await
    .expect("start oobon");
    let oob_view = wait_for_state(
        &mgr,
        "oobon",
        |s| s == SetupAuthSessionState::AwaitingCode || !s.is_active(),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(oob_view.state, SetupAuthSessionState::AwaitingCode);
    assert_eq!(
        oob_view.challenge.as_ref().unwrap().callback_mode,
        Some(SetupAuthCallbackMode::OobCode)
    );

    let bad = api_setup_auth_callback(
        &oob_env,
        Arc::clone(&probe),
        &mgr,
        "oobon",
        HttpSetupAuthCallbackBody {
            session_id: oob_view.session_id.clone(),
            callback_url: None,
            authorization_code: Some(Zeroizing::new("OOB_BAD_1\ninjected".into())),
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("newline rejected");
    assert_eq!((bad.status, bad.code, bad.remaining_attempts), (400, E_CALLBACK_MALFORMED, Some(2)));

    let oob_code = "OOB_SECRET_12345#xyz";
    let ok = api_setup_auth_callback(
        &oob_env,
        Arc::clone(&probe),
        &mgr,
        "oobon",
        HttpSetupAuthCallbackBody {
            session_id: oob_view.session_id.clone(),
            callback_url: None,
            authorization_code: Some(Zeroizing::new(oob_code.into())),
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect("valid oob");
    assert!(ok.ok && !ok.pending, "{ok:?}");
    assert_eq!(fs::read_to_string(&oob_stdin).unwrap(), format!("{oob_code}\n"));
    assert!(!serde_json::to_string(&ok).unwrap().contains(oob_code));

    let dup = api_setup_auth_callback(
        &oob_env,
        Arc::clone(&probe),
        &mgr,
        "oobon",
        HttpSetupAuthCallbackBody {
            session_id: oob_view.session_id,
            callback_url: None,
            authorization_code: Some(Zeroizing::new(oob_code.into())),
            confirmed: true,
        },
        &SetupAuthCallbackOptions::default(),
    )
    .await
    .expect_err("oob replay");
    assert_eq!((dup.status, dup.code), (409, E_CALLBACK_ALREADY_REDEEMED));
}

#[cfg(unix)]
#[test]
fn t_cloud_08_provider_homes_scoping_and_hpke_secret_transfer() {
    let tmp = make_tempdir("imp-c3-transfer-");
    let src_homes = tmp.path().join("src-homes");
    let dst_homes = tmp.path().join("dst-homes");
    for bad in ["../evil", "a/b", "UPPER", "", ".hidden", "-dash"] {
        assert!(ensure_provider_home_dir(&src_homes, bad).is_err(), "bad={bad}");
    }
    let claude_home = ensure_provider_home_dir(&src_homes, "claude").expect("claude home");
    assert_eq!(file_mode(&src_homes), 0o700);
    assert_eq!(file_mode(&claude_home), 0o700);

    // Excluded cache dir with large file is ignored; 0644 cred is normalized to 0600.
    let cache_dir = claude_home.join("cache");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(cache_dir.join("big.bin"), vec![0u8; (MAX_PROVIDER_AUTH_BUNDLE_BYTES as usize) + 10]).unwrap();
    let cred = claude_home.join("oauth.json");
    let cred_secret = r#"{"oauth":"CLAUDE_OAUTH_SECRET_55"}"#;
    fs::write(&cred, cred_secret).unwrap();
    set_mode(&cred, 0o644);
    assert_eq!(normalize_provider_home_modes(&claude_home).expect("normalize"), 1);
    assert_eq!(file_mode(&cred), 0o600);

    // Oversized non-excluded file rejected.
    let big = claude_home.join("too_big.bin");
    fs::write(&big, vec![1u8; (MAX_PROVIDER_AUTH_BUNDLE_BYTES as usize) + 1]).unwrap();
    set_mode(&big, 0o600);
    assert!(normalize_provider_home_modes(&claude_home).is_err());
    fs::remove_file(&big).unwrap();

    // Planted symlink rejected by both normalize and HpkeSecretTransfer.
    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, "secret-outside").unwrap();
    let link = claude_home.join("link.json");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(normalize_provider_home_modes(&claude_home).is_err());

    let src_store = SecretStore::vault_only(tmp.path().join("src-secrets"));
    let dst_store = SecretStore::vault_only(tmp.path().join("dst-secrets"));
    let ant_val = "sk-ant-transfer-1111";
    let oai_val = "sk-oai-stay-home-2222";
    src_store
        .set_secret("ANTHROPIC_API_KEY", ant_val, SetSecretOptions::for_plugin("claude"))
        .unwrap();
    src_store
        .set_secret("OPENAI_API_KEY", oai_val, SetSecretOptions::for_plugin("codex"))
        .unwrap();

    let now_ms = epoch_now_ms();
    let dst_ring = HostSealKeyring::new();
    let dst_pk = dst_ring.current_or_rotate("dst-boot", now_ms).unwrap();
    let req = SecretTransferRequest {
        target_seal_key: dst_pk,
        target_store_uid: "dst-store-uid".into(),
        target_instance_id: "inst-dst-1".into(),
        expected_instance_id: "inst-dst-1".into(),
        client_op_id: "mig-1".into(),
        secret_keys: vec!["ANTHROPIC_API_KEY".into()],
        include_provider_auth: vec!["claude".into()],
        provider_homes_dir: Some(src_homes.clone()),
        now_ms,
        exp_ms: now_ms + 30_000,
    };
    let gate = OneWayGate::confirmed(Some("human:owner".into()));

    // Unconfirmed OneWay gate rejected.
    assert_eq!(
        HpkeSecretTransfer::seal_package(&src_store, &OneWayGate::unconfirmed(), &req)
            .unwrap_err()
            .status,
        403
    );
    // Mismatched instance_id rejected.
    let mut bad_inst = req.clone();
    bad_inst.target_instance_id = "inst-evil".into();
    assert!(HpkeSecretTransfer::seal_package(&src_store, &gate, &bad_inst).is_err());
    // Planted symlink rejected fail-closed.
    assert!(HpkeSecretTransfer::seal_package(&src_store, &gate, &req).is_err());
    fs::remove_file(&link).unwrap();

    // Insecure 0644 file rejected on transfer pack.
    set_mode(&cred, 0o644);
    assert!(HpkeSecretTransfer::seal_package(&src_store, &gate, &req).is_err());
    set_mode(&cred, 0o600);

    // Valid transfer via `SecretTransferHook`.
    struct LocalHook<'a> {
        ring: &'a HostSealKeyring,
        dst_store: &'a SecretStore,
        dst_homes: &'a Path,
        now_ms: i64,
        verify_ok: bool,
    }
    impl SecretTransferHook for LocalHook<'_> {
        fn deliver_and_verify(
            &self,
            package: &SealedSecretTransferPackage,
        ) -> Result<SecretTransferOutcome, String> {
            let wire = serde_json::to_string(package).map_err(|e| e.to_string())?;
            assert!(!wire.contains("sk-ant-transfer-1111"));
            assert!(!wire.contains("sk-oai-stay-home-2222"));
            assert!(!wire.contains("CLAUDE_OAUTH_SECRET_55"));
            let mut out = HpkeSecretTransfer::install_package(InstallTransferRequest {
                keyring: self.ring,
                secret_store: self.dst_store,
                provider_homes_dir: Some(self.dst_homes),
                package,
                store_uid: "dst-store-uid",
                expected_instance_id: "inst-dst-1",
                now_ms: self.now_ms,
            })
            .map_err(|e| e.to_string())?;
            // Replay of same package must fail with 409.
            let rep = HpkeSecretTransfer::install_package(InstallTransferRequest {
                keyring: self.ring,
                secret_store: self.dst_store,
                provider_homes_dir: Some(self.dst_homes),
                package,
                store_uid: "dst-store-uid",
                expected_instance_id: "inst-dst-1",
                now_ms: self.now_ms,
            })
            .expect_err("replay rejected");
            assert_eq!((rep.status, rep.code), (409, E_SEALED_ENVELOPE_REPLAY));
            out.verified = self.verify_ok;
            Ok(out)
        }
    }

    let outcome = HpkeSecretTransfer::transfer_and_verify(
        &src_store,
        &gate,
        &req,
        &LocalHook {
            ring: &dst_ring,
            dst_store: &dst_store,
            dst_homes: &dst_homes,
            now_ms,
            verify_ok: true,
        },
    )
    .expect("transfer ok");
    assert_eq!(outcome.transferred_keys, vec!["ANTHROPIC_API_KEY"]);
    assert_eq!(outcome.transferred_providers, vec!["claude"]);
    assert!(outcome.verified);

    // Only ANTHROPIC_API_KEY arrived; OPENAI_API_KEY stayed behind; source untouched.
    let dst_keys: Vec<String> = dst_store.list_secrets().unwrap().into_iter().map(|m| m.key).collect();
    assert_eq!(dst_keys, vec!["ANTHROPIC_API_KEY"]);
    assert_eq!(src_store.list_secrets().unwrap().len(), 2);
    let dst_cred = dst_homes.join("claude/oauth.json");
    assert_eq!(file_mode(&dst_cred), 0o600);
    assert_eq!(fs::read_to_string(&dst_cred).unwrap(), cred_secret);
    assert!(!dst_homes.join("claude/cache").exists());
    assert!(cred.exists());

    // `verified: false` fails closed.
    assert!(HpkeSecretTransfer::transfer_and_verify(
        &src_store,
        &gate,
        &req,
        &LocalHook {
            ring: &dst_ring,
            dst_store: &dst_store,
            dst_homes: &dst_homes,
            now_ms,
            verify_ok: false,
        },
    )
    .is_err());
}

#[test]
fn provider_manifests_declare_expected_setup_auth_metadata() {
    let root = repo_root();
    let parse = |name: &str| {
        let p = root.join(format!("packages/{name}/plugin.toml"));
        let raw = fs::read_to_string(&p).expect("read plugin.toml");
        let (spec, _) =
            parse_plugin_manifest_str(name, p.parent().unwrap(), &raw, None).expect("parse");
        let setup = spec.setup.as_ref().expect("setup");
        validate_manifest_setup(name, setup, &spec.cmd, &spec.env).expect("validate");
        spec
    };

    let claude = parse("claude");
    let ca = claude.setup.unwrap().auth.expect("claude auth");
    assert!(ca.loopback_callback && ca.oob_code_stdin);
    assert_eq!(ca.provider_home.as_deref(), Some("claude"));
    assert_eq!(ca.provider_home_env.as_deref(), Some("CLAUDE_CONFIG_DIR"));

    let codex = parse("codex");
    let xa = codex.setup.unwrap().auth.expect("codex auth");
    assert!(xa.loopback_callback && !xa.oob_code_stdin);
    assert_eq!(xa.device_login_cmd, vec!["codex", "login", "--device-auth"]);
    assert_eq!(xa.provider_home.as_deref(), Some("codex"));
    assert_eq!(xa.provider_home_env.as_deref(), Some("CODEX_HOME"));

    let gemini = parse("gemini");
    assert!(gemini.setup.unwrap().auth.is_none(), "gemini stays API-only");

    let acp = parse("acp");
    let aa = acp.setup.unwrap().auth.expect("acp auth");
    let agy = aa.presets.get("agy").expect("agy preset");
    assert_eq!(agy.login_cmd, vec!["agy", "login"]);
    assert_eq!(agy.device_login_cmd, vec!["agy", "login", "--no-browser"]);
    assert!(agy.loopback_callback && agy.oob_code_stdin);
    assert_eq!(agy.provider_home.as_deref(), Some("agy"));
    assert_eq!(agy.provider_home_env.as_deref(), Some("XDG_CONFIG_HOME"));

    let gem = aa.presets.get("gemini").expect("gemini preset");
    assert_eq!(gem.login_cmd, vec!["gemini"]);
    assert!(gem.loopback_callback && gem.oob_code_stdin);
    assert_eq!(gem.provider_home.as_deref(), Some("gemini"));

    let oc = aa.presets.get("opencode").expect("opencode preset");
    assert_eq!(oc.login_cmd, vec!["opencode", "auth", "login"]);
    assert!(oc.device_login_cmd.is_empty());
    assert!(oc.loopback_callback && oc.oob_code_stdin);
    assert_eq!(oc.provider_home.as_deref(), Some("opencode"));
    assert_eq!(oc.provider_home_env.as_deref(), Some("XDG_DATA_HOME"));

    // Negative manifest validation checks.
    let tmp = make_tempdir("imp-c3-bad-manifest-");
    for extra in [
        r#"provider_home = "../evil""#,
        r#"provider_home_env = "XDG_CONFIG_HOME""#,
        "provider_home = \"ok\"\nprovider_home_env = \"LD_PRELOAD\"",
        "provider_home = \"ok\"\nprovider_home_env = \"HOME\"",
        "provider_home = \"ok\"\nprovider_home_env = \"CARGO_HOME\"",
        "provider_home = \"ok\"\nprovider_home_env = \"IMP_HOME\"",
        "provider_home = \"ok\"\nprovider_home_env = \"PATH\"",
    ] {
        let src = format!(
            "name = \"bad\"\nversion = \"0.1.0\"\n[setup]\n[setup.auth]\nlogin_cmd = [\"cli\", \"login\"]\n{extra}\n"
        );
        let res = parse_plugin_manifest_str("bad", tmp.path(), &src, None).and_then(|(s, _)| {
            validate_manifest_setup("bad", s.setup.as_ref().unwrap(), &s.cmd, &s.env)
        });
        assert!(res.is_err(), "expected invalid manifest for: {extra}");
    }
}

#[derive(Clone)]
enum SealedNodeOverride {
    Node(Node),
    Err(String),
}

struct SealedOverlayBackend {
    inner: MemoryBackend,
    node_overrides: std::sync::Mutex<BTreeMap<String, SealedNodeOverride>>,
    fail_store_members: std::sync::Mutex<Option<String>>,
}

impl SealedOverlayBackend {
    fn new() -> Self {
        Self {
            inner: MemoryBackend::new(),
            node_overrides: std::sync::Mutex::new(BTreeMap::new()),
            fail_store_members: std::sync::Mutex::new(None),
        }
    }

    fn set_node_override(&self, id: &str, ov: SealedNodeOverride) {
        self.node_overrides
            .lock()
            .unwrap()
            .insert(id.to_string(), ov);
    }

    fn clear_node_override(&self, id: &str) {
        self.node_overrides.lock().unwrap().remove(id);
    }

    fn set_fail_store_members(&self, err: Option<&str>) {
        *self.fail_store_members.lock().unwrap() = err.map(str::to_string);
    }
}

impl StoreBackend for SealedOverlayBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.inner.commit(preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_with_meta(caller, preconditions, ops, meta)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<CommitResult, CommitError> {
        self.inner
            .commit_as_caller(caller, preconditions, ops, delegated_tags)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            if let Some(ov) = self.node_overrides.lock().unwrap().get(id).cloned() {
                return match ov {
                    SealedNodeOverride::Node(n) => Ok(StoreReadResult::Node(Some(n))),
                    SealedNodeOverride::Err(e) => Err(e),
                };
            }
        }
        self.inner.read(req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if spec.name == "store_members" {
            if let Some(err) = self.fail_store_members.lock().unwrap().clone() {
                return Err(err);
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

fn sealed_raw_actor_node(id: &str, tags: &[&str], deleted: bool) -> Node {
    Node {
        id: id.to_string(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: STORE_PRINCIPAL.to_string(),
        body: json!({}),
        version: 1,
        updated_at: 1,
        deleted,
    }
}

fn assert_sealed_forbidden(err: &impromptu_core::state::AgentCommandError, label: &str) {
    assert_eq!(err.code, E_SEALED_FORBIDDEN, "{label}: {err:?}");
    assert_eq!(
        err.details.as_ref().and_then(|d| d.get("status")),
        Some(&json!(403)),
        "{label}: {err:?}"
    );
}

#[tokio::test]
async fn m2_2a29_ec2_sealed_ops_owner_auth_revocation_and_error_codes() {
    let tmp = make_tempdir("imp-c3-sealed-auth-");
    let secrets = Arc::new(SecretStore::vault_only(tmp.path().join("state")));
    let rt = Arc::new(
        PluginCommandRuntime::default()
            .with_secret_store(secrets)
            .with_plugins_override(Vec::new()),
    );
    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, rt).expect("register");
    let now_ms = 1_700_000_000_000;
    let dummy_params = json!({ "not_an_envelope": true });
    let revoked_tags = [
        " STATUS:SUSPENDED ",
        "Role:Revoked ",
        " RBAC:DENIED",
        " Disabled ",
    ];

    for (op_slug, op) in [
        ("sec", OP_SETUP_SECRET_SET_SEALED),
        ("cb", OP_SETUP_AUTH_CALLBACK_SEALED),
    ] {
        let handler = reg.resolve(op).expect("sealed handler");

        // 1. Populated store_members: Member, Admin, human:owner, revoked Owner -> 403
        //    E_SEALED_FORBIDDEN; active Owner reaches envelope parsing (E_SEALED_ENVELOPE_INVALID).
        let overlay = Arc::new(SealedOverlayBackend::new());
        let store = Store::from_backend(Arc::clone(&overlay) as Arc<dyn StoreBackend>);
        store.seed_owner("human:alice").unwrap();
        let boot_tenancy = StoreRoster::new(["human:alice"], BTreeMap::new());
        let alice_ctx =
            TrustedContext::for_turn("human:alice", "human:alice", None, false, boot_tenancy);
        ensure_store_members_table(&store).expect("members table");
        for (p, role) in [
            ("human:alice", StoreMemberRole::Owner),
            ("human:carol", StoreMemberRole::Admin),
            ("human:bob", StoreMemberRole::Member),
        ] {
            upsert_store_member(
                &store,
                &alice_ctx,
                StoreMember::new(p, role, StoreMemberStatus::Active, now_ms),
                None,
                now_ms,
            )
            .expect("upsert member");
        }

        let ok_ctx = put_command_node(
            &store,
            &format!("cmd:{op_slug}-alice"),
            "human:alice",
            op,
            "op-alice",
            &dummy_params,
        );
        assert_eq!(
            handler.execute(&ok_ctx, dummy_params.clone()).await.unwrap_err().code,
            E_SEALED_ENVELOPE_INVALID,
            "{op}: active owner should pass auth"
        );

        for (idx, who) in ["human:bob", "human:carol", "human:owner", "human:OWNER"]
            .into_iter()
            .enumerate()
        {
            let ctx = put_command_node(
                &store,
                &format!("cmd:{op_slug}-deny-{idx}"),
                who,
                op,
                &format!("op-deny-{idx}"),
                &dummy_params,
            );
            let err = handler.execute(&ctx, dummy_params.clone()).await.unwrap_err();
            assert_sealed_forbidden(&err, &format!("{op} populated {who}"));
        }

        for rev_tag in revoked_tags {
            overlay.set_node_override(
                "human:alice",
                SealedNodeOverride::Node(sealed_raw_actor_node("human:alice", &[rev_tag], false)),
            );
            let err = handler.execute(&ok_ctx, dummy_params.clone()).await.unwrap_err();
            assert_sealed_forbidden(&err, &format!("{op} revoked owner {rev_tag:?}"));
        }
        // Deleted actor-node tombstone fails closed on populated store_members.
        overlay.set_node_override(
            "human:alice",
            SealedNodeOverride::Node(sealed_raw_actor_node("human:alice", &revoked_tags, true)),
        );
        let err = handler.execute(&ok_ctx, dummy_params.clone()).await.unwrap_err();
        assert_sealed_forbidden(&err, &format!("{op} deleted tombstone"));
        overlay.clear_node_override("human:alice");

        // Actor and store_members read errors -> 403 E_SEALED_FORBIDDEN.
        overlay.set_node_override(
            "human:alice",
            SealedNodeOverride::Err("actor read failed".into()),
        );
        let err = handler.execute(&ok_ctx, dummy_params.clone()).await.unwrap_err();
        assert_sealed_forbidden(&err, &format!("{op} actor read err"));
        overlay.clear_node_override("human:alice");

        overlay.set_fail_store_members(Some("members read failed"));
        let err = handler.execute(&ok_ctx, dummy_params.clone()).await.unwrap_err();
        assert_sealed_forbidden(&err, &format!("{op} members read err"));
        overlay.set_fail_store_members(None);

        // Agent-owned and third-party-mutated commands rejected.
        let agent_ctx = put_command_node(
            &store,
            &format!("cmd:{op_slug}-agent"),
            "agent:worker1",
            op,
            "op-agent",
            &dummy_params,
        );
        assert_eq!(
            handler.execute(&agent_ctx, dummy_params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );

        let tamper_id = format!("cmd:{op_slug}-tamper");
        let tamper_ctx = put_command_node(
            &store,
            &tamper_id,
            "human:alice",
            op,
            "op-tamper",
            &dummy_params,
        );
        overlay
            .inner
            .commit_with_meta(
                "human:bob",
                &[],
                &[CommitOp::PatchNode {
                    id: tamper_id,
                    patch: json!({ "note": "bob" }),
                    actor: "human:bob".into(),
                }],
                &CommitMeta::default(),
            )
            .expect("bob patch");
        assert_eq!(
            handler.execute(&tamper_ctx, dummy_params.clone()).await.unwrap_err().code,
            E_APPROVAL_REQUIRED
        );

        // 2. Empty-roster store:meta multi_user: human:owner, human:OWNER, untagged human:bob,
        //    revoked role:owner, and store:meta read errors -> 403 E_SEALED_FORBIDDEN.
        let em_overlay = Arc::new(SealedOverlayBackend::new());
        let em_store = Store::from_backend(Arc::clone(&em_overlay) as Arc<dyn StoreBackend>);
        ensure_store_members_table(&em_store).expect("empty members table");
        // Queue human:owner / human:OWNER commands before enabling store:meta multi_user so the
        // handler gate itself is exercised (matching pre-existing queued commands).
        let em_denied: Vec<(&str, CommandContext)> = ["human:owner", "human:OWNER", "human:bob"]
            .into_iter()
            .enumerate()
            .map(|(idx, who)| {
                let ctx = put_command_node(
                    &em_store,
                    &format!("cmd:{op_slug}-em-deny-{idx}"),
                    who,
                    op,
                    &format!("op-em-deny-{idx}"),
                    &dummy_params,
                );
                (who, ctx)
            })
            .collect();
        em_overlay
            .inner
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: vec!["meta".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({ "tenancy": "multi_user" }),
                    },
                    CommitOp::PutNode {
                        id: Some("human:alice".into()),
                        tags: vec!["role:owner".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                    CommitOp::PutNode {
                        id: Some("human:owner".into()),
                        tags: vec!["role:owner".into()],
                        owner: STORE_PRINCIPAL.into(),
                        body: json!({}),
                    },
                ],
            )
            .expect("seed meta + actors");

        let em_ok = put_command_node(
            &em_store,
            &format!("cmd:{op_slug}-em-alice"),
            "human:alice",
            op,
            "op-em-alice",
            &dummy_params,
        );
        assert_eq!(
            handler.execute(&em_ok, dummy_params.clone()).await.unwrap_err().code,
            E_SEALED_ENVELOPE_INVALID
        );

        for (who, ctx) in &em_denied {
            let err = handler.execute(ctx, dummy_params.clone()).await.unwrap_err();
            assert_sealed_forbidden(&err, &format!("{op} empty-roster {who}"));
        }

        em_overlay.set_node_override(
            "human:alice",
            SealedNodeOverride::Node(sealed_raw_actor_node(
                "human:alice",
                &["role:owner", " disabled "],
                false,
            )),
        );
        let err = handler.execute(&em_ok, dummy_params.clone()).await.unwrap_err();
        assert_sealed_forbidden(&err, &format!("{op} empty-roster revoked owner"));
        em_overlay.clear_node_override("human:alice");

        em_overlay.set_node_override(
            STORE_META_NODE_ID,
            SealedNodeOverride::Err("meta read failed".into()),
        );
        // ADR 0001: store:meta is no longer read for tenancy; auth proceeds to envelope validation.
        let err = handler.execute(&em_ok, dummy_params.clone()).await.unwrap_err();
        assert_ne!(err.code, E_SEALED_FORBIDDEN, "{op} store:meta ignored: {err:?}");
    }
}

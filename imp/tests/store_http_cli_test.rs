//! End-to-end integration tests for pure domain-free `imp store --http`,
//! `StoreBackendRegistry`, fail-closed env/file auth, and `HttpStoreBackend`
//! over SQLite and a disposable local PostgreSQL 17 cluster.

use agent_test_common as common;
use clap::{CommandFactory, Parser};
use impromptu::{
    start_store_http_server, start_store_http_server_with, AgentCli, EngineCommand,
    StoreBackendCaps, StoreBackendEntry, StoreBackendRegistry, StoreServerCliOpts,
};
use impromptu_store::{
    generate_store_secret, mint_store_auth_token, ColSpec, ColType, CommitError, CommitMeta,
    CommitOp, MemoryStoreServerOpener, Precondition, RpcStoreBackend, SqlVal, StoreBackend,
    StoreBackendKind, StoreOpenParams, StoreRead, StoreReadResult, TableSpec, TaggedPageQuery,
};
use impromptu_store_http::{
    digest_bearer_token, BearerToken, HttpEventStream, HttpStoreBackend, HttpStoreClientConfig,
    HttpWatchOptions, LeaseAcquireRequest, LeaseReleaseRequest, LeaseRenewRequest, QueryRequest,
    ReadProjectionOpts, ReadRequest, ReconnectBackoff, SseMessage, TableRevsRequest,
    PRINCIPAL_HEADER,
};
use reqwest::header::{self, HeaderValue};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ALICE: &str = "human:alice";
const ALPHA: &str = "agent:alpha";
const VIEWER: &str = "human:viewer";
const HMAC_BOT: &str = "agent:hmacbot";

const ALICE_TOKEN: &str = "tok-s1b-alice-owner-9182";
const ALPHA_TOKEN: &str = "tok-s1b-alpha-peer-7364";
const VIEWER_TOKEN: &str = "tok-s1b-viewer-ro-5510";
const VIEWER_TOKEN_ENV: &str = "IMP_TEST_S1B_VIEWER_TOKEN";
const HMAC_SCOPE: &str = "s1b-store-scope";
const ALLOWED_ORIGIN: &str = "https://ui.example.com";

fn isolated_imp_cmd(home: &Path, state_home: &Path) -> Command {
    let mut cmd = common::agent_cmd(home, state_home);
    for key in ["DATABASE_URL", "OPENAI_API_KEY", "ANTHROPIC_API_KEY", "GEMINI_API_KEY"] {
        cmd.env_remove(key);
    }
    cmd
}

struct SpawnedStore {
    child: Child,
    base_url: String,
    banner: Value,
    banner_line: String,
    stderr_path: PathBuf,
}

impl SpawnedStore {
    fn spawn(
        home: &Path,
        state_home: &Path,
        stderr_path: PathBuf,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Result<Self, String> {
        let stderr_file =
            fs::File::create(&stderr_path).map_err(|e| format!("create stderr log: {e}"))?;
        let mut cmd = isolated_imp_cmd(home, state_home);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::from(stderr_file));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn imp: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "missing child stdout".to_string())?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let res = reader.read_line(&mut line).map(|n| (n, line));
            let _ = tx.send(res);
        });
        match rx.recv_timeout(Duration::from_secs(20)) {
            Ok(Ok((n, line))) if n > 0 => {
                let banner: Value = serde_json::from_str(line.trim()).map_err(|e| {
                    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                    format!("parse listening banner '{line}': {e} | stderr: {stderr}")
                })?;
                let base_url = banner["url"]
                    .as_str()
                    .ok_or_else(|| format!("banner missing url: {banner}"))?
                    .to_string();
                Ok(Self { child, base_url, banner, banner_line: line, stderr_path })
            }
            other => {
                let _ = child.kill();
                let status = child.wait().ok();
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                Err(format!(
                    "imp store did not emit listening banner ({other:?}, status={status:?}): {stderr}"
                ))
            }
        }
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    fn stop_gracefully(&mut self) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;
            let _ = kill(Pid::from_raw(self.child.id() as i32), Signal::SIGTERM);
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait imp store") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                return self.child.wait().expect("wait killed imp store");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Drop for SpawnedStore {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct AuthFixture {
    config_path: PathBuf,
    hmac_secret: [u8; 32],
    hmac_bot_token: String,
    wrong_scope_token: String,
}

fn write_auth_fixture(dir: &Path) -> AuthFixture {
    let hmac_secret = generate_store_secret().expect("generate hmac secret");
    let secret_file = dir.join("hmac.secret");
    fs::write(&secret_file, format!("{}\n", hex::encode(hmac_secret))).expect("write hmac secret");

    let alpha_file = dir.join("alpha.token");
    fs::write(&alpha_file, format!("{ALPHA_TOKEN}\n")).expect("write alpha token");

    let alice_digest = hex::encode(digest_bearer_token(ALICE_TOKEN).expect("digest alice"));
    let config_path = dir.join("auth.toml");
    let toml_body = format!(
        r#"instance_id = "inst_s1b_test_01"

[hmac]
secret_file = "hmac.secret"
auth_scope = "{HMAC_SCOPE}"
default_scope = "peer"

[[tokens]]
principal = "{ALICE}"
scope = "owner"
digest_sha256 = "{alice_digest}"

[[tokens]]
principal = "{ALPHA}"
scope = "peer"
token_file = "alpha.token"
device_id = "dev-alpha"

[[tokens]]
principal = "{VIEWER}"
scope = "read_only"
token_env = "{VIEWER_TOKEN_ENV}"
"#
    );
    fs::write(&config_path, toml_body).expect("write auth.toml");

    let hmac_bot_token =
        mint_store_auth_token(&hmac_secret, Some(HMAC_SCOPE), HMAC_BOT).expect("mint hmac token");
    let wrong_scope_token = mint_store_auth_token(&hmac_secret, Some("other-scope"), HMAC_BOT)
        .expect("mint wrong-scope token");

    AuthFixture { config_path, hmac_secret, hmac_bot_token, wrong_scope_token }
}

fn write_fast_http_config(dir: &Path) -> PathBuf {
    let cfg = dir.join("store.toml");
    // Deliberately include an invalid `[models]` section to prove `imp store --http`
    // performs subsystem-scoped boot without loading `AgentServices` or model config.
    fs::write(
        &cfg,
        "[models]\nretry = \"invalid\"\n\n[store.http]\nsse_catchup_poll_ms = 100\nsse_heartbeat_ms = 500\n",
    )
    .expect("write store.toml");
    cfg
}

fn http_client() -> Client {
    Client::builder().timeout(Duration::from_secs(10)).build().expect("build reqwest client")
}

fn connect_backend(base_url: &str, failover: &[String], token: &str) -> HttpStoreBackend {
    let mut cfg =
        HttpStoreClientConfig::new(base_url, BearerToken::new(token).expect("valid bearer token"));
    cfg.failover_urls = failover.to_vec();
    cfg.connect_timeout = Duration::from_secs(2);
    cfg.request_timeout = Duration::from_secs(5);
    cfg.sse_idle_timeout = Duration::from_secs(5);
    cfg.max_retries = 6;
    cfg.backoff = ReconnectBackoff { initial_ms: 25, max_ms: 150, jitter_ratio: 0.0 };
    HttpStoreBackend::connect(cfg).expect("connect HttpStoreBackend")
}

fn put_node(id: &str, tags: &[&str], owner: &str, body: Value) -> CommitOp {
    CommitOp::PutNode {
        id: Some(id.to_string()),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: owner.to_string(),
        body,
    }
}

async fn next_non_heartbeat(stream: &mut HttpEventStream) -> SseMessage {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let msg = tokio::time::timeout_at(deadline, stream.recv())
            .await
            .expect("timed out waiting for SSE message")
            .expect("SSE stream ended unexpectedly");
        if !matches!(msg, SseMessage::Heartbeat { .. }) {
            return msg;
        }
    }
}

async fn run_full_http_e2e_and_rolling_restart(
    label: &str,
    mut rep_a: SpawnedStore,
    mut rep_b: SpawnedStore,
    auth: &AuthFixture,
    expected_backend: &str,
) {
    assert_eq!(rep_a.banner["event"], "listening", "{label}");
    assert_eq!(rep_a.banner["role"], "store", "{label}");
    assert_eq!(rep_a.banner["backend"], expected_backend, "{label}");
    assert!(rep_a.banner.get("dialect").is_none(), "{label}: no dialect");
    assert_eq!(rep_a.banner["pure_store"], true, "{label}");
    assert_eq!(rep_a.banner["auth_configured"], true, "{label}");

    let raw = http_client();
    let url_a = rep_a.base_url.clone();
    let url_b = rep_b.base_url.clone();

    // 1. Public probes, discovery, and zero UI serving.
    let hz: Value = raw
        .get(format!("{url_a}/healthz"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz["ok"], true, "{label}");

    let rz: Value = raw
        .get(format!("{url_a}/readyz"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rz["ok"], true, "{label}");
    assert_eq!(rz["store_ok"], true, "{label}");

    let hello: Value = raw
        .get(format!("{url_a}/api/hello"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hello["role"], "store", "{label}");
    assert_eq!(hello["protocol_version"], 2, "{label}");
    assert_eq!(hello["instance_id"], "inst_s1b_test_01", "{label}");
    assert_eq!(hello["ui_version"], "none", "{label}");

    let root_resp = raw.get(format!("{url_a}/")).send().await.unwrap();
    assert_eq!(root_resp.status(), StatusCode::NOT_FOUND, "{label}: no UI");

    // 2. CORS allowlist (strict Bearer-only).
    let cors_ok = raw
        .request(Method::OPTIONS, format!("{url_a}/api/v1/read"))
        .header(header::ORIGIN, ALLOWED_ORIGIN)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "authorization, content-type")
        .send()
        .await
        .unwrap();
    assert_eq!(
        cors_ok.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(&HeaderValue::from_static(ALLOWED_ORIGIN)),
        "{label}"
    );
    let cors_bad = raw
        .request(Method::OPTIONS, format!("{url_a}/api/v1/read"))
        .header(header::ORIGIN, "https://evil.example.com")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .send()
        .await
        .unwrap();
    assert!(cors_bad.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(), "{label}");

    // 3. Fail-closed 401/403 across digest, token_file, token_env, and HMAC auth.
    assert_eq!(
        raw.get(format!("{url_a}/api/auth/status")).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED,
        "{label}: missing auth"
    );
    assert_eq!(
        raw.get(format!("{url_a}/api/auth/status"))
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
        "{label}: wrong token"
    );
    assert_eq!(
        raw.get(format!("{url_a}/api/auth/status"))
            .bearer_auth(&auth.wrong_scope_token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED,
        "{label}: wrong HMAC scope"
    );
    let hmac_status: Value = raw
        .get(format!("{url_a}/api/auth/status"))
        .bearer_auth(&auth.hmac_bot_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hmac_status["principal"], HMAC_BOT, "{label}");

    // Spoofed principal header -> 403.
    assert_eq!(
        raw.get(format!("{url_a}/api/auth/status"))
            .bearer_auth(ALPHA_TOKEN)
            .header(PRINCIPAL_HEADER, ALICE)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN,
        "{label}: spoofed principal"
    );
    // Agent peer on owner-only admin export -> 403; human owner -> 200.
    assert_eq!(
        raw.post(format!("{url_a}/api/v1/admin/export"))
            .bearer_auth(ALPHA_TOKEN)
            .json(&json!({"op": "manifest"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN,
        "{label}: agent admin export"
    );
    assert_eq!(
        raw.post(format!("{url_a}/api/v1/admin/export"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({"op": "manifest"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
        "{label}: owner admin export"
    );
    // Read-only viewer can read (200) but cannot commit (403).
    assert_eq!(
        raw.get(format!("{url_a}/api/auth/status"))
            .bearer_auth(VIEWER_TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK,
        "{label}: viewer status"
    );
    assert_eq!(
        raw.post(format!("{url_a}/api/v1/commit"))
            .bearer_auth(VIEWER_TOKEN)
            .json(&json!({
                "ops": [put_node("msg-ro", &["message"], VIEWER, json!({"text": "nope"}))]
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN,
        "{label}: viewer commit"
    );

    // 4. HttpStoreBackend: pure domain-free Store (arbitrary node kinds/tags accepted),
    //    CAS commit, and client_op_id dedupe.
    let alice_fo = connect_backend(&url_a, std::slice::from_ref(&url_b), ALICE_TOKEN);
    let alpha_a = connect_backend(&url_a, &[], ALPHA_TOKEN);
    assert_eq!(alice_fo.hello().unwrap().role.as_str(), "store", "{label}");
    assert_eq!(alice_fo.hello().unwrap().protocol_version, 2, "{label}");
    assert_eq!(alice_fo.auth_status().unwrap().principal.as_str(), ALICE, "{label}");

    // Pure `imp store --http` does not enforce domain GraphSchemaRegistry or swarm rules.
    alpha_a
        .commit_with_meta(
            ALPHA,
            &[],
            &[put_node(
                "custom-free-1",
                &["unregistered_widget", "user_channel"],
                ALPHA,
                json!({"x": 1}),
            )],
            &CommitMeta::default(),
        )
        .unwrap_or_else(|e| panic!("{label}: pure store must accept arbitrary kinds/tags: {e}"));

    let cas_pre = [Precondition::NodeVersion { id: "msg-cas".to_string(), expected: 0 }];
    let cas_op = [put_node("msg-cas", &["message", "s1b_tag"], ALICE, json!({"text": "hello"}))];
    let c1 = alice_fo
        .commit_with_meta(ALICE, &cas_pre, &cas_op, &CommitMeta::with_client_op_id("s1b-op-1"))
        .unwrap_or_else(|e| panic!("{label}: initial CAS commit: {e}"));
    assert!(!c1.deduped, "{label}");

    // Same client_op_id + same payload -> idempotent dedupe.
    let c1_dup = alice_fo
        .commit_with_meta(ALICE, &cas_pre, &cas_op, &CommitMeta::with_client_op_id("s1b-op-1"))
        .unwrap_or_else(|e| panic!("{label}: dedupe commit: {e}"));
    assert!(c1_dup.deduped, "{label}");
    assert_eq!(c1_dup.head_seq, c1.head_seq, "{label}");

    // Same client_op_id + different payload -> rejected.
    let c1_mismatch = alice_fo.commit_with_meta(
        ALICE,
        &cas_pre,
        &[put_node("msg-cas", &["message"], ALICE, json!({"text": "mutated"}))],
        &CommitMeta::with_client_op_id("s1b-op-1"),
    );
    assert!(c1_mismatch.is_err(), "{label}: mismatched dedupe payload");

    // Stale CAS precondition with fresh op -> Conflict.
    let stale = alice_fo.commit_with_meta(
        ALICE,
        &cas_pre,
        &[put_node("msg-cas", &["message"], ALICE, json!({"text": "stale"}))],
        &CommitMeta::default(),
    );
    assert!(
        matches!(stale, Err(CommitError::PreconditionFailed(_))),
        "{label}: expected PreconditionFailed, got {stale:?}"
    );

    // 5. read, query, table_revs + 304 Not Modified ETags.
    match alice_fo.read(StoreRead::Node { id: "msg-cas".to_string() }).unwrap() {
        StoreReadResult::Node(Some(n)) => assert_eq!(n.body["text"], "hello", "{label}"),
        other => panic!("{label}: unexpected read result: {other:?}"),
    }
    let page = alice_fo
        .query_tagged_page(&TaggedPageQuery { tag: "s1b_tag".to_string(), ..Default::default() })
        .unwrap();
    assert_eq!(page.items.len(), 1, "{label}");
    assert_eq!(page.items[0].node.id, "msg-cas", "{label}");

    let table_spec = TableSpec {
        name: "s1b_kv".to_string(),
        primary_key: "k".to_string(),
        columns: vec![ColSpec::new("k", ColType::Text), ColSpec::new("v", ColType::Text)],
        indexes: Vec::new(),
        versioned: false,
    };
    alice_fo.ensure_table_spec(&table_spec).unwrap();
    let rev0 =
        alice_fo.table_revs(&["s1b_kv".to_string()]).unwrap().expect("backend supports table_revs")
            ["s1b_kv"];
    let mut vals = BTreeMap::new();
    vals.insert("v".to_string(), SqlVal::Text("one".to_string()));
    alice_fo
        .commit_with_meta(
            ALICE,
            &[],
            &[CommitOp::TablePut {
                table: "s1b_kv".to_string(),
                pk: SqlVal::Text("a".to_string()),
                values: vals,
                actor: ALICE.to_string(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .unwrap();
    let rev1 =
        alice_fo.table_revs(&["s1b_kv".to_string()]).unwrap().expect("backend supports table_revs")
            ["s1b_kv"];
    assert!(rev1 > rev0, "{label}: expected rev1 ({rev1}) > rev0 ({rev0})");

    let read_body = ReadRequest::Read {
        read: StoreRead::Node { id: "msg-cas".to_string() },
        opts: ReadProjectionOpts::default(),
    };
    let query_body = QueryRequest::TaggedPage {
        query: TaggedPageQuery { tag: "s1b_tag".to_string(), ..Default::default() },
        opts: ReadProjectionOpts::default(),
    };
    let revs_body = TableRevsRequest { tables: vec!["s1b_kv".to_string()] };
    for (path, payload) in [
        ("/api/v1/read", serde_json::to_value(&read_body).unwrap()),
        ("/api/v1/query", serde_json::to_value(&query_body).unwrap()),
        ("/api/v1/table_revs", serde_json::to_value(&revs_body).unwrap()),
    ] {
        let first = raw
            .post(format!("{url_a}{path}"))
            .bearer_auth(ALICE_TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK, "{label}: {path} first");
        let etag = first
            .headers()
            .get(header::ETAG)
            .unwrap_or_else(|| panic!("{label}: missing ETag on {path}"))
            .to_str()
            .unwrap()
            .to_string();
        let second = raw
            .post(format!("{url_a}{path}"))
            .bearer_auth(ALICE_TOKEN)
            .header(header::IF_NONE_MATCH, &etag)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED, "{label}: {path} 304");
    }

    // 6. Blobs (put/head/get + 304 ETag) and fenced leases (acquire/renew/release).
    let blob_bytes = b"impromptu-s1b-blob-payload";
    let blob_meta = alice_fo
        .put_blob(blob_bytes, Some("text/plain"))
        .unwrap_or_else(|e| panic!("{label}: put_blob: {e}"));
    assert!(blob_meta.created, "{label}");
    let head = alice_fo.head_blob(&blob_meta.sha256).unwrap().expect("blob head");
    assert_eq!(head.size_bytes, Some(blob_bytes.len() as u64), "{label}");
    assert_eq!(
        alice_fo.get_blob(&blob_meta.sha256).unwrap().as_deref(),
        Some(blob_bytes.as_slice()),
        "{label}"
    );
    let blob_304 = raw
        .get(format!("{url_a}/api/v1/blobs/{}", blob_meta.sha256))
        .bearer_auth(ALICE_TOKEN)
        .header(header::IF_NONE_MATCH, format!("\"{}\"", blob_meta.sha256))
        .send()
        .await
        .unwrap();
    assert_eq!(blob_304.status(), StatusCode::NOT_MODIFIED, "{label}");

    let acq = alpha_a
        .acquire_lease(&LeaseAcquireRequest {
            namespace: "worker".to_string(),
            key: "slot-1".to_string(),
            holder_boot_id: "boot_alpha_1".to_string(),
            ttl_ms: Some(30_000),
        })
        .unwrap_or_else(|e| panic!("{label}: acquire_lease: {e}"));
    assert_eq!(acq.lease.fencing_token, 1, "{label}");
    let ren = alpha_a
        .renew_lease(&LeaseRenewRequest {
            namespace: "worker".to_string(),
            key: "slot-1".to_string(),
            holder_boot_id: "boot_alpha_1".to_string(),
            fencing_token: acq.lease.fencing_token,
            ttl_ms: Some(45_000),
        })
        .unwrap_or_else(|e| panic!("{label}: renew_lease: {e}"));
    assert_eq!(ren.lease.fencing_token, 1, "{label}");
    let rel = alpha_a
        .release_lease(&LeaseReleaseRequest {
            namespace: "worker".to_string(),
            key: "slot-1".to_string(),
            holder_boot_id: "boot_alpha_1".to_string(),
            fencing_token: ren.lease.fencing_token,
            complete: true,
        })
        .unwrap_or_else(|e| panic!("{label}: release_lease: {e}"));
    assert!(rel.completed, "{label}");

    // 7. Last-Event-ID SSE streaming + rolling restart failover (A -> B).
    let base_seq = match alice_fo.read(StoreRead::HeadSeq).unwrap() {
        StoreReadResult::HeadSeq(s) => s,
        other => panic!("{label}: unexpected HeadSeq: {other:?}"),
    };
    let mut sse = alice_fo
        .watch_events(HttpWatchOptions { since_seq: Some(base_seq), ..Default::default() })
        .unwrap();
    assert!(
        matches!(next_non_heartbeat(&mut sse).await, SseMessage::Hello(_)),
        "{label}: expected initial SSE hello"
    );

    let m1 = alice_fo
        .commit_with_meta(
            ALICE,
            &[],
            &[put_node("sse-1", &["message"], ALICE, json!({"text": "1"}))],
            &CommitMeta::with_client_op_id("s1b-sse-1"),
        )
        .unwrap();
    let mut seen = Vec::new();
    while seen.is_empty() {
        match next_non_heartbeat(&mut sse).await {
            SseMessage::Hello(_) => {}
            SseMessage::Event(ev) => seen.push(ev.target),
            other => panic!("{label}: unexpected SSE msg before restart: {other:?}"),
        }
    }
    assert_eq!(seen, vec!["sse-1"], "{label}");

    // Gracefully stop replica A while replica B serves the same backing Store.
    drop(alpha_a);
    let exit_a = tokio::task::spawn_blocking(move || {
        let status = rep_a.stop_gracefully();
        (status, rep_a.banner_line.clone(), rep_a.stderr_text())
    })
    .await
    .unwrap();
    assert!(
        exit_a.0.success(),
        "{label}: replica A did not exit cleanly on SIGTERM: {:?} | stderr: {}",
        exit_a.0,
        exit_a.2
    );

    let alice_b = connect_backend(&url_b, &[], ALICE_TOKEN);
    alice_b
        .commit_with_meta(
            ALICE,
            &[],
            &[put_node("sse-2", &["message"], ALICE, json!({"text": "2"}))],
            &CommitMeta::with_client_op_id("s1b-sse-2"),
        )
        .unwrap();
    alice_fo
        .commit_with_meta(
            ALICE,
            &[],
            &[put_node("sse-3", &["message"], ALICE, json!({"text": "3"}))],
            &CommitMeta::with_client_op_id("s1b-sse-3"),
        )
        .unwrap();

    while seen.len() < 3 {
        match next_non_heartbeat(&mut sse).await {
            SseMessage::Hello(_) => {}
            SseMessage::Event(ev) => seen.push(ev.target),
            other => panic!("{label}: unexpected SSE msg after failover: {other:?}"),
        }
    }
    assert_eq!(seen, vec!["sse-1", "sse-2", "sse-3"], "{label}");

    // Explicit `Last-Event-ID` header replay against replica B skips `sse-1`.
    let mut replay_resp = raw
        .get(format!("{url_b}/api/v1/events"))
        .bearer_auth(ALICE_TOKEN)
        .header("last-event-id", m1.head_seq.to_string())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut replay_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !replay_buf.contains("\"sse-3\"") {
        let chunk = tokio::time::timeout_at(deadline, replay_resp.chunk())
            .await
            .expect("Last-Event-ID replay timeout")
            .expect("read SSE chunk")
            .expect("SSE replay closed early");
        replay_buf.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(!replay_buf.contains("\"sse-1\""), "{label}: {replay_buf}");
    assert!(replay_buf.contains("\"sse-2\""), "{label}: {replay_buf}");
    assert!(replay_buf.contains("\"sse-3\""), "{label}: {replay_buf}");
    drop(replay_resp);

    // Durable dedupe + blob survived rolling restart onto replica B.
    let c1_after = alice_b
        .commit_with_meta(ALICE, &cas_pre, &cas_op, &CommitMeta::with_client_op_id("s1b-op-1"))
        .unwrap();
    assert!(c1_after.deduped, "{label}: dedupe survived restart");
    assert_eq!(
        alice_b.get_blob(&blob_meta.sha256).unwrap().as_deref(),
        Some(blob_bytes.as_slice()),
        "{label}: blob survived restart"
    );

    // 7b. Pure domain-free `imp store --http` mounts ZERO swarm projections (all 5 return 404).
    for ep in ["channels", "feed?channel=main", "thread?thread_id=msg-cas", "tasks", "agents"] {
        let r = raw
            .get(format!("{url_b}/api/v1/projections/{ep}"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::NOT_FOUND,
            "{label}: pure store must return 404 for /api/v1/projections/{ep}"
        );
    }

    drop(sse);
    drop(alice_fo);
    drop(alice_b);
    let exit_b = tokio::task::spawn_blocking(move || {
        let status = rep_b.stop_gracefully();
        (status, rep_b.banner_line.clone(), rep_b.stderr_text())
    })
    .await
    .unwrap();
    assert!(
        exit_b.0.success(),
        "{label}: replica B did not exit cleanly: {:?} | stderr: {}",
        exit_b.0,
        exit_b.2
    );

    // 8. Zero secret leakage in stdout banners or stderr logs.
    let hmac_hex = hex::encode(auth.hmac_secret);
    for text in [&exit_a.1, &exit_a.2, &exit_b.1, &exit_b.2] {
        for secret in [
            ALICE_TOKEN,
            ALPHA_TOKEN,
            VIEWER_TOKEN,
            hmac_hex.as_str(),
            auth.hmac_bot_token.as_str(),
        ] {
            assert!(!text.contains(secret), "{label}: leaked secret in logs");
        }
    }
}

#[tokio::test] // allow_core_test
async fn cli_parsing_and_argv_secret_rejection() {
    let root = AgentCli::command();
    assert!(root.find_subcommand("swarm").is_none());
    assert!(root.find_subcommand("store").is_none());
    assert!(root.find_subcommand("state").is_some_and(|s| !s.is_hide_set()));
    assert!(root.find_subcommand("serve").is_some_and(|s| s.is_hide_set() && s.find_subcommand("state").is_some()));

    let parsed = AgentCli::try_parse_from([
        "imp",
        "--state",
        "/tmp/s.db",
        "state",
        "--http",
        "127.0.0.1:7710",
        "--backend",
        "sqlite",
        "--auth-token-env",
        "MY_STORE_TOK",
        "--cors-origin",
        "https://a.example",
        "--cors-origin",
        "https://b.example",
    ])
    .expect("parse imp store --http");
    let args = match parsed.command.as_ref() {
        Some(EngineCommand::State(s)) => &s.state,
        other => panic!("expected EngineCommand::State, got {other:?}"),
    };
    assert_eq!(args.http.as_deref(), Some("127.0.0.1:7710"));
    assert_eq!(args.auth_token_env.as_deref(), Some("MY_STORE_TOK"));
    assert_eq!(args.cors_origins, ["https://a.example", "https://b.example"]);
    assert!(args.as_cli_opts(&parsed.opts).pure_store());

    // `--dialect` was removed (Option B: `imp store --http` is pure domain-free).
    assert!(
        AgentCli::try_parse_from(["imp", "state", "--http", "127.0.0.1:0", "--dialect", "swarm",])
            .is_err(),
        "--dialect flag must be rejected"
    );

    // Legacy --listen and stdio stay strictly `pure_store = false`.
    assert!(!StoreServerCliOpts { listen: Some(Path::new("/tmp/s.sock")), ..Default::default() }
        .pure_store());
    assert!(!StoreServerCliOpts::default().pure_store());

    // Raw token flags are rejected by clap.
    for flag in ["--auth-token", "--bearer-token", "--token", "--hmac-secret"] {
        assert!(
            AgentCli::try_parse_from(["imp", "state", "--http", "127.0.0.1:0", flag, "secret"])
                .is_err(),
            "raw token flag {flag} must be rejected"
        );
    }

    // Embedded passwords in --database-url and --state fail closed and are redacted in Debug.
    let reg = StoreBackendRegistry::with_defaults();
    let pw = "s3cr3t_pw_999";
    for bad_url in [
        format!("postgres://user:{pw}@127.0.0.1:5432/db"),
        format!("postgresql://user:{pw}@localhost/db"),
        format!("postgres://user@localhost/db?password={pw}"),
    ] {
        let cli = AgentCli::try_parse_from([
            "imp",
            "state",
            "--http",
            "127.0.0.1:0",
            "--database-url",
            &bad_url,
        ])
        .unwrap();
        let a = match cli.command.as_ref() {
            Some(EngineCommand::State(s)) => &s.state,
            _ => unreachable!(),
        };
        let opts = a.as_cli_opts(&cli.opts);
        assert!(!format!("{a:?}").contains(pw), "StateArgs Debug leaked pw");
        assert!(!format!("{opts:?}").contains(pw), "StoreServerCliOpts Debug leaked pw");
        let err = reg.resolve(&opts).unwrap_err();
        assert!(err.contains("password"), "unexpected error: {err}");
        assert!(!err.contains(pw), "error leaked password: {err}");
    }

    let bad_store_uri = PathBuf::from(format!("postgres://user:{pw}@localhost/db"));
    let err = reg
        .resolve(&StoreServerCliOpts {
            http: Some("127.0.0.1:0"),
            store_path: Some(&bad_store_uri),
            ..Default::default()
        })
        .unwrap_err();
    assert!(err.contains("password") && !err.contains(pw), "{err}");

    // Real CLI binary also rejects --database-url with password without echoing it.
    let tmp = tempfile::tempdir().unwrap();
    let out = isolated_imp_cmd(tmp.path(), &tmp.path().join("state"))
        .args([
            "state",
            "--http",
            "127.0.0.1:0",
            "--database-url",
            &format!("postgres://user:{pw}@127.0.0.1:5432/db"),
        ])
        .output()
        .expect("run imp");
    assert!(!out.status.success());
    let combined =
        format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(combined.contains("password"), "{combined}");
    assert!(!combined.contains(pw), "CLI leaked password: {combined}");

    // Accidental raw token passed to --auth-token-env is rejected and redacted.
    let raw_tok = "tok-raw-secret-123";
    let bad_env_opts = StoreServerCliOpts {
        http: Some("127.0.0.1:0"),
        backend: Some("memory"),
        auth_token_env: Some(raw_tok),
        ..Default::default()
    };
    assert!(!format!("{bad_env_opts:?}").contains(raw_tok));
    let err = reg.resolve(&bad_env_opts).unwrap_err();
    assert!(!err.contains(raw_tok), "error leaked raw token: {err}");

    // Conflicting / HTTP-only flag combinations fail closed.
    let cors = vec![ALLOWED_ORIGIN.to_string()];
    let bad_cases = [
        StoreServerCliOpts {
            http: Some("127.0.0.1:0"),
            listen: Some(Path::new("/tmp/s.sock")),
            ..Default::default()
        },
        StoreServerCliOpts {
            http: Some("127.0.0.1:0"),
            auth_token_env: Some("TOK"),
            auth_config: Some(Path::new("/tmp/a.toml")),
            ..Default::default()
        },
        StoreServerCliOpts {
            database_url: Some("postgres://u@localhost/db"),
            database_url_file: Some(Path::new("/tmp/dsn")),
            ..Default::default()
        },
        StoreServerCliOpts {
            listen: Some(Path::new("/tmp/s.sock")),
            auth_token_env: Some("TOK"),
            ..Default::default()
        },
        StoreServerCliOpts {
            listen: Some(Path::new("/tmp/s.sock")),
            cors_origins: &cors,
            ..Default::default()
        },
    ];
    for case in &bad_cases {
        assert!(reg.resolve(case).is_err(), "expected error for {case:?}");
    }

    // Non-loopback bind without auth fails closed before binding.
    let err = start_store_http_server(StoreServerCliOpts {
        http: Some("0.0.0.0:0"),
        backend: Some("memory"),
        ..Default::default()
    })
    .await
    .err()
    .expect("non-loopback without auth must fail");
    assert!(err.contains("non-loopback"), "{err}");

    // Wildcard CORS origin fails closed.
    let wild = vec!["*".to_string()];
    let err = start_store_http_server(StoreServerCliOpts {
        http: Some("127.0.0.1:0"),
        backend: Some("memory"),
        cors_origins: &wild,
        ..Default::default()
    })
    .await
    .err()
    .expect("wildcard CORS must fail");
    assert!(err.contains("wildcard"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn store_backend_registry_resolution_and_custom_opener() {
    let mut reg = StoreBackendRegistry::with_defaults();
    for (raw, want) in [
        ("sqlite", "sqlite"),
        ("store", "sqlite"),
        ("memory", "memory"),
        (":memory:", "memory"),
        ("postgres", "postgres"),
        ("postgresql", "postgres"),
        ("postgres_store", "postgres"),
        ("postgres-store", "postgres"),
        ("postgresql_store", "postgres"),
    ] {
        let res = reg
            .resolve(&StoreServerCliOpts { backend: Some(raw), ..Default::default() })
            .unwrap_or_else(|e| panic!("resolve {raw}: {e}"));
        assert_eq!(res.kind().as_str(), want);
    }

    assert!(reg
        .resolve(&StoreServerCliOpts {
            backend: Some("bogus_nonexistent_backend"),
            ..Default::default()
        })
        .is_err());
    assert!(reg
        .resolve(&StoreServerCliOpts {
            backend: Some("sqlite"),
            database_url: Some("postgres://u@localhost/db"),
            ..Default::default()
        })
        .is_err());
    assert!(reg
        .resolve(&StoreServerCliOpts {
            backend: Some("memory"),
            scope: Some("acme"),
            ..Default::default()
        })
        .is_err());
    assert!(reg
        .resolve(&StoreServerCliOpts {
            database_url: Some("postgres://u@localhost/db"),
            ..Default::default()
        })
        .unwrap()
        .is_postgres());
    assert_eq!(
        reg.resolve(&StoreServerCliOpts {
            http: Some("127.0.0.1:0"),
            store_path: Some(Path::new("memory://")),
            ..Default::default()
        })
        .unwrap()
        .kind(),
        &StoreBackendKind::Memory
    );

    // Downstream-registered StoreServerOpener entry works cleanly over --http.
    let custom = StoreBackendEntry::from_opener(
        StoreBackendKind::Plugin("custom_sql".to_string()),
        "custom_sql_store",
        ["custom-sql"],
        StoreBackendCaps { accepts_database_url: true, accepts_scope: true },
        |_ctx| Ok(Arc::new(MemoryStoreServerOpener)),
    )
    .unwrap();
    reg.register(custom);

    let running = start_store_http_server_with(
        StoreServerCliOpts {
            http: Some("127.0.0.1:0"),
            backend: Some("custom-sql"),
            store_path: Some(Path::new("memory://")),
            scope: Some("tenant_a"),
            ..Default::default()
        },
        &reg,
    )
    .await
    .expect("start custom backend");
    assert_eq!(running.backend_kind().as_str(), "custom_sql");
    assert!(running.pure_store());
    assert!(!running.auth_configured());

    let hello: Value = http_client()
        .get(format!("{}/api/hello", running.base_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hello["role"], "store");
    assert_eq!(hello["protocol_version"], 2);
    running.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn auth_config_validation_and_unconfigured_deny_all() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    // Unconfigured loopback server mounts DenyAllAuthBackend -> 401 on every authed route.
    let mut srv = SpawnedStore::spawn(
        &home,
        &state,
        tmp.path().join("deny.err"),
        &["--output-format", "json", "state", "--http", "127.0.0.1:0", "--backend", "memory"],
        &[],
    )
    .expect("spawn deny-all store");
    assert_eq!(srv.banner["auth_configured"], false);
    let raw = http_client();
    let hello: Value = raw
        .get(format!("{}/api/hello", srv.base_url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hello["auth_modes"], json!([]));
    assert_eq!(
        raw.get(format!("{}/api/auth/status", srv.base_url)).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        raw.get(format!("{}/api/auth/status", srv.base_url))
            .bearer_auth("anything")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(srv.stop_gracefully().success());

    // Unset --auth-token-env fails closed at startup.
    let out = isolated_imp_cmd(&home, &state)
        .args([
            "state",
            "--http",
            "127.0.0.1:0",
            "--backend",
            "memory",
            "--auth-token-env",
            "IMP_DEFINITELY_UNSET_S1B_TOKEN",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unset or empty"));

    // Invalid --auth-config cases fail closed without leaking misplaced plaintext tokens.
    let secret_val = "plain-secret-must-not-leak-42";
    let bad_configs = [
        ("empty.toml", "".to_string(), "must configure"),
        (
            "plaintext.toml",
            format!(
                "[[tokens]]\nprincipal = \"human:alice\"\nscope = \"owner\"\ntoken = \"{secret_val}\"\n"
            ),
            "unknown field",
        ),
        (
            "agent_owner.toml",
            format!(
                "[[tokens]]\nprincipal = \"agent:bot\"\nscope = \"owner\"\ndigest_sha256 = \"{}\"\n",
                "00".repeat(32)
            ),
            "cannot be granted 'owner'",
        ),
        (
            "bad_digest.toml",
            "[[tokens]]\nprincipal = \"human:alice\"\nscope = \"peer\"\ndigest_sha256 = \"not-hex\"\n"
                .to_string(),
            "64 hex",
        ),
    ];
    for (name, body, needle) in bad_configs {
        let p = tmp.path().join(name);
        fs::write(&p, body).unwrap();
        let err = start_store_http_server(StoreServerCliOpts {
            http: Some("127.0.0.1:0"),
            backend: Some("memory"),
            auth_config: Some(&p),
            ..Default::default()
        })
        .await
        .err()
        .unwrap_or_else(|| panic!("{name} must fail"));
        assert!(err.contains(needle), "{name}: unexpected err: {err}");
        assert!(!err.contains(secret_val), "{name}: leaked secret: {err}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn pure_store_http_is_domain_free_and_enforces_agent_peer_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let cfg = write_fast_http_config(tmp.path());
    let cfg_s = cfg.to_string_lossy().into_owned();

    // `imp store --http` with `--auth-token-env` + `--principal agent:alpha`:
    // pure domain-free 6-primitive Store, zero swarm schemas/rules, zero swarm projections,
    // zero AgentServices/LLM keys.
    let db = tmp.path().join("pure.db");
    let db_s = db.to_string_lossy().into_owned();
    let mut srv = SpawnedStore::spawn(
        &home,
        &state,
        tmp.path().join("pure.err"),
        &[
            "--output-format",
            "json",
            "--config",
            &cfg_s,
            "--state",
            &db_s,
            "state",
            "--principal",
            ALPHA,
            "--http",
            "127.0.0.1:0",
            "--auth-token-env",
            "IMP_TEST_AGENT_TOK",
        ],
        &[("IMP_TEST_AGENT_TOK", ALPHA_TOKEN)],
    )
    .expect("spawn pure imp store --http");
    assert!(srv.banner.get("dialect").is_none());
    assert_eq!(srv.banner["pure_store"], true);
    let alpha = connect_backend(&srv.base_url, &[], ALPHA_TOKEN);
    assert_eq!(alpha.auth_status().unwrap().principal.as_str(), ALPHA);
    alpha
        .commit_with_meta(
            ALPHA,
            &[],
            &[put_node(
                "w-1",
                &["unregistered_widget", "user_channel"],
                ALPHA,
                json!({"ok": true}),
            )],
            &CommitMeta::default(),
        )
        .expect("pure imp store --http allows arbitrary node kinds and omits swarm rules");
    for ep in ["channels", "feed", "thread?thread_id=w-1", "tasks", "agents"] {
        assert_eq!(
            http_client()
                .get(format!("{}/api/v1/projections/{ep}", srv.base_url))
                .bearer_auth(ALPHA_TOKEN)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND,
            "pure imp store --http must return 404 for /api/v1/projections/{ep}"
        );
    }
    // `--auth-token-env` with agent principal is clamped to `peer` (no admin export).
    assert_eq!(
        http_client()
            .post(format!("{}/api/v1/admin/export", srv.base_url))
            .bearer_auth(ALPHA_TOKEN)
            .json(&json!({"op": "manifest"}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    drop(alpha);
    assert!(srv.stop_gracefully().success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn imp_store_http_sqlite_e2e_and_rolling_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let auth = write_auth_fixture(tmp.path());
    let cfg = write_fast_http_config(tmp.path());
    let db = tmp.path().join("shared.db");
    {
        let st = impromptu::supervise::open_sqlite_store_at(&db, false).await.unwrap();
        st.seed_owner("human:alice").unwrap();
    }
    let (auth_s, cfg_s, db_s) = (
        auth.config_path.to_string_lossy().into_owned(),
        cfg.to_string_lossy().into_owned(),
        db.to_string_lossy().into_owned(),
    );
    let args = [
        "--output-format",
        "json",
        "--config",
        &cfg_s,
        "--state",
        &db_s,
        "state",
        "--http",
        "127.0.0.1:0",
        "--backend",
        "sqlite",
        "--auth-config",
        &auth_s,
        "--cors-origin",
        ALLOWED_ORIGIN,
    ];
    let envs = [(VIEWER_TOKEN_ENV, VIEWER_TOKEN)];
    let rep_a = SpawnedStore::spawn(&home, &state, tmp.path().join("a.err"), &args, &envs)
        .expect("spawn sqlite replica A");
    let rep_b = SpawnedStore::spawn(&home, &state, tmp.path().join("b.err"), &args, &envs)
        .expect("spawn sqlite replica B");

    run_full_http_e2e_and_rolling_restart("sqlite", rep_a, rep_b, &auth, "sqlite").await;
}

fn find_pg_bin_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(dir) = std::env::var_os("IMP_TEST_PG_BIN_DIR") {
        candidates.push(PathBuf::from(dir));
    }
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".local/opt/postgresql-17.12/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path));
    }
    candidates.into_iter().find(|d| d.join("initdb").is_file() && d.join("pg_ctl").is_file())
}

struct DisposablePgCluster {
    pg_ctl: PathBuf,
    data_dir: PathBuf,
    dsn: String,
    _tmp: tempfile::TempDir,
}

impl DisposablePgCluster {
    fn start(pg_bin: &Path) -> Result<Self, String> {
        let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
        let data_dir = tmp.path().join("data");
        let sock_dir = tmp.path().join("sock");
        let log_file = tmp.path().join("pg.log");
        fs::create_dir_all(&sock_dir).map_err(|e| format!("mkdir sock: {e}"))?;

        let init = Command::new(pg_bin.join("initdb"))
            .args([
                "-D",
                &data_dir.to_string_lossy(),
                "-U",
                "imp",
                "--auth=trust",
                "--no-sync",
                "--encoding=UTF8",
                "--locale=C",
            ])
            .output()
            .map_err(|e| format!("run initdb: {e}"))?;
        if !init.status.success() {
            return Err(format!("initdb failed: {}", String::from_utf8_lossy(&init.stderr)));
        }

        let port = loop {
            let probe =
                std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
            let p = probe.local_addr().map_err(|e| format!("addr: {e}"))?.port();
            if p != 55430 && p != 7700 && p != 7701 {
                break p;
            }
        };

        let pg_ctl = pg_bin.join("pg_ctl");
        let opts = format!(
            "-k {} -h 127.0.0.1 -p {port} -c fsync=off -c synchronous_commit=off -c max_connections=32",
            sock_dir.to_string_lossy()
        );
        let start = Command::new(&pg_ctl)
            .args([
                "-D",
                &data_dir.to_string_lossy(),
                "-l",
                &log_file.to_string_lossy(),
                "-w",
                "-t",
                "15",
                "-o",
                &opts,
                "start",
            ])
            .output()
            .map_err(|e| format!("run pg_ctl start: {e}"))?;
        if !start.status.success() {
            let log = fs::read_to_string(&log_file).unwrap_or_default();
            return Err(format!(
                "pg_ctl start failed: {} | log: {log}",
                String::from_utf8_lossy(&start.stderr)
            ));
        }

        Ok(Self {
            pg_ctl,
            data_dir,
            dsn: format!("postgres://imp@127.0.0.1:{port}/postgres"),
            _tmp: tmp,
        })
    }
}

impl Drop for DisposablePgCluster {
    fn drop(&mut self) {
        let _ = Command::new(&self.pg_ctl)
            .args([
                "-D",
                &self.data_dir.to_string_lossy(),
                "-m",
                "immediate",
                "-w",
                "-t",
                "5",
                "stop",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)] // allow_core_test
async fn imp_store_http_postgres_17_e2e_and_rolling_restart_if_available() {
    let Some(pg_bin) = find_pg_bin_dir() else {
        eprintln!("skipping PostgreSQL 17 E2E canary: initdb/pg_ctl not found");
        return;
    };
    let cluster = tokio::task::spawn_blocking(move || DisposablePgCluster::start(&pg_bin))
        .await
        .expect("join pg start")
        .expect("start disposable PostgreSQL 17 cluster");

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let auth = write_auth_fixture(tmp.path());
    let cfg = write_fast_http_config(tmp.path());
    let dsn_file = tmp.path().join("pg.dsn");
    fs::write(&dsn_file, format!("{}\n", cluster.dsn)).unwrap();
    let (auth_s, cfg_s, dsn_file_s) = (
        auth.config_path.to_string_lossy().into_owned(),
        cfg.to_string_lossy().into_owned(),
        dsn_file.to_string_lossy().into_owned(),
    );

    // Replica A reads DSN from `IMP_DATABASE_URL`; replica B reads `--database-url-file`.
    let rep_a = match SpawnedStore::spawn(
        &home,
        &state,
        tmp.path().join("pg_a.err"),
        &[
            "--output-format",
            "json",
            "--config",
            &cfg_s,
            "state",
            "--http",
            "127.0.0.1:0",
            "--backend",
            "postgres",
            "--scope",
            "s1b_canary",
            "--auth-config",
            &auth_s,
            "--cors-origin",
            ALLOWED_ORIGIN,
        ],
        &[(VIEWER_TOKEN_ENV, VIEWER_TOKEN), ("IMP_DATABASE_URL", &cluster.dsn)],
    ) {
        Ok(s) => s,
        Err(e) if e.contains(impromptu_store::DRIVERLESS_BACKEND_ERR_MARKER) => {
            eprintln!("skipping PostgreSQL 17 E2E canary: driverless build ({e})");
            return;
        }
        Err(e) => panic!("spawn postgres replica A: {e}"),
    };

    // Seed only the `store_members` owner (not `imp state seed` `policy:*` docs) so the
    // PostgreSQL 17 canary stays a pure domain-free Store matching the SQLite test above.
    {
        let dsn = cluster.dsn.clone();
        let cfg_path = cfg.clone();
        tokio::task::spawn_blocking(move || {
            use impromptu_core::state::StoreServerBackendOpener as _;
            let opener = impromptu_postgres_store::PostgresStoreOpener::new(
                impromptu_postgres_store::PostgresStoreOptions::default()
                    .with_config_path(Some(cfg_path)),
            );
            let opened = opener
                .open_backend(&StoreOpenParams {
                    target: dsn,
                    scope: Some("s1b_canary".to_string()),
                    ..Default::default()
                })
                .expect("open postgres scope for seed_store_owner");
            impromptu_store::seed_store_owner(opened.backend.as_ref(), ALICE)
                .expect("seed postgres owner");
        })
        .await
        .expect("join postgres seed_store_owner");
    }

    let rep_b = SpawnedStore::spawn(
        &home,
        &state,
        tmp.path().join("pg_b.err"),
        &[
            "--output-format",
            "json",
            "--config",
            &cfg_s,
            "state",
            "--http",
            "127.0.0.1:0",
            "--backend",
            "postgres",
            "--database-url-file",
            &dsn_file_s,
            "--scope",
            "s1b_canary",
            "--auth-config",
            &auth_s,
            "--cors-origin",
            ALLOWED_ORIGIN,
        ],
        &[(VIEWER_TOKEN_ENV, VIEWER_TOKEN)],
    )
    .expect("spawn postgres replica B");

    run_full_http_e2e_and_rolling_restart("postgres-17", rep_a, rep_b, &auth, "postgres").await;

    // Also verify legacy `imp store --backend postgres --listen <sock>` now wires
    // `PostgresStoreOptions::with_store_initializer` (strict GraphSchemaRegistry).
    let sock = tmp.path().join("pg.sock");
    let sock_s = sock.to_string_lossy().into_owned();
    struct KillOnDrop(Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let daemon = KillOnDrop(
        isolated_imp_cmd(&home, &state)
            .args(["state", "--backend", "postgres", "--scope", "s1b_legacy", "--listen", &sock_s])
            .env("IMP_POSTGRES_URL", &cluster.dsn)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn legacy pg --listen"),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    while !sock.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(sock.exists(), "legacy pg --listen did not bind socket");
    let rpc = RpcStoreBackend::connect_unix(
        &sock,
        StoreOpenParams {
            target: cluster.dsn.clone(),
            scope: Some("s1b_legacy".to_string()),
            ..Default::default()
        },
    )
    .expect("connect legacy pg --listen");
    let bad = rpc.commit_with_meta(
        ALICE,
        &[],
        &[put_node("legacy-bad", &["unregistered_widget"], ALICE, json!({}))],
        &CommitMeta::default(),
    );
    assert!(
        bad.is_err(),
        "legacy pg --listen must enforce strict GraphSchemaRegistry via with_store_initializer"
    );
    rpc.commit_with_meta(
        ALICE,
        &[],
        &[put_node("legacy-ok", &["message"], ALICE, json!({"text": "ok"}))],
        &CommitMeta::default(),
    )
    .expect("legacy pg --listen accepts registered message node");
    drop(rpc);
    drop(daemon);
    drop(cluster);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn colocated_store_http_over_unix_socket_e2e_postgres_sqlite_and_fail_closed() {
    use impromptu::{
        start_colocated_store_http, ColocatedProxyReq, ColocatedStoreHttpOpts,
    };
    use impromptu_core::rpc::{RpcError, RpcErrorCode};
    use impromptu_store::{
        run_unix_store_server_with_opts_and_init, socket_admin_token_path, OpenedStore,
        StoreInitFn, StoreServerOpener, UnixStoreServerOpts, DEFAULT_HUMAN_PRINCIPAL,
        DEFAULT_STORE_ALIAS, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
    };
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::Mutex;

    struct SharedMemOpener {
        shared: OpenedStore,
        backend_name: &'static str,
        accepted_targets: Vec<String>,
        seen_opens: Arc<Mutex<Vec<StoreOpenParams>>>,
        open_count: Arc<Mutex<usize>>,
    }

    impl StoreServerOpener for SharedMemOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen_opens.lock().unwrap().push(params.clone());
            *self.open_count.lock().unwrap() += 1;
            let t = params.target.trim();
            if !self.accepted_targets.is_empty()
                && !self.accepted_targets.iter().any(|allowed| allowed == t)
            {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    format!(
                        "rejected target (secret=postgres://u:supersecret99@127.0.0.1:5432/db): {t}"
                    ),
                ));
            }
            Ok(OpenedStore {
                backend: Arc::clone(&self.shared.backend),
                backend_name: self.backend_name.to_string(),
                path: None,
                shared_hooks: self.shared.shared_hooks.clone(),
            })
        }
    }

    // Spawn a Unix-socket daemon mimicking `gimp store --backend postgres --listen pg.sock`
    // with a `0600 pg.sock.token` sidecar and custom `mutable_tag_prefixes`.
    let tmp = tempfile::tempdir().unwrap();
    let auth_dir = tmp.path().join("auth");
    let pg_sock = tmp.path().join("pg.sock");
    let redacted_uri =
        "postgres://impromptu:<redacted>@127.0.0.1:5432/impromptu?schema=impromptu";
    let pg_shared = MemoryStoreServerOpener
        .open(&StoreOpenParams { target: "memory://".into(), ..Default::default() })
        .unwrap();
    impromptu_store::seed_store_owner(pg_shared.backend.as_ref(), DEFAULT_HUMAN_PRINCIPAL).unwrap();
    let pg_seen = Arc::new(Mutex::new(Vec::new()));
    let pg_count = Arc::new(Mutex::new(0usize));
    let pg_opener: Arc<dyn StoreServerOpener> = Arc::new(SharedMemOpener {
        shared: pg_shared,
        backend_name: "postgres",
        accepted_targets: vec![
            String::new(),
            DEFAULT_STORE_ALIAS.to_string(),
            redacted_uri.to_string(),
        ],
        seen_opens: Arc::clone(&pg_seen),
        open_count: Arc::clone(&pg_count),
    });
    let pg_init: StoreInitFn = Arc::new(|store, _cfg| {
        store.update_protected_writes(|pw| {
            if !pw.mutable_tag_prefixes.iter().any(|p| p == "sock_tag:") {
                pw.mutable_tag_prefixes.push("sock_tag:".into());
            }
        })?;
        Ok(())
    });
    let pg_sock_srv = pg_sock.clone();
    let pg_srv = tokio::spawn(async move {
        run_unix_store_server_with_opts_and_init(
            "postgres_store",
            Some("0.1.0"),
            pg_opener,
            &pg_sock_srv,
            UnixStoreServerOpts::default(),
            Some(pg_init),
        )
        .await
    });
    let pg_tok = socket_admin_token_path(&pg_sock);
    let deadline = Instant::now() + Duration::from_secs(5);
    while (!pg_sock.exists() || !pg_tok.exists()) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(pg_sock.exists() && pg_tok.exists());

    // Live-swarm-like config: `[store] backend = "postgres"`, `[store.postgres]`, no IMP_POSTGRES_URL.
    let pg_cfg = tmp.path().join("live_swarm.toml");
    fs::write(
        &pg_cfg,
        "[store]\nbackend = \"postgres\"\n\n[store.postgres]\nschema = \"impromptu\"\nscope = \"default\"\n",
    )
    .unwrap();

    // Test (a): postgres over unix socket with IMP_POSTGRES_URL unset (both redacted URI and
    // omitted "default" target), serving /readyz, /api/hello, /api/v1/commit (as human:owner),
    // and /api/v1/read with allow_remote + allow_unauthenticated.
    let prev_pg_url = std::env::var_os("IMP_POSTGRES_URL");
    let prev_db_url = std::env::var_os("IMP_DATABASE_URL");
    let prev_sock = std::env::var_os(STORE_SOCKET_ENV);
    let prev_sock_be = std::env::var_os(STORE_SOCKET_BACKEND_ENV);
    let prev_target = std::env::var_os(STORE_BACKEND_ENV_TARGET);
    std::env::remove_var("IMP_POSTGRES_URL");
    std::env::remove_var("IMP_DATABASE_URL");
    std::env::remove_var(STORE_SOCKET_ENV);
    std::env::set_var(STORE_SOCKET_BACKEND_ENV, "postgres");
    std::env::remove_var(STORE_BACKEND_ENV_TARGET);

    let client = Client::new();
    let redacted_path = PathBuf::from(redacted_uri);

    for (case_label, explicit_store, use_env_sock) in [
        ("redacted_uri_explicit_sock", Some(redacted_path.as_path()), false),
        ("omitted_target_env_sock", None, true),
    ] {
        if use_env_sock {
            std::env::set_var(STORE_SOCKET_ENV, &pg_sock);
        } else {
            std::env::remove_var(STORE_SOCKET_ENV);
        }
        let colocated = start_colocated_store_http(ColocatedStoreHttpOpts {
            store: explicit_store,
            store_from_cli: false,
            preset_store: None,
            store_socket: if use_env_sock { None } else { Some(&pg_sock) },
            config_path: Some(&pg_cfg),
            bind_host: "0.0.0.0",
            non_loopback: true,
            allow_remote: true,
            allow_unauthenticated: true,
            auth_token: None,
            device_auth: false,
            auth_dir: None,
            default_auth_dir: &auth_dir,
            ui_base_path: "",
            public_url: None,
            cors_origins: &[],
            trusted_proxies: &[],
        })
        .await
        .unwrap_or_else(|e| panic!("{case_label} failed: {e}"));

        assert_eq!(colocated.default_store(), "default");
        let store_url = colocated.stores()[0].url.clone();
        let bearer = colocated
            .policy()
            .evaluate(&ColocatedProxyReq {
                method: "GET",
                path: "/stores/default/api/auth/status",
                peer_ip: Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                hosts: &[Some("127.0.0.1:7700")],
                ..Default::default()
            })
            .expect("proxy policy")
            .inject_bearer()
            .expect("auto bearer")
            .to_string();

        // /readyz & /api/hello
        let readyz = client.get(format!("{store_url}/readyz")).send().await.unwrap();
        assert_eq!(readyz.status(), StatusCode::OK, "{case_label} /readyz");
        let hello: Value = client
            .get(format!("{store_url}/api/hello"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hello["service"], "impromptu", "{case_label} /api/hello: {hello}");
        assert_eq!(hello["role"], "store", "{case_label} /api/hello: {hello}");
        assert_eq!(hello["base_path"], "/stores/default", "{case_label} /api/hello: {hello}");

        // /api/v1/commit as human:owner (never Admin) + /api/v1/read
        let node_id = format!("sock-{case_label}");
        let commit_resp = client
            .post(format!("{store_url}/api/v1/commit"))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .json(&json!({
                "ops": [put_node(&node_id, &["message"], DEFAULT_HUMAN_PRINCIPAL, json!({"text": case_label}))]
            }))
            .send()
            .await
            .unwrap();
        let commit_status = commit_resp.status();
        let commit_body_text = commit_resp.text().await.unwrap();
        assert_eq!(commit_status, StatusCode::OK, "{case_label} commit: {commit_body_text}");

        let read_req = ReadRequest::Read {
            read: StoreRead::Node { id: node_id.clone() },
            opts: ReadProjectionOpts::default(),
        };
        let read_resp: Value = client
            .post(format!("{store_url}/api/v1/read"))
            .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
            .json(&read_req)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            read_resp["result"]["Node"]["owner"], DEFAULT_HUMAN_PRINCIPAL,
            "{case_label} read: {read_resp}"
        );
        assert_eq!(read_resp["result"]["Node"]["body"]["text"], case_label);

        // Clean shutdown.
        colocated.shutdown().await;
    }

    // Test (b): backend mismatch (postgres socket does NOT hijack sqlite --state) and
    // secondary [[stores]] attachment bypasses the postgres socket.
    let sec_db = tmp.path().join("secondary.db");
    let multi_cfg = tmp.path().join("multi.toml");
    fs::write(
        &multi_cfg,
        format!(
            "[store]\nbackend = \"postgres\"\n\n[store.postgres]\nschema = \"impromptu\"\nscope = \"default\"\n\n[[stores]]\nalias = \"sec_sqlite\"\npath = \"{}\"\n",
            sec_db.display()
        ),
    )
    .unwrap();
    let opens_before_multi = *pg_count.lock().unwrap();
    let multi_colocated = start_colocated_store_http(ColocatedStoreHttpOpts {
        store: None,
        store_from_cli: false,
        preset_store: None,
        store_socket: Some(&pg_sock),
        config_path: Some(&multi_cfg),
        bind_host: "127.0.0.1",
        non_loopback: false,
        allow_remote: false,
        allow_unauthenticated: false,
        auth_token: None,
        device_auth: false,
        auth_dir: None,
        default_auth_dir: &auth_dir,
        ui_base_path: "",
        public_url: None,
        cors_origins: &[],
        trusted_proxies: &[],
    })
    .await
    .expect("primary postgres over socket + secondary sqlite direct");
    assert_eq!(multi_colocated.stores().len(), 2);
    assert_eq!(
        *pg_count.lock().unwrap(),
        opens_before_multi + 1,
        "only primary postgres store should open over pg.sock, never secondary sqlite"
    );
    assert!(sec_db.exists(), "secondary sqlite store must open locally");
    multi_colocated.shutdown().await;

    // Explicit sqlite --state while IMP_STORE_SOCKET_BACKEND=postgres must NOT hit pg.sock.
    let override_db = tmp.path().join("override_sqlite.db");
    let opens_before_override = *pg_count.lock().unwrap();
    let sqlite_override = start_colocated_store_http(ColocatedStoreHttpOpts {
        store: Some(&override_db),
        store_from_cli: true,
        preset_store: None,
        store_socket: Some(&pg_sock),
        config_path: Some(&pg_cfg),
        bind_host: "127.0.0.1",
        non_loopback: false,
        allow_remote: false,
        allow_unauthenticated: false,
        auth_token: None,
        device_auth: false,
        auth_dir: None,
        default_auth_dir: &auth_dir,
        ui_base_path: "",
        public_url: None,
        cors_origins: &[],
        trusted_proxies: &[],
    })
    .await
    .expect("sqlite --state must bypass postgres socket");
    assert_eq!(
        *pg_count.lock().unwrap(),
        opens_before_override,
        "postgres socket must not intercept sqlite --state"
    );
    assert!(override_db.exists());
    sqlite_override.shutdown().await;

    // Test (c): strict fail-closed on missing/dead socket, bad auth token, and server_mu mismatch.
    let dead_sock = tmp.path().join("dead.sock");
    let dead_err = match start_colocated_store_http(ColocatedStoreHttpOpts {
        store: None,
        store_from_cli: false,
        preset_store: None,
        store_socket: Some(&dead_sock),
        config_path: Some(&pg_cfg),
        bind_host: "127.0.0.1",
        non_loopback: false,
        allow_remote: false,
        allow_unauthenticated: false,
        auth_token: None,
        device_auth: false,
        auth_dir: None,
        default_auth_dir: &auth_dir,
        ui_base_path: "",
        public_url: None,
        cors_origins: &[],
        trusted_proxies: &[],
    })
    .await
    {
        Ok(r) => {
            r.shutdown().await;
            panic!("dead socket must fail closed");
        }
        Err(e) => e,
    };
    assert!(dead_err.contains("dead.sock") || dead_err.contains("connect"), "{dead_err}");

    // Bad IMP_STORE_AUTH_TOKEN fails closed without fallback.
    std::env::set_var("IMP_STORE_AUTH_TOKEN", "human:owner.0000000000000000000000000000000000000000000000000000000000000000");
    let bad_tok_err = match start_colocated_store_http(ColocatedStoreHttpOpts {
        store: None,
        store_from_cli: false,
        preset_store: None,
        store_socket: Some(&pg_sock),
        config_path: Some(&pg_cfg),
        bind_host: "127.0.0.1",
        non_loopback: false,
        allow_remote: false,
        allow_unauthenticated: false,
        auth_token: None,
        device_auth: false,
        auth_dir: None,
        default_auth_dir: &auth_dir,
        ui_base_path: "",
        public_url: None,
        cors_origins: &[],
        trusted_proxies: &[],
    })
    .await
    {
        Ok(r) => {
            r.shutdown().await;
            panic!("bad auth token must fail closed");
        }
        Err(e) => e,
    };
    std::env::remove_var("IMP_STORE_AUTH_TOKEN");
    assert!(
        bad_tok_err.to_ascii_lowercase().contains("auth")
            || bad_tok_err.to_ascii_lowercase().contains("permission")
            || bad_tok_err.to_ascii_lowercase().contains("unauthenticated"),
        "{bad_tok_err}"
    );

    // ADR 0001: shared roster config without authentication fails closed even over loopback.
    let mu_cfg = tmp.path().join("mu_pg.toml");
    fs::write(
        &mu_cfg,
        "[store]\nbackend = \"postgres\"\n\n[store.postgres]\nschema = \"impromptu\"\nscope = \"default\"\n\n[plugins.rbac.roster]\nowners = [\"human:alice\", \"human:bob\"]\n",
    )
    .unwrap();
    let mu_err = match start_colocated_store_http(ColocatedStoreHttpOpts {
        store: None,
        store_from_cli: false,
        preset_store: None,
        store_socket: Some(&pg_sock),
        config_path: Some(&mu_cfg),
        bind_host: "127.0.0.1",
        non_loopback: false,
        allow_remote: false,
        allow_unauthenticated: false,
        auth_token: None,
        device_auth: false,
        auth_dir: None,
        default_auth_dir: &auth_dir,
        ui_base_path: "",
        public_url: None,
        cors_origins: &[],
        trusted_proxies: &[],
    })
    .await
    {
        Ok(r) => {
            r.shutdown().await;
            panic!("unauthenticated shared roster must fail closed");
        }
        Err(e) => e,
    };
    assert!(mu_err.contains("shared store") || mu_err.contains("authentication"), "{mu_err}");

    // Test (d): sqlite primary with unset IMP_STORE_SOCKET_BACKEND routes over the sqlite socket
    // (and fails closed if dead rather than falling back to local SQLite).
    std::env::remove_var(STORE_SOCKET_BACKEND_ENV);
    std::env::remove_var(STORE_SOCKET_ENV);
    let sqlite_sock = tmp.path().join("sqlite.sock");
    let sqlite_db = tmp.path().join("primary_sqlite.db");
    let sqlite_shared = MemoryStoreServerOpener
        .open(&StoreOpenParams { target: "memory://".into(), ..Default::default() })
        .unwrap();
    impromptu_store::seed_store_owner(sqlite_shared.backend.as_ref(), DEFAULT_HUMAN_PRINCIPAL).unwrap();
    let sqlite_seen = Arc::new(Mutex::new(Vec::new()));
    let sqlite_count = Arc::new(Mutex::new(0usize));
    let sqlite_opener: Arc<dyn StoreServerOpener> = Arc::new(SharedMemOpener {
        shared: sqlite_shared,
        backend_name: "sqlite",
        accepted_targets: Vec::new(),
        seen_opens: Arc::clone(&sqlite_seen),
        open_count: Arc::clone(&sqlite_count),
    });
    let sqlite_sock_srv = sqlite_sock.clone();
    let sqlite_srv = tokio::spawn(async move {
        run_unix_store_server_with_opts_and_init(
            "store",
            Some("0.1.0"),
            sqlite_opener,
            &sqlite_sock_srv,
            UnixStoreServerOpts::default(),
            None,
        )
        .await
    });
    let sqlite_tok = socket_admin_token_path(&sqlite_sock);
    let deadline = Instant::now() + Duration::from_secs(5);
    while (!sqlite_sock.exists() || !sqlite_tok.exists()) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(sqlite_sock.exists() && sqlite_tok.exists());

    let sqlite_colocated = start_colocated_store_http(ColocatedStoreHttpOpts {
        store: Some(&sqlite_db),
        store_from_cli: true,
        preset_store: None,
        store_socket: Some(&sqlite_sock),
        config_path: None,
        bind_host: "127.0.0.1",
        non_loopback: false,
        allow_remote: false,
        allow_unauthenticated: false,
        auth_token: None,
        device_auth: false,
        auth_dir: None,
        default_auth_dir: &auth_dir,
        ui_base_path: "",
        public_url: None,
        cors_origins: &[],
        trusted_proxies: &[],
    })
    .await
    .expect("sqlite primary must open via sqlite.sock when IMP_STORE_SOCKET_BACKEND is unset");
    assert_eq!(*sqlite_count.lock().unwrap(), 1);
    assert!(
        !sqlite_db.exists(),
        "routing sqlite primary through sqlite.sock must not open local sqlite file directly"
    );
    sqlite_colocated.shutdown().await;

    // Restore env before cleaning up background servers.
    let restore = |k: &str, v: Option<std::ffi::OsString>| match v {
        Some(val) => std::env::set_var(k, val),
        None => std::env::remove_var(k),
    };
    restore("IMP_POSTGRES_URL", prev_pg_url);
    restore("IMP_DATABASE_URL", prev_db_url);
    restore(STORE_SOCKET_ENV, prev_sock);
    restore(STORE_SOCKET_BACKEND_ENV, prev_sock_be);
    restore(STORE_BACKEND_ENV_TARGET, prev_target);

    sqlite_srv.abort();
    let _ = sqlite_srv.await;
    pg_srv.abort();
    let _ = pg_srv.await;
}

#[cfg(unix)]
fn collect_child_pids(pid: u32) -> Vec<u32> {
    #[cfg(target_os = "linux")]
    {
        let mut kids = std::collections::BTreeSet::new();
        let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) else {
            return Vec::new();
        };
        for entry in tasks.flatten() {
            if let Ok(raw) = fs::read_to_string(entry.path().join("children")) {
                for tok in raw.split_whitespace() {
                    if let Ok(cpid) = tok.parse::<u32>() {
                        kids.insert(cpid);
                    }
                }
            }
        }
        kids.into_iter().collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        Vec::new()
    }
}

#[cfg(unix)]
fn assert_no_orphaned_children(kids: &[u32], label: &str) {
    #[cfg(target_os = "linux")]
    {
        let alive: Vec<u32> = kids
            .iter()
            .copied()
            .filter(|cpid| {
                let Ok(stat) = fs::read_to_string(format!("/proc/{cpid}/stat")) else {
                    return false;
                };
                let state = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next());
                state != Some("Z")
            })
            .collect();
        assert!(alive.is_empty(), "{label}: orphaned child PIDs still alive: {alive:?}");
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (kids, label);
    }
}

#[cfg(unix)]
async fn signal_and_wait_exit(
    child: &mut Child,
    sig: nix::sys::signal::Signal,
    timeout: Duration,
    label: &str,
) -> (std::process::ExitStatus, Duration) {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    let t0 = Instant::now();
    kill(Pid::from_raw(child.id() as i32), sig)
        .unwrap_or_else(|e| panic!("{label}: failed to send {sig:?}: {e}"));
    loop {
        if let Some(status) = child.try_wait().expect("try_wait child") {
            return (status, t0.elapsed());
        }
        if t0.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{label}: did not exit within {timeout:?} after {sig:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
async fn open_live_sse(
    http: &Client,
    url: &str,
    token: &str,
    label: &str,
) -> reqwest::Response {
    let mut resp = http
        .get(url)
        .bearer_auth(token)
        .header(header::ACCEPT, "text/event-stream")
        .send()
        .await
        .unwrap_or_else(|e| panic!("{label}: GET {url} failed: {e}"));
    assert_eq!(resp.status(), StatusCode::OK, "{label}: {url}");
    let mut acc = String::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !acc.contains("event: hello") {
            let chunk = resp
                .chunk()
                .await
                .unwrap_or_else(|e| panic!("{label}: read SSE chunk on {url}: {e}"))
                .unwrap_or_else(|| {
                    panic!("{label}: unexpected EOF before SSE hello on {url} (got {acc:?})")
                });
            acc.push_str(&String::from_utf8_lossy(&chunk));
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{label}: timed out waiting for SSE hello on {url} (got {acc:?})"));
    resp
}

#[cfg(unix)]
#[tokio::test]
async fn store_and_state_http_exit_promptly_on_sigint_and_sigterm() {
    use nix::sys::signal::Signal;

    let tmp = tempfile::tempdir().expect("tempdir");
    let http = Client::builder().no_proxy().build().expect("http client");
    let tok_env = "IMP_TEST_SIGINT_TOKEN";

    let cases = [
        ("state", Signal::SIGINT, false),
        ("state", Signal::SIGTERM, false),
        ("state", Signal::SIGINT, true),
        ("state", Signal::SIGTERM, true),
    ];

    for (idx, (subcmd, sig, with_sse)) in cases.into_iter().enumerate() {
        let label = format!("imp {subcmd} --http sig={sig:?} sse={with_sse}");
        let case_dir = tmp.path().join(format!("case-{idx}"));
        let home = case_dir.join("home");
        let state = case_dir.join("state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        let db_path = case_dir.join("store.db");
        let db_str = db_path.to_string_lossy().into_owned();
        let mut srv = SpawnedStore::spawn(
            &home,
            &state,
            case_dir.join("stderr.log"),
            &[
                "--output-format",
                "json",
                "--state",
                &db_str,
                subcmd,
                "--http",
                "127.0.0.1:0",
                "--auth-token-env",
                tok_env,
            ],
            &[(tok_env, ALICE_TOKEN)],
        )
        .unwrap_or_else(|e| panic!("{label}: {e}"));
        let addr: std::net::SocketAddr = srv.banner["addr"].as_str().unwrap().parse().unwrap();

        let mut streams = Vec::new();
        if with_sse {
            for path in ["/api/v1/events", "/api/v1/traces/stream", "/api/v1/relay/events"] {
                let url = format!("{}{path}", srv.base_url);
                streams.push(open_live_sse(&http, &url, ALICE_TOKEN, &label).await);
            }
        }

        let kids = collect_child_pids(srv.child.id());
        let (status, elapsed) =
            signal_and_wait_exit(&mut srv.child, sig, Duration::from_secs(2), &label).await;
        assert!(
            status.success(),
            "{label}: expected clean exit, got {status:?} | stderr: {}",
            srv.stderr_text()
        );
        assert!(elapsed < Duration::from_secs(2), "{label}: took {elapsed:?}");
        assert_no_orphaned_children(&kids, &label);
        let rebound = std::net::TcpListener::bind(addr)
            .unwrap_or_else(|e| panic!("{label}: port {addr} not immediately re-bindable: {e}"));
        drop(rebound);
        drop(streams);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn store_http_stalled_request_drains_bounded_and_second_signal_force_exits() {
    use nix::sys::signal::{kill, Signal};
    use nix::unistd::Pid;
    use tokio::io::AsyncWriteExt;

    let tmp = tempfile::tempdir().expect("tempdir");
    let tok_env = "IMP_TEST_STALL_TOKEN";

    let spawn_case = |name: &str| -> (SpawnedStore, std::net::SocketAddr) {
        let case_dir = tmp.path().join(name);
        let home = case_dir.join("home");
        let state = case_dir.join("state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        let db_str = case_dir.join("store.db").to_string_lossy().into_owned();
        let srv = SpawnedStore::spawn(
            &home,
            &state,
            case_dir.join("stderr.log"),
            &[
                "--output-format",
                "json",
                "--state",
                &db_str,
                "state",
                "--http",
                "127.0.0.1:0",
                "--auth-token-env",
                tok_env,
            ],
            &[(tok_env, ALICE_TOKEN)],
        )
        .unwrap_or_else(|e| panic!("{name}: {e}"));
        let addr = srv.banner["addr"].as_str().unwrap().parse().unwrap();
        (srv, addr)
    };

    // Single SIGINT/SIGTERM exits cleanly within < 2s despite a stalled partial request
    // or incomplete POST body (cannot be expressed via reqwest).
    for (name, sig, payload) in [
        (
            "partial-header-sigint",
            Signal::SIGINT,
            "GET /healthz HTTP/1.1\r\nHost: localhost\r\n".to_string(),
        ),
        (
            "incomplete-post-sigterm",
            Signal::SIGTERM,
            format!(
                "POST /api/v1/read HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {ALICE_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: 1000\r\n\r\n{{"
            ),
        ),
    ] {
        let (mut srv, addr) = spawn_case(name);
        let mut stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
        stalled.write_all(payload.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let kids = collect_child_pids(srv.child.id());
        let (status, elapsed) =
            signal_and_wait_exit(&mut srv.child, sig, Duration::from_secs(2), name).await;
        assert!(
            status.success(),
            "{name}: expected clean exit, got {status:?} | stderr: {}",
            srv.stderr_text()
        );
        assert!(elapsed < Duration::from_secs(2), "{name}: took {elapsed:?}");
        assert_no_orphaned_children(&kids, name);
        let rebound = std::net::TcpListener::bind(addr)
            .unwrap_or_else(|e| panic!("{name}: port {addr} not immediately re-bindable: {e}"));
        drop(rebound);
        drop(stalled);
    }

    // Second SIGINT during an active graceful drain forces immediate exit (130), while
    // duplicate SIGTERM stays idempotent (clean exit 0 within the bounded < 2s drain) so
    // repeated PR_SET_PDEATHSIG / supervisor SIGTERMs never skip cleanup guards.
    for (name, sig, want_code, max_wait) in [
        ("double-sigint", Signal::SIGINT, 130, Duration::from_millis(500)),
        ("double-sigterm", Signal::SIGTERM, 0, Duration::from_secs(2)),
    ] {
        let (mut srv, addr) = spawn_case(name);
        let mut stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
        stalled.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;

        let kids = collect_child_pids(srv.child.id());
        kill(Pid::from_raw(srv.child.id() as i32), sig).expect("send first signal");

        // Wait until the listener closes so we know the first signal entered graceful drain.
        let drain_wait = Instant::now() + Duration::from_millis(600);
        let mut listener_closed = false;
        while Instant::now() < drain_wait {
            if tokio::net::TcpStream::connect(addr).await.is_err() {
                listener_closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(listener_closed, "{name}: listener did not close after first {sig:?}");
        assert!(
            srv.child.try_wait().unwrap().is_none(),
            "{name}: expected server to still be draining before second signal"
        );

        let (status, elapsed) =
            signal_and_wait_exit(&mut srv.child, sig, max_wait, name).await;
        assert_eq!(
            status.code(),
            Some(want_code),
            "{name}: expected exit code {want_code}, got {status:?} | stderr: {}",
            srv.stderr_text()
        );
        assert!(elapsed < max_wait, "{name}: took {elapsed:?}");
        assert_no_orphaned_children(&kids, name);
        let rebound = std::net::TcpListener::bind(addr)
            .unwrap_or_else(|e| panic!("{name}: port {addr} not immediately re-bindable: {e}"));
        drop(rebound);
        drop(stalled);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn store_and_state_stdio_serve_rpc_and_exit_promptly_on_signal_or_eof() {
    use nix::sys::signal::Signal;
    use std::io::Write as _;

    let tmp = tempfile::tempdir().expect("tempdir");
    let cases = [
        ("state", Some(Signal::SIGINT)),
        ("state", Some(Signal::SIGTERM)),
        ("state", None),
    ];

    for (idx, (subcmd, sig)) in cases.into_iter().enumerate() {
        let label = format!("imp {subcmd} stdio sig={sig:?}");
        let case_dir = tmp.path().join(format!("stdio-{idx}"));
        let home = case_dir.join("home");
        let state = case_dir.join("state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&state).unwrap();
        let stderr_path = case_dir.join("stderr.log");
        let stderr_file = fs::File::create(&stderr_path).unwrap();
        let mut child = isolated_imp_cmd(&home, &state)
            .arg(subcmd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .unwrap_or_else(|e| panic!("{label}: spawn failed: {e}"));

        let mut stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"rpc/methods\"}\n")
            .unwrap();
        stdin.flush().unwrap();

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let res = reader.read_line(&mut line).map(|n| (n, line));
            let _ = tx.send(res);
        });
        let (n, reply) = match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(pair)) => pair,
            other => {
                let _ = child.kill();
                let _ = child.wait();
                let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
                panic!("{label}: rpc/methods failed ({other:?}) | stderr: {stderr}");
            }
        };
        if !(n > 0 && reply.contains("\"id\":1")) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{label}: unexpected reply: {reply:?}");
        }

        let kids = collect_child_pids(child.id());
        let (status, elapsed) = match sig {
            Some(s) => {
                // Keep stdin pipe open so the reader thread stays blocked in read(0).
                let out =
                    signal_and_wait_exit(&mut child, s, Duration::from_secs(2), &label).await;
                drop(stdin);
                out
            }
            None => {
                let t0 = Instant::now();
                drop(stdin);
                loop {
                    if let Some(st) = child.try_wait().unwrap() {
                        break (st, t0.elapsed());
                    }
                    if t0.elapsed() >= Duration::from_secs(2) {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("{label}: did not exit within 2s after stdin EOF");
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        };
        let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
        assert!(status.success(), "{label}: expected clean exit, got {status:?} | stderr: {stderr}");
        assert!(elapsed < Duration::from_secs(2), "{label}: took {elapsed:?}");
        assert_no_orphaned_children(&kids, &label);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn static_ui_proxied_sse_exits_promptly_on_sigint() {
    use nix::sys::signal::Signal;

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let db_str = tmp.path().join("store.db").to_string_lossy().into_owned();
    let tok_env = "IMP_TEST_UI_SIGINT_TOKEN";

    let mut store = SpawnedStore::spawn(
        &home,
        &state,
        tmp.path().join("store.stderr"),
        &[
            "--output-format",
            "json",
            "--state",
            &db_str,
            "state",
            "--http",
            "127.0.0.1:0",
            "--auth-token-env",
            tok_env,
        ],
        &[(tok_env, ALICE_TOKEN)],
    )
    .expect("spawn backing imp store --http");
    let store_kv = format!("primary={}", store.base_url);
    let mut ui = SpawnedStore::spawn(
        &home,
        &state,
        tmp.path().join("ui.stderr"),
        &[
            "--output-format",
            "jsonl",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--state",
            &store_kv,
            "--default-state",
            "primary",
            "--same-origin-proxy",
        ],
        &[],
    )
    .expect("spawn static imp ui");
    let ui_addr: std::net::SocketAddr = ui.banner["addr"].as_str().unwrap().parse().unwrap();
    let store_addr: std::net::SocketAddr = store.banner["addr"].as_str().unwrap().parse().unwrap();

    let http = Client::builder().no_proxy().build().expect("http client");
    let sse = open_live_sse(
        &http,
        &format!("{}/stores/primary/api/v1/events", ui.base_url),
        ALICE_TOKEN,
        "static-ui-proxied-sse",
    )
    .await;

    let ui_kids = collect_child_pids(ui.child.id());
    let (ui_status, ui_elapsed) = signal_and_wait_exit(
        &mut ui.child,
        Signal::SIGINT,
        Duration::from_secs(2),
        "static-ui-proxied-sse",
    )
    .await;
    assert!(
        ui_status.success(),
        "static imp ui: expected clean exit, got {ui_status:?} | stderr: {}",
        ui.stderr_text()
    );
    assert!(ui_elapsed < Duration::from_secs(2), "static imp ui took {ui_elapsed:?}");
    assert_no_orphaned_children(&ui_kids, "static-ui-proxied-sse");
    drop(std::net::TcpListener::bind(ui_addr).expect("ui port must be immediately re-bindable"));
    drop(sse);

    let store_kids = collect_child_pids(store.child.id());
    let (store_status, store_elapsed) = signal_and_wait_exit(
        &mut store.child,
        Signal::SIGINT,
        Duration::from_secs(2),
        "backing-store-http",
    )
    .await;
    assert!(store_status.success(), "backing store: got {store_status:?}");
    assert!(store_elapsed < Duration::from_secs(2), "backing store took {store_elapsed:?}");
    assert_no_orphaned_children(&store_kids, "backing-store-http");
    drop(
        std::net::TcpListener::bind(store_addr)
            .expect("store port must be immediately re-bindable"),
    );
}

#[tokio::test]
async fn spawn_signal_shutdown_returns_on_programmatic_cancel() {
    let shutdown = impromptu_core::CancellationToken::new();
    let sig_task = impromptu::runtime::spawn_signal_shutdown(&shutdown);
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), sig_task)
        .await
        .expect("sig_task must exit promptly on programmatic cancel")
        .expect("sig_task must not panic");
}

#[tokio::test]
async fn fresh_colocated_imp_ui_projects_opt_in_providers_and_persists_toggle() {
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path();
    let cfg = home.join("cfg").join("impromptu").join("config.toml");
    let store = home.join("state").join("impromptu").join("store.db");
    let empty_bin = home.join("empty-bin");
    fs::create_dir_all(&empty_bin).expect("mkdir empty-bin");
    let imp_bin = common::find_imp_binary();

    let init = Command::new(&imp_bin)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("cfg"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("PATH", &empty_bin)
        .env_remove("IMP_CONFIG")
        .env_remove("IMP_STORE")
        .env_remove("IMP_STORE_SOCKET")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .args(["up", "--init-only", "--config"])
        .arg(&cfg)
        .arg("--state")
        .arg(&store)
        .output()
        .expect("run imp setup init");
    assert!(
        init.status.success(),
        "imp setup init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );

    let spawn_ui = || -> (ChildGuard, String) {
        let mut child = Command::new(&imp_bin)
            .env("HOME", home)
            .env("XDG_CONFIG_HOME", home.join("cfg"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("PATH", &empty_bin)
            .env_remove("IMP_CONFIG")
            .env_remove("IMP_STORE")
            .env_remove("IMP_STORE_SOCKET")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("GEMINI_API_KEY")
            .arg("--config")
            .arg(&cfg)
            .arg("--state")
            .arg(&store)
            .args(["ui", "--port", "0"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn imp ui");
        let stdout = child.stdout.take().expect("stdout");
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read banner");
        let url = line
            .trim()
            .strip_prefix("store-ui listening on ")
            .unwrap_or_else(|| panic!("unexpected imp ui banner: {line:?}"))
            .to_string();
        (ChildGuard(child), url)
    };

    let client = Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .expect("http client");

    let post_json = |base: &str, path: &str, body: Value| {
        client
            .post(format!("{base}{path}"))
            .header(header::ORIGIN, base)
            .json(&body)
            .send()
    };

    let (ui1, url1) = spawn_ui();

    // 1. All four built-in opt-in provider packages and system:host_seal_key are projected.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let resp = post_json(
            &url1,
            "/stores/default/api/v1/read",
            json!({ "op": "read", "read": { "Nodes": { "tags": ["plugin_setup"], "limit": 200 } } }),
        )
        .await
        .expect("read plugin_setup");
        assert_eq!(resp.status(), StatusCode::OK);
        let val: Value = resp.json().await.expect("json");
        let nodes = val["result"]["Nodes"].as_array().cloned().unwrap_or_default();
        let mut found_names: Vec<String> = nodes
            .iter()
            .filter_map(|n| n["body"]["plugin"].as_str().map(str::to_string))
            .collect();
        found_names.sort();
        if ["acp", "claude", "codex", "gemini", "grok"]
            .iter()
            .all(|p| found_names.iter().any(|f| f == p))
        {
            for n in &nodes {
                let name = n["body"]["plugin"].as_str().unwrap_or("");
                if matches!(name, "acp" | "claude" | "codex" | "gemini" | "grok") {
                    assert_eq!(n["body"]["enabled"], false, "{name} must start disabled");
                    assert_eq!(n["body"]["has_setup"], true, "{name} has_setup");
                    assert_eq!(n["body"]["is_harness_provider"], true, "{name} is_harness_provider");
                }
            }
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for plugin_setup nodes; got {found_names:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let seal_resp: Value = post_json(
        &url1,
        "/stores/default/api/v1/read",
        json!({ "op": "read", "read": { "Node": { "id": "system:host_seal_key" } } }),
    )
    .await
    .expect("read seal key")
    .json()
    .await
    .expect("seal json");
    assert_eq!(seal_resp["result"]["Node"]["owner"], "agent:lead");
    assert_eq!(
        seal_resp["result"]["Node"]["body"]["alg"],
        "hpke-p256-hkdf-sha256-aes256gcm"
    );

    // 2. Commit an unrelated op (agent.ping) and setup.toggle_plugin for gemini.
    let commit_resp = post_json(
        &url1,
        "/stores/default/api/v1/commit",
        json!({
            "client_op_id": "ui-toggle-gemini",
            "preconditions": [
                { "NodeVersion": { "id": "cmd:ui-ping", "expected": 0 } },
                { "NodeVersion": { "id": "cmd:ui-toggle-gemini", "expected": 0 } }
            ],
            "ops": [
                {
                    "PutNode": {
                        "id": "cmd:ui-ping",
                        "tags": ["agent_command", "status:queued", "op:agent.ping"],
                        "body": { "op": "agent.ping", "door": "read", "params": {} }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:ui-ping",
                        "dst": "agent:lead",
                        "kind": "assigned_to"
                    }
                },
                {
                    "PutNode": {
                        "id": "cmd:ui-toggle-gemini",
                        "tags": ["agent_command", "status:queued", "op:setup.toggle_plugin"],
                        "body": {
                            "op": "setup.toggle_plugin",
                            "door": "two_way",
                            "params": { "plugin": "gemini", "enabled": true },
                            "client_op_id": "ui-toggle-gemini"
                        }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:ui-toggle-gemini",
                        "dst": "agent:lead",
                        "kind": "assigned_to"
                    }
                },
                {
                    "PutNode": {
                        "id": "cmd:ui-cloud-health",
                        "tags": ["agent_command", "status:queued", "op:cloud.health"],
                        "body": {
                            "op": "cloud.health",
                            "door": "read",
                            "params": {},
                            "client_op_id": "ui-cloud-health"
                        }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:ui-cloud-health",
                        "dst": "agent:lead",
                        "kind": "assigned_to"
                    }
                },
                {
                    "PutNode": {
                        "id": "cmd:ui-mirror-status",
                        "tags": ["agent_command", "status:queued", "op:state.mirror_status"],
                        "body": {
                            "op": "state.mirror_status",
                            "door": "read",
                            "params": {},
                            "client_op_id": "ui-mirror-status"
                        }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:ui-mirror-status",
                        "dst": "agent:lead",
                        "kind": "assigned_to"
                    }
                }
            ]
        }),
    )
    .await
    .expect("commit commands");
    assert_eq!(commit_resp.status(), StatusCode::OK);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let v: Value = post_json(
            &url1,
            "/stores/default/api/v1/read",
            json!({ "op": "read", "read": { "Node": { "id": "cmd:ui-toggle-gemini" } } }),
        )
        .await
        .expect("read cmd")
        .json()
        .await
        .expect("cmd json");
        let tags = v["result"]["Node"]["tags"].as_array().cloned().unwrap_or_default();
        if tags.iter().any(|t| t == "status:succeeded") {
            assert_eq!(v["result"]["Node"]["body"]["result"]["enabled"], true);
            assert_eq!(
                v["result"]["Node"]["body"]["result"]["activation"],
                "saved_for_next_run"
            );
            break;
        }
        assert!(
            !tags.iter().any(|t| t == "status:failed"),
            "setup.toggle_plugin failed: {v}"
        );
        assert!(std::time::Instant::now() < deadline, "timed out waiting for toggle: {v}");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    // Host cloud.health and state.mirror_status are also executed by the colocated worker.
    for cmd_id in ["cmd:ui-cloud-health", "cmd:ui-mirror-status"] {
        loop {
            let v: Value = post_json(
                &url1,
                "/stores/default/api/v1/read",
                json!({ "op": "read", "read": { "Node": { "id": cmd_id } } }),
            )
            .await
            .expect("read cloud cmd")
            .json()
            .await
            .expect("cloud cmd json");
            let tags = v["result"]["Node"]["tags"].as_array().cloned().unwrap_or_default();
            if tags.iter().any(|t| t == "status:succeeded") {
                let res = &v["result"]["Node"]["body"]["result"];
                assert_eq!(res["ok"], true, "{cmd_id} result: {res}");
                if cmd_id == "cmd:ui-cloud-health" {
                    assert_eq!(res["health"]["backend"], "sqlite", "{res}");
                } else {
                    assert!(res["status"].is_null(), "fresh mirror status should be null: {res}");
                }
                break;
            }
            assert!(
                !tags.iter().any(|t| t == "status:failed"),
                "{cmd_id} failed: {v}"
            );
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {cmd_id}: {v}");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    // Unrelated op stays queued (never claimed or marked E_UNKNOWN_OP).
    let ping_v: Value = post_json(
        &url1,
        "/stores/default/api/v1/read",
        json!({ "op": "read", "read": { "Node": { "id": "cmd:ui-ping" } } }),
    )
    .await
    .expect("read ping")
    .json()
    .await
    .expect("ping json");
    assert!(
        ping_v["result"]["Node"]["tags"]
            .as_array()
            .is_some_and(|ts| ts.iter().any(|t| t == "status:queued")),
        "unrelated agent.ping must remain queued: {ping_v}"
    );

    let cfg_txt = fs::read_to_string(&cfg).expect("read config.toml");
    assert!(cfg_txt.contains("gemini") && cfg_txt.contains("enabled = true"), "{cfg_txt}");

    // 3. Yield cleanly when an external lead holds an unexpired lease:actor:lead.
    let far_future = impromptu_core::state::epoch_now_ms() + 60_000;
    let lease_resp = post_json(
        &url1,
        "/stores/default/api/v1/commit",
        json!({
            "client_op_id": "ui-lead-lease",
            "preconditions": [],
            "ops": [
                {
                    "PutNode": {
                        "id": "lease:actor:lead",
                        "tags": ["lease"],
                        "body": { "holder": "agent:lead", "expires_at_ms": far_future }
                    }
                },
                {
                    "PutNode": {
                        "id": "cmd:ui-toggle-yield",
                        "tags": ["agent_command", "status:queued", "op:setup.toggle_plugin"],
                        "body": {
                            "op": "setup.toggle_plugin",
                            "door": "two_way",
                            "params": { "plugin": "claude", "enabled": true }
                        }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:ui-toggle-yield",
                        "dst": "agent:lead",
                        "kind": "assigned_to"
                    }
                }
            ]
        }),
    )
    .await
    .expect("commit lease + cmd");
    assert_eq!(lease_resp.status(), StatusCode::OK);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let yield_v: Value = post_json(
        &url1,
        "/stores/default/api/v1/read",
        json!({ "op": "read", "read": { "Node": { "id": "cmd:ui-toggle-yield" } } }),
    )
    .await
    .expect("read yield cmd")
    .json()
    .await
    .expect("yield json");
    assert!(
        yield_v["result"]["Node"]["tags"]
            .as_array()
            .is_some_and(|ts| ts.iter().any(|t| t == "status:queued")),
        "colocated worker must yield while lease:actor:lead is live: {yield_v}"
    );

    // 4. Restart imp ui and confirm gemini remains enabled in plugin_setup:gemini.
    drop(ui1);
    let (_ui2, url2) = spawn_ui();
    let gem_v: Value = post_json(
        &url2,
        "/stores/default/api/v1/read",
        json!({ "op": "read", "read": { "Node": { "id": "plugin_setup:gemini" } } }),
    )
    .await
    .expect("read gemini after restart")
    .json()
    .await
    .expect("gemini json");
    assert_eq!(gem_v["result"]["Node"]["body"]["enabled"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_lead_rotates_host_seal_key_over_store_http_across_boots() {
    use impromptu_services::secrets::{
        seal_host_envelope, HostSealPublicKey, SecretStore, HOST_SEAL_KEY_NODE_ID,
        HOST_SEAL_KEY_WRITER_PRINCIPAL,
    };
    use impromptu_services::{
        register_services_command_handlers, PluginCommandRuntime, OP_SETUP_SECRET_SET_SEALED,
    };
    use impromptu_core::state::DefaultCommandHandlerRegistry;
    use impromptu_store::{
        Caller, CommandExecutor, CommandExecutorConfig, CommandProcessOutcome, Store,
        StoreCommandLeaseBackend,
    };
    use tokio_util::sync::CancellationToken;

    let tmp = tempfile::tempdir().expect("tempdir");
    let owner_tok = "tok-owner-7515-0123456789abcdef0123456789abcdef";
    let lead_tok = "tok-lead-7515-0123456789abcdef0123456789abcdef";
    let worker_tok = "tok-worker-7515-0123456789abcdef0123456789abcdef";
    let auth_cfg = tmp.path().join("auth.toml");
    fs::write(
        &auth_cfg,
        format!(
            r#"instance_id = "inst_seal_rot_7515"

[[tokens]]
principal = "human:owner"
scope = "owner"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:lead"
scope = "peer"
digest_sha256 = "{}"

[[tokens]]
principal = "agent:worker"
scope = "peer"
digest_sha256 = "{}"
"#,
            hex::encode(digest_bearer_token(owner_tok).unwrap()),
            hex::encode(digest_bearer_token(lead_tok).unwrap()),
            hex::encode(digest_bearer_token(worker_tok).unwrap()),
        ),
    )
    .expect("write auth.toml");

    let builtin_root = tmp.path().join("builtins");
    let opt_dir = builtin_root.join("optprov");
    fs::create_dir_all(&opt_dir).expect("mkdir optprov");
    fs::write(
        opt_dir.join("plugin.toml"),
        r#"
name = "optprov"
version = "0.1.0"
default_enabled = false
description = "Opt-in provider for HTTP seal-key rotation test"

[contracts]
model_provider = 1

[[groups]]
name = "optprov"
scope = "agent"
kind = "capability"
default_enabled = false

[[setup.secrets]]
key = "OPTPROV_API_KEY"
description = "Test API key"
"#,
    )
    .expect("write plugin.toml");

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[plugins.optprov]\nenabled = true\n").expect("write config.toml");
    let seal_db = tmp.path().join("seal_rot.db");
    {
        let st = impromptu::supervise::open_sqlite_store_at(&seal_db, false).await.unwrap();
        st.seed_owner("human:owner").unwrap();
    }
    let server = start_store_http_server(StoreServerCliOpts {
        http: Some("127.0.0.1:0"),
        store_path: Some(&seal_db),
        auth_config: Some(&auth_cfg),
        ..Default::default()
    })
    .await
    .expect("start store_http server");
    let base = server.base_url();
    let client = http_client();
    let post_as = |tok: &str, path: &str, body: Value| {
        client
            .post(format!("{base}{path}"))
            .bearer_auth(tok)
            .json(&body)
            .send()
    };

    let make_rt = |state_name: &str| -> (Arc<PluginCommandRuntime>, Arc<SecretStore>) {
        let ss = Arc::new(SecretStore::vault_only(tmp.path().join(state_name)));
        let mut rt = PluginCommandRuntime::default()
            .with_config_path(Some(cfg_path.clone()))
            .with_secret_store(Arc::clone(&ss));
        rt.builtin_plugin_roots = vec![builtin_root.clone()];
        (Arc::new(rt), ss)
    };

    let lead_backend: Arc<dyn StoreBackend> =
        Arc::new(connect_backend(&base, &[], lead_tok));
    let lead_store = Store::from_backend(Arc::clone(&lead_backend));
    let (rt1, _ss1) = make_rt("state-1");
    let (rt2, ss2) = make_rt("state-2");

    // 1. Boot 1 publishes v1; repeat call on boot 1 is idempotent (no 403, no version bump).
    let (pub1, pub1_again, key1) = {
        let b = Arc::clone(&lead_backend);
        let rt = Arc::clone(&rt1);
        let s = lead_store.clone();
        tokio::task::spawn_blocking(move || {
            let caller = Caller::new(HOST_SEAL_KEY_WRITER_PRINCIPAL);
            let now = b.now_ms();
            let p1 = rt
                .ensure_host_seal_key_published(b.as_ref(), &caller, "boot-1", now)
                .expect("boot-1 publish");
            let p1_again = rt
                .ensure_host_seal_key_published(b.as_ref(), &caller, "boot-1", now + 10)
                .expect("boot-1 repeat publish");
            let node = s
                .node_get(HOST_SEAL_KEY_NODE_ID)
                .expect("lead read boot-1 seal key")
                .expect("seal key present");
            assert_eq!(node.version, 1);
            let pk: HostSealPublicKey = serde_json::from_value(node.body).unwrap();
            (p1, p1_again, pk)
        })
        .await
        .unwrap()
    };
    assert!(pub1, "boot-1 must publish v1");
    assert!(!pub1_again, "boot-1 repeat must be idempotent");

    // 2. Boot 2 (fresh runtime + distinct boot_id) reads & CAS-rotates v1 -> v2 over HTTP.
    let (pub2, key2, store_uid) = {
        let b = Arc::clone(&lead_backend);
        let rt = Arc::clone(&rt2);
        let s = lead_store.clone();
        tokio::task::spawn_blocking(move || {
            let caller = Caller::new(HOST_SEAL_KEY_WRITER_PRINCIPAL);
            let now = b.now_ms();
            let p2 = rt
                .ensure_host_seal_key_published(b.as_ref(), &caller, "boot-2", now)
                .expect("boot-2 rotate over store_http");
            let node = s
                .node_get(HOST_SEAL_KEY_NODE_ID)
                .expect("lead read boot-2 seal key")
                .expect("seal key present");
            assert_eq!(node.version, 2);
            let pk: HostSealPublicKey = serde_json::from_value(node.body).unwrap();
            let uid = s.sync_meta().expect("sync_meta").store_uid;
            (p2, pk, uid)
        })
        .await
        .unwrap()
    };
    assert!(pub2, "boot-2 must rotate to v2");
    assert_ne!(key1.key_id, key2.key_id, "boot-2 must publish a distinct key_id");

    // 3. setup.secret_set_sealed sealed with boot 2's key unseals over HttpStoreBackend.
    let secret_val = "http-rot-secret-7515-xyz";
    let client_op_id = "http-rot-sec-1";
    let now_ms = impromptu_core::state::epoch_now_ms();
    let payload = serde_json::to_vec(&json!({
        "plugin": "optprov",
        "key": "OPTPROV_API_KEY",
        "scope": "plugin",
        "value": secret_val,
        "exp_ms": now_ms + 30_000,
        "nonce": "bm9uY2UtNzUxNS1yb3Qx",
    }))
    .unwrap();
    let env = seal_host_envelope(
        &key2,
        &store_uid,
        client_op_id,
        OP_SETUP_SECRET_SET_SEALED,
        &payload,
    )
    .expect("seal with boot-2 key");
    let commit_sec = post_as(
        owner_tok,
        "/api/v1/commit",
        json!({
            "client_op_id": client_op_id,
            "preconditions": [{ "NodeVersion": { "id": "cmd:http-rot-sec", "expected": 0 } }],
            "ops": [
                {
                    "PutNode": {
                        "id": "cmd:http-rot-sec",
                        "tags": ["agent_command", "status:queued"],
                        "body": {
                            "op": OP_SETUP_SECRET_SET_SEALED,
                            "door": "two_way",
                            "params": env,
                            "client_op_id": client_op_id,
                            "created_at_ms": now_ms
                        }
                    }
                },
                {
                    "PutEdge": {
                        "src": "cmd:http-rot-sec",
                        "dst": HOST_SEAL_KEY_WRITER_PRINCIPAL,
                        "kind": "assigned_to"
                    }
                }
            ]
        }),
    )
    .await
    .expect("commit sealed cmd");
    assert_eq!(commit_sec.status(), StatusCode::OK);

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_services_command_handlers(&mut reg, Arc::clone(&rt2)).expect("register handlers");
    let exec = CommandExecutor::new(
        CommandExecutorConfig::new(
            "default",
            "lead",
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
            Some("lead".into()),
            "boot-2",
        ),
        Arc::new(StoreCommandLeaseBackend::new(
            lead_store.clone(),
            HOST_SEAL_KEY_WRITER_PRINCIPAL,
        )),
        Arc::new(reg),
    );
    let out = exec
        .process_command("cmd:http-rot-sec", &CancellationToken::new())
        .await
        .expect("process sealed cmd");
    assert!(matches!(out, CommandProcessOutcome::Executed { .. }), "{out:?}");
    assert!(
        ss2.list_secrets()
            .expect("list secrets")
            .iter()
            .any(|m| m.key == "OPTPROV_API_KEY"),
        "boot-2 runtime must persist unsealed secret"
    );

    // 4. Non-lead principal (agent:worker) still gets 403 reading or overwriting the seal key.
    let worker_read = post_as(
        worker_tok,
        "/api/v1/read",
        json!({ "op": "read", "read": { "Node": { "id": HOST_SEAL_KEY_NODE_ID } } }),
    )
    .await
    .expect("worker read");
    assert_eq!(worker_read.status(), StatusCode::FORBIDDEN);
    let worker_write = post_as(
        worker_tok,
        "/api/v1/commit",
        json!({
            "client_op_id": "worker-spoof-seal",
            "preconditions": [{ "NodeVersion": { "id": HOST_SEAL_KEY_NODE_ID, "expected": 2 } }],
            "ops": [{
                "PutNode": {
                    "id": HOST_SEAL_KEY_NODE_ID,
                    "tags": ["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                    "body": { "spoof": true }
                }
            }]
        }),
    )
    .await
    .expect("worker write");
    assert_eq!(worker_write.status(), StatusCode::FORBIDDEN);

    // 5. agent:lead is still denied (403) on arbitrary owner_only nodes, even self-owned ones.
    let owner_note = post_as(
        owner_tok,
        "/api/v1/commit",
        json!({
            "client_op_id": "owner-secret-note",
            "preconditions": [],
            "ops": [{
                "PutNode": {
                    "id": "note:owner-only-1",
                    "tags": ["note", "visibility:owner_only"],
                    "body": { "text": "private" }
                }
            }]
        }),
    )
    .await
    .expect("commit owner note");
    assert_eq!(owner_note.status(), StatusCode::OK);
    let lead_note = post_as(
        lead_tok,
        "/api/v1/commit",
        json!({
            "client_op_id": "lead-owner-only-note",
            "preconditions": [],
            "ops": [{
                "PutNode": {
                    "id": "note:lead-owner-only-1",
                    "tags": ["note", "visibility:owner_only"],
                    "body": { "text": "restricted" }
                }
            }]
        }),
    )
    .await
    .expect("commit lead owner_only note");
    assert_eq!(lead_note.status(), StatusCode::OK);
    for nid in ["note:owner-only-1", "note:lead-owner-only-1"] {
        let r = post_as(
            lead_tok,
            "/api/v1/read",
            json!({ "op": "read", "read": { "Node": { "id": nid } } }),
        )
        .await
        .expect("lead read restricted note");
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "agent:lead must not read {nid}");
    }

    // 6. With active policy:rbac enabled, boot 3 still rotates v2 -> v3 while worker stays 403.
    let enable_rbac = post_as(
        owner_tok,
        "/api/v1/commit",
        json!({
            "client_op_id": "enable-rbac-7515",
            "preconditions": [],
            "ops": [{
                "PutNode": {
                    "id": "policy:rbac",
                    "tags": ["kind:policy"],
                    "body": { "enabled": true }
                }
            }]
        }),
    )
    .await
    .expect("enable policy:rbac");
    assert_eq!(enable_rbac.status(), StatusCode::OK);
    let (rt3, _ss3) = make_rt("state-3");
    let key3 = {
        let b = Arc::clone(&lead_backend);
        let s = lead_store.clone();
        tokio::task::spawn_blocking(move || {
            let caller = Caller::new(HOST_SEAL_KEY_WRITER_PRINCIPAL);
            let p3 = rt3
                .ensure_host_seal_key_published(b.as_ref(), &caller, "boot-3", b.now_ms())
                .expect("boot-3 rotate under active policy:rbac");
            assert!(p3);
            let node = s
                .node_get(HOST_SEAL_KEY_NODE_ID)
                .expect("lead read boot-3 seal key")
                .expect("seal key present");
            assert_eq!(node.version, 3);
            serde_json::from_value::<HostSealPublicKey>(node.body).unwrap()
        })
        .await
        .unwrap()
    };
    assert_ne!(key2.key_id, key3.key_id);
    let worker_read_rbac = post_as(
        worker_tok,
        "/api/v1/read",
        json!({ "op": "read", "read": { "Node": { "id": HOST_SEAL_KEY_NODE_ID } } }),
    )
    .await
    .expect("worker read under rbac");
    assert_eq!(worker_read_rbac.status(), StatusCode::FORBIDDEN);

    server.shutdown().await.expect("shutdown store_http");
}

//! Adversarial behavioral tests for Cloud C2 zero-SSH pairing security
//! (`specs/cloud.md` §3, §8 `INV-CLOUD-04..05` / `T-CLOUD-04..05`):
//! - Mode A: `SO_PEERCRED`-verified [`TailscaleServeUnixListener`] + live
//!   `tailscaled` LocalAPI `whois`, zero TCP loopback trust, non-daemon Unix UID
//!   rejection, Funnel `403`, tagged/non-human peer `403 E_TAILSCALE_HUMAN_REQUIRED`,
//!   `TailscaleOwnerLogin` pin `403 E_TAILSCALE_OWNER_MISMATCH`, single-winner
//!   atomic CAS first-owner claim + invited member admission.
//! - Mode B: `256-bit` (`43`-char `base64url`), `15-min` (`900 s`) single-use
//!   cloud bootstrap pairing stored strictly as `SHA-256("imp-cloud-pair-v1:" || raw)`
//!   in `0600` `devices.db`, zero-burn/zero-reflection `GET`/`HEAD /?pair=` with
//!   synchronous `history.replaceState` URL strip, `400 E_TLS_REQUIRED`, concurrent
//!   single-use `POST` burn + `401 E_PAIR_CODE_USED`, strict `900 s` TTL
//!   (`401 E_PAIR_CODE_EXPIRED`), `3/min` per-IP rate limit (`429` + `Retry-After`),
//!   `5`-attempt global irreversible lockout (`423 E_PAIR_LOCKED_OUT`) + redacted
//!   audit, `HttpOnly; Secure; SameSite=Strict` `__Host-` cookies, and
//!   `imp pair {create,regenerate} --cloud-bootstrap` recovery + exit `4`
//!   `E_OWNER_ALREADY_PAIRED`.

#![forbid(unsafe_code)]

use axum::http::{header, StatusCode};
use base64::engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE_NO_PAD};
use base64::Engine as _;
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::{CommitOp, MemoryBackend, StoreBackend, StoreRead, StoreReadResult, StoreServerAuth};
use impromptu_store_http::{
    digest_cloud_bootstrap_token, read_tailscale_owner_pin, AuthConfig, CloudBootstrapInput,
    CloudBootstrapState, CommitRequest, DeviceAuthError, DeviceAuthStore, DeviceScope,
    DeviceSummary, IpCidr, PairStartInput, ProxyAuthConfig, StoreHttpConfig, StoreHttpHandle,
    StoreHttpServer, TailscaleIdentityConfig, TailscaleServeUnixListener, TailscaleUnixPeerCred,
    CLOUD_BOOTSTRAP_IP_RATE_LIMIT_PER_MIN, CLOUD_BOOTSTRAP_PAIR_TTL_SECS,
    CLOUD_BOOTSTRAP_TOKEN_B64_LEN, CLOUD_BOOTSTRAP_TOKEN_BYTES, DEVICES_DB_FILENAME,
    DEVICE_COOKIE_NAME, DOMAIN_CLOUD_PAIR, HOST_DEVICE_COOKIE_NAME, HOST_SESSION_COOKIE_NAME,
    MAX_PAIR_FAILED_ATTEMPTS, SESSION_COOKIE_NAME, TAILSCALE_OWNER_PIN_NODE_ID,
};
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::Barrier;

fn current_uid() -> u32 {
    fs::metadata("/proc/self")
        .map(|m| m.uid())
        .unwrap_or_else(|_| {
            let probe = TempDir::new().expect("uid probe tempdir");
            fs::metadata(probe.path()).expect("uid probe metadata").uid()
        })
}

fn no_proxy_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client")
}

async fn spawn_tcp(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind loopback");
    server.spawn(listener).expect("spawn StoreHttpServer")
}

struct RawHttpResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl RawHttpResp {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON body (status {}): {e}: {:?}", self.status, self.body))
    }

    fn set_cookies(&self) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
            .map(|(_, v)| v.as_str())
            .collect()
    }
}

async fn try_send_raw_unix_http(sock: &Path, raw_req: &str) -> Option<RawHttpResp> {
    let mut stream = UnixStream::connect(sock).await.ok()?;
    if stream.write_all(raw_req.as_bytes()).await.is_err() {
        return None;
    }
    let mut buf = Vec::new();
    if stream.read_to_end(&mut buf).await.is_err() || buf.is_empty() {
        return None;
    }
    let raw = String::from_utf8_lossy(&buf);
    let (head, body) = raw.split_once("\r\n\r\n")?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Some(RawHttpResp {
        status,
        headers,
        body: body.to_string(),
    })
}

async fn send_raw_unix_http(sock: &Path, raw_req: &str) -> RawHttpResp {
    try_send_raw_unix_http(sock, raw_req)
        .await
        .expect("expected HTTP response over TailscaleServeUnixListener")
}

/// Spawns a mock `tailscaled` LocalAPI `/localapi/v0/whois` Unix-socket server
/// mapping source IP strings to JSON response bodies (with optional concurrency
/// barrier so first-owner CAS race tests enter the Store simultaneously).
fn spawn_mock_tailscaled(
    sock: &Path,
    peers: HashMap<String, Value>,
    hits: Arc<AtomicUsize>,
    race_barrier: Option<Arc<Barrier>>,
) -> tokio::task::JoinHandle<()> {
    let _ = fs::remove_file(sock);
    let listener = UnixListener::bind(sock).expect("bind mock tailscaled.sock");
    let peers = Arc::new(peers);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let peers = Arc::clone(&peers);
            let hits = Arc::clone(&hits);
            let barrier = race_barrier.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                hits.fetch_add(1, Ordering::SeqCst);
                let matched = peers
                    .iter()
                    .find(|(ip, _)| {
                        req.contains(&format!("addr={ip} "))
                            || req.contains(&format!("addr={ip}%3A"))
                            || req.contains(&format!("addr={ip}&"))
                    })
                    .map(|(_, body)| body.clone());
                let resp = match matched {
                    Some(payload) => {
                        let body = payload.to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                    None => {
                        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string()
                    }
                };
                if let Some(b) = barrier {
                    let _ = tokio::time::timeout(Duration::from_secs(5), b.wait()).await;
                }
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    })
}

fn find_set_cookie<'a>(cookies: &[&'a str], name: &str) -> Option<&'a str> {
    let prefix = format!("{name}=");
    cookies.iter().copied().find(|c| c.starts_with(&prefix))
}

fn extract_cookie_token(raw_set_cookie: &str, name: &str) -> String {
    let first = raw_set_cookie.split(';').next().expect("cookie pair");
    let prefix = format!("{name}=");
    first
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("expected prefix {prefix} in {raw_set_cookie}"))
        .to_string()
}

fn assert_strict_host_cookie_flags(raw_set_cookie: &str, expected_name: &str, expected_path: &str, expected_max_age: u64) {
    let token = extract_cookie_token(raw_set_cookie, expected_name);
    assert_eq!(
        token.len(),
        CLOUD_BOOTSTRAP_TOKEN_B64_LEN,
        "cookie token must be 256-bit (43-char base64url): {raw_set_cookie}"
    );
    assert!(
        token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    let attrs: Vec<String> = raw_set_cookie
        .split(';')
        .skip(1)
        .map(|s| s.trim().to_string())
        .collect();
    assert!(attrs.iter().any(|a| a.eq_ignore_ascii_case("HttpOnly")), "{raw_set_cookie}");
    assert!(attrs.iter().any(|a| a.eq_ignore_ascii_case("Secure")), "{raw_set_cookie}");
    assert!(
        attrs.iter().any(|a| a.eq_ignore_ascii_case("SameSite=Strict")),
        "{raw_set_cookie}"
    );
    assert!(
        attrs.iter().any(|a| a == &format!("Path={expected_path}")),
        "{raw_set_cookie}"
    );
    assert!(
        attrs.iter().any(|a| a.eq_ignore_ascii_case(&format!("Max-Age={expected_max_age}"))),
        "{raw_set_cookie}"
    );
    assert!(
        !attrs.iter().any(|a| a.to_ascii_lowercase().starts_with("domain=")),
        "RFC 6265bis __Host- cookie must never set Domain=: {raw_set_cookie}"
    );
}

fn flip_first_token_char(token: &str) -> String {
    let mut bytes = token.as_bytes().to_vec();
    bytes[0] = if bytes[0] == b'A' { b'B' } else { b'A' };
    String::from_utf8(bytes).expect("ascii token")
}

fn find_imp_binary_in(dir: &Path, depth: usize) -> Option<PathBuf> {
    if depth == 0 {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file() && p.ends_with("imp/imp") {
            return Some(p);
        }
        if p.is_dir() {
            if let Some(found) = find_imp_binary_in(&p, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn locate_imp_binary() -> Option<PathBuf> {
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_imp_binary_in(Path::new(&srcdir), 10) {
            return Some(found);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            let candidate = dir.join("imp");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// ── T-CLOUD-04 (INV-CLOUD-04): Mode A Tailscale SO_PEERCRED & First-Owner CAS ─

#[tokio::test]
async fn t_cloud_04_rejects_funnel_local_tcp_spoof_and_non_daemon_unix_peer() {
    let dir = TempDir::new().expect("tempdir");
    let ts_sock = dir.path().join("tailscaled.sock");
    let serve_sock = dir.path().join("tailscale-store.sock");
    let nonroot_sock = dir.path().join("tailscale-root-only.sock");
    let auth_dir = dir.path().join("auth");
    let uid = current_uid();
    let other_uid = uid.checked_add(1).unwrap_or(uid - 1);

    // Configuring `tailscale-*` as a TCP reverse-proxy auth header is rejected at parse time.
    let bad_proxy = ProxyAuthConfig {
        enabled: true,
        header: "Tailscale-User-Login".into(),
        ..Default::default()
    };
    assert!(bad_proxy
        .validated(&["127.0.0.1/32".parse::<IpCidr>().unwrap()])
        .is_err());

    let whois_hits = Arc::new(AtomicUsize::new(0));
    let mut peers = HashMap::new();
    peers.insert(
        "100.64.0.1".into(),
        json!({
            "Node": { "ID": 1, "Name": "alice-laptop.tail.ts.net.", "Tags": [] },
            "UserProfile": { "ID": 101, "LoginName": "owner@example.com", "DisplayName": "Owner" }
        }),
    );
    let mock_task = spawn_mock_tailscaled(&ts_sock, peers, Arc::clone(&whois_hits), None);

    let backend = Arc::new(MemoryBackend::new());
    let dev_store = DeviceAuthStore::open(&auth_dir).expect("open DeviceAuthStore");
    let cfg = StoreHttpConfig {
        allow_remote: true,
        // Even with 127.0.0.1/32 trusted for reverse-proxy headers, TCP loopback must
        // NEVER trust or retain Tailscale-User-* identity headers!
        trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
        auth: AuthConfig {
            tailscale: TailscaleIdentityConfig {
                identity_auth: true,
                serve_socket: serve_sock.display().to_string(),
                tailscaled_socket: ts_sock.display().to_string(),
                expected_daemon_uid: Some(uid),
                owner_login: String::new(),
                auto_claim_owner: true,
                allow_users: Vec::new(),
                read_only_users: Vec::new(),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(cfg)
        .device_auth(dev_store.clone())
        .server_auth(StoreServerAuth::with_secret([0x11; 32], None))
        .build()
        .expect("build server");

    let tcp_handle = spawn_tcp(srv.clone()).await;
    let unix_listener = TailscaleServeUnixListener::bind(&serve_sock, uid).expect("bind unix");
    // Socket must be strictly mode 0600 (`INV-CLOUD-04`).
    let sock_mode = fs::metadata(&serve_sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600, "serve_socket must enforce 0600 permissions");
    assert_eq!(fs::metadata(&serve_sock).unwrap().uid(), uid);
    let unix_handle = srv.clone().spawn_tailscale_unix(unix_listener).expect("spawn unix");

    let http = no_proxy_client();
    let base = tcp_handle.base_url();

    // (a) `Tailscale-Funnel-Request: ?1` is unconditionally rejected with 403 over both
    // TCP loopback and the SO_PEERCRED-verified Unix socket.
    for path in ["/", "/readyz", "/.well-known/impromptu", "/api/auth/status"] {
        let r = http
            .get(format!("{base}{path}"))
            .header("Tailscale-Funnel-Request", "?1")
            .header("Tailscale-User-Login", "owner@example.com")
            .header("X-Forwarded-For", "100.64.0.1")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "Funnel must 403 on {path}");
    }
    let funnel_unix = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-Funnel-Request: ?1\r\nTailscale-User-Login: owner@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(funnel_unix.status, 403);
    assert_eq!(whois_hits.load(Ordering::SeqCst), 0);

    // (b1) Forged `Tailscale-User-Login: owner@example.com` over local TCP `127.0.0.1`
    // is stripped and rejected (`401`), performing 0 whois queries and 0 owner claim.
    let tcp_spoof = http
        .get(format!("{base}/api/auth/status"))
        .header("Host", "imp.tail.ts.net")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "100.64.0.1")
        .header("Tailscale-User-Login", "owner@example.com")
        .header("Tailscale-User-Name", "Forged Owner")
        .send()
        .await
        .unwrap();
    assert_eq!(tcp_spoof.status(), StatusCode::UNAUTHORIZED);

    let tcp_commit_spoof = http
        .post(format!("{base}/api/v1/commit"))
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "100.64.0.1")
        .header("Tailscale-User-Login", "owner@example.com")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("pwned".into()),
                tags: vec!["note".into()],
                owner: "human:owner".into(),
                body: json!({}),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(tcp_commit_spoof.status(), StatusCode::UNAUTHORIZED);

    // Even on an authenticated read-only device Bearer call over TCP 127.0.0.1, forged
    // `Tailscale-User-Login` is stripped and never recorded or escalated.
    let ro_dev = dev_store
        .issue_direct_device_tokens(
            "human:reader",
            DeviceScope::ReadOnly,
            Some("Reader"),
            Some("cli"),
            None,
            dev_store.instance_id(),
        )
        .expect("mint ro device");
    let ro_resp = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(&ro_dev.access_token)
        .header("X-Forwarded-For", "100.64.0.1")
        .header("Tailscale-User-Login", "owner@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(ro_resp.status(), StatusCode::OK);
    let ro_json: Value = ro_resp.json().await.unwrap();
    assert_eq!(ro_json["scope"], "read_only");
    let listed: Vec<DeviceSummary> = dev_store.list_devices(None).unwrap();
    assert_eq!(listed[0].tailscale_login, None, "forged TCP Tailscale-User-Login must be stripped");

    assert_eq!(whois_hits.load(Ordering::SeqCst), 0);
    assert_eq!(read_tailscale_owner_pin(backend.as_ref()).unwrap(), None);
    assert!(!store_members_is_populated(backend.as_ref()).unwrap());

    // (b2) Non-daemon Unix peer (peer UID != expected_daemon_uid) is rejected both at
    // `TailscaleServeUnixListener::accept` (`SO_PEERCRED`) and in middleware defense-in-depth.
    let root_only_cfg = StoreHttpConfig {
        auth: AuthConfig {
            tailscale: TailscaleIdentityConfig {
                identity_auth: true,
                serve_socket: nonroot_sock.display().to_string(),
                tailscaled_socket: ts_sock.display().to_string(),
                expected_daemon_uid: Some(other_uid),
                owner_login: String::new(),
                auto_claim_owner: true,
                allow_users: Vec::new(),
                read_only_users: Vec::new(),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let root_only_srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(root_only_cfg)
        .server_auth(StoreServerAuth::with_secret([0x12; 32], None))
        .build()
        .expect("build root-only server");
    let root_only_listener =
        TailscaleServeUnixListener::bind(&nonroot_sock, other_uid).expect("bind root-only sock");
    assert_eq!(
        fs::metadata(&nonroot_sock).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let root_only_handle = root_only_srv
        .clone()
        .spawn_tailscale_unix(root_only_listener)
        .expect("spawn root-only unix");

    let spoof_unix = try_send_raw_unix_http(
        &nonroot_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: owner@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert!(
        spoof_unix.is_none(),
        "SO_PEERCRED mismatch must drop Unix connection before HTTP processing"
    );

    // Middleware defense-in-depth: serve the same `expected_daemon_uid = other_uid` router
    // on a raw UnixListener attaching the real caller's `SO_PEERCRED` (`uid != other_uid`)
    // without accept-time dropping -> `trusted_proxy_middleware` rejects with HTTP 403!
    let mw_sock = dir.path().join("tailscale-mw-defense.sock");
    let mw_task = spawn_raw_peercred_unix_router(root_only_srv.router(), &mw_sock);
    let mw_resp = send_raw_unix_http(
        &mw_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: owner@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(mw_resp.status, 403, "body={}", mw_resp.body);
    assert_eq!(mw_resp.json()["code"], "E_PERMISSION_DENIED");
    mw_task.abort();

    assert_eq!(whois_hits.load(Ordering::SeqCst), 0);
    assert_eq!(read_tailscale_owner_pin(backend.as_ref()).unwrap(), None);
    assert!(!store_members_is_populated(backend.as_ref()).unwrap());

    // Missing / multi-IP X-Forwarded-For and mismatched Tailscale-User-Login fail closed.
    let missing_xff = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nTailscale-User-Login: owner@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(missing_xff.status, 401);
    let multi_xff = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-For: 100.64.0.1, 100.64.0.9\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(multi_xff.status, 401);
    let mismatch_hdr = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: other@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(mismatch_hdr.status, 403);
    assert_eq!(read_tailscale_owner_pin(backend.as_ref()).unwrap(), None);
    assert!(!store_members_is_populated(backend.as_ref()).unwrap());

    root_only_handle.shutdown().await.unwrap();
    unix_handle.shutdown().await.unwrap();
    tcp_handle.shutdown().await.unwrap();
    mock_task.abort();
}

struct RawPeerCredUnixListener(UnixListener);

impl axum::serve::Listener for RawPeerCredUnixListener {
    type Io = UnixStream;
    type Addr = TailscaleUnixPeerCred;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (stream, _) = self.0.accept().await.expect("accept raw unix");
        let cred = stream.peer_cred().expect("SO_PEERCRED");
        (
            stream,
            TailscaleUnixPeerCred {
                uid: cred.uid(),
                gid: cred.gid(),
                pid: cred.pid(),
            },
        )
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(TailscaleUnixPeerCred {
            uid: 0,
            gid: 0,
            pid: None,
        })
    }
}

fn spawn_raw_peercred_unix_router(
    router: axum::Router,
    sock: &Path,
) -> tokio::task::JoinHandle<()> {
    let listener = RawPeerCredUnixListener(UnixListener::bind(sock).expect("bind mw sock"));
    let svc = router.layer(axum::middleware::from_fn(
        |mut req: axum::extract::Request, next: axum::middleware::Next| async move {
            let cred = TailscaleUnixPeerCred {
                uid: current_uid(),
                gid: 0,
                pid: None,
            };
            req.extensions_mut().insert(axum::extract::ConnectInfo(cred));
            next.run(req).await
        },
    ));
    tokio::spawn(async move {
        let _ = axum::serve(listener, svc).await;
    })
}

#[tokio::test]
async fn t_cloud_04_rejects_tagged_and_non_human_peers() {
    let dir = TempDir::new().expect("tempdir");
    let ts_sock = dir.path().join("tailscaled.sock");
    let serve_sock = dir.path().join("tailscale-store.sock");
    let uid = current_uid();

    // Config validation rejects non-human `owner_login` pins at parse time.
    for bad_owner in ["tagged-devices", "tag:ci", "tagged-devices@tail.ts.net"] {
        let bad = TailscaleIdentityConfig {
            identity_auth: true,
            serve_socket: serve_sock.display().to_string(),
            tailscaled_socket: ts_sock.display().to_string(),
            owner_login: bad_owner.into(),
            ..Default::default()
        };
        assert!(bad.validated().is_err(), "expected {bad_owner} to fail validation");
    }

    let mut peers = HashMap::new();
    // 1. Tagged node with UserProfile still attached.
    peers.insert(
        "100.64.1.1".into(),
        json!({
            "Node": { "ID": 1, "Tags": ["tag:ci-runner"] },
            "UserProfile": { "ID": 10, "LoginName": "alice@example.com" }
        }),
    );
    // 2. Tagged node with canonical `tagged-devices` synthetic UserProfile.
    peers.insert(
        "100.64.1.2".into(),
        json!({
            "Node": { "ID": 2, "Tags": [] },
            "UserProfile": { "ID": 20, "LoginName": "tagged-devices", "DisplayName": "Tagged Devices" }
        }),
    );
    // 3. Peer with missing UserProfile.
    peers.insert(
        "100.64.1.3".into(),
        json!({
            "Node": { "ID": 3, "Tags": [] }
        }),
    );
    // 4. Peer with empty LoginName.
    peers.insert(
        "100.64.1.4".into(),
        json!({
            "Node": { "ID": 4, "Tags": [] },
            "UserProfile": { "ID": 40, "LoginName": "   " }
        }),
    );
    let hits = Arc::new(AtomicUsize::new(0));
    let mock_task = spawn_mock_tailscaled(&ts_sock, peers, hits, None);

    let backend = Arc::new(MemoryBackend::new());
    let cfg = StoreHttpConfig {
        auth: AuthConfig {
            tailscale: TailscaleIdentityConfig {
                identity_auth: true,
                serve_socket: serve_sock.display().to_string(),
                tailscaled_socket: ts_sock.display().to_string(),
                expected_daemon_uid: Some(uid),
                owner_login: String::new(),
                auto_claim_owner: true,
                allow_users: Vec::new(),
                read_only_users: Vec::new(),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([0x21; 32], None))
        .build()
        .unwrap();
    let listener = TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap();
    let handle = srv.spawn_tailscale_unix(listener).unwrap();

    for ip in ["100.64.1.1", "100.64.1.2", "100.64.1.3", "100.64.1.4"] {
        let resp = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(resp.status, 403, "ip={ip} body={}", resp.body);
        assert_eq!(
            resp.json()["code"],
            "E_TAILSCALE_HUMAN_REQUIRED",
            "ip={ip} body={}",
            resp.body
        );
    }
    assert_eq!(read_tailscale_owner_pin(backend.as_ref()).unwrap(), None);
    assert!(!store_members_is_populated(backend.as_ref()).unwrap());

    handle.shutdown().await.unwrap();
    mock_task.abort();
}

#[tokio::test]
async fn t_cloud_04_owner_login_pin_enforces_exact_case_insensitive_match() {
    let dir = TempDir::new().expect("tempdir");
    let ts_sock = dir.path().join("tailscaled.sock");
    let serve_sock = dir.path().join("tailscale-store.sock");
    let auth_dir = dir.path().join("auth");
    let uid = current_uid();

    let mut peers = HashMap::new();
    peers.insert(
        "100.64.2.1".into(),
        json!({
            "Node": { "ID": 1, "Tags": [] },
            "UserProfile": { "ID": 11, "LoginName": "Alice@Example.COM", "DisplayName": "Alice" }
        }),
    );
    peers.insert(
        "100.64.2.2".into(),
        json!({
            "Node": { "ID": 2, "Tags": [] },
            "UserProfile": { "ID": 22, "LoginName": "bob@example.com", "DisplayName": "Bob" }
        }),
    );
    // Same local handle `alice`, different domain -> must NOT match `alice@example.com`!
    peers.insert(
        "100.64.2.3".into(),
        json!({
            "Node": { "ID": 3, "Tags": [] },
            "UserProfile": { "ID": 33, "LoginName": "alice@other.example", "DisplayName": "Other Alice" }
        }),
    );
    let mock_task =
        spawn_mock_tailscaled(&ts_sock, peers, Arc::new(AtomicUsize::new(0)), None);

    let backend = Arc::new(MemoryBackend::new());
    let dev_store = DeviceAuthStore::open(&auth_dir).unwrap();
    let cfg = StoreHttpConfig {
        allow_remote: true,
        auth: AuthConfig {
            tailscale: TailscaleIdentityConfig {
                identity_auth: true,
                serve_socket: serve_sock.display().to_string(),
                tailscaled_socket: ts_sock.display().to_string(),
                expected_daemon_uid: Some(uid),
                owner_login: "alice@example.com".into(),
                auto_claim_owner: false,
                allow_users: Vec::new(),
                read_only_users: Vec::new(),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(cfg)
        .device_auth(dev_store.clone())
        .server_auth(StoreServerAuth::with_secret([0x31; 32], None))
        .build()
        .unwrap();
    let handle = srv
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
        .unwrap();

    // (d) `bob@example.com` and `alice@other.example` rejected with 403 E_TAILSCALE_OWNER_MISMATCH.
    for ip in ["100.64.2.2", "100.64.2.3"] {
        let denied = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(denied.status, 403, "ip={ip} body={}", denied.body);
        assert_eq!(denied.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
        assert!(denied.set_cookies().is_empty());
    }
    assert_eq!(read_tailscale_owner_pin(backend.as_ref()).unwrap(), None);

    // Pinned `Alice@Example.COM` matches case-insensitively, persists pin + owner row,
    // and mints `__Host-imp_ui_session` + `__Host-imp_ui_device` strict cookies.
    let ok = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.2.1\r\nTailscale-User-Login: ALICE@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(ok.status, 200, "body={}", ok.body);
    let body = ok.json();
    assert_eq!(body["authenticated"], true);
    assert_eq!(body["principal"], "human:alice");
    assert_eq!(body["scope"], "owner");
    assert_eq!(body["read_only"], false);

    let cookies = ok.set_cookies();
    let sess_hdr = find_set_cookie(&cookies, HOST_SESSION_COOKIE_NAME).expect("__Host- session");
    let dev_hdr = find_set_cookie(&cookies, HOST_DEVICE_COOKIE_NAME).expect("__Host- device");
    assert_strict_host_cookie_flags(sess_hdr, HOST_SESSION_COOKIE_NAME, "/", 900);
    assert_strict_host_cookie_flags(dev_hdr, HOST_DEVICE_COOKIE_NAME, "/", 2_592_000);

    let pin = read_tailscale_owner_pin(backend.as_ref())
        .unwrap()
        .expect("persisted TailscaleOwnerPin");
    assert_eq!(pin.owner_login, "alice@example.com");
    assert_eq!(pin.principal, "human:alice");

    // Subsequent requests from `bob@example.com` and cross-domain `alice@other.example` stay 403.
    for ip in ["100.64.2.2", "100.64.2.3"] {
        let denied = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(denied.status, 403);
        assert_eq!(denied.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    }

    handle.shutdown().await.unwrap();
    mock_task.abort();

    // Also verify a reserved local part (`owner@example.com`) claims cleanly without failing.
    let ts_sock2 = dir.path().join("tailscaled2.sock");
    let serve_sock2 = dir.path().join("tailscale-store2.sock");
    let mut peers2 = HashMap::new();
    peers2.insert(
        "100.64.2.9".into(),
        json!({
            "Node": { "ID": 9, "Tags": [] },
            "UserProfile": { "ID": 99, "LoginName": "owner@example.com" }
        }),
    );
    let mock2 = spawn_mock_tailscaled(&ts_sock2, peers2, Arc::new(AtomicUsize::new(0)), None);
    let backend2 = Arc::new(MemoryBackend::new());
    let srv2 = StoreHttpServer::builder(Arc::clone(&backend2) as Arc<dyn StoreBackend>)
        .config(StoreHttpConfig {
            auth: AuthConfig {
                tailscale: TailscaleIdentityConfig {
                    identity_auth: true,
                    serve_socket: serve_sock2.display().to_string(),
                    tailscaled_socket: ts_sock2.display().to_string(),
                    expected_daemon_uid: Some(uid),
                    owner_login: "owner@example.com".into(),
                    auto_claim_owner: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        })
        .server_auth(StoreServerAuth::with_secret([0x32; 32], None))
        .build()
        .unwrap();
    let h2 = srv2
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock2, uid).unwrap())
        .unwrap();
    let res2 = send_raw_unix_http(
        &serve_sock2,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.2.9\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(res2.status, 200, "body={}", res2.body);
    assert_eq!(res2.json()["scope"], "owner");
    assert_eq!(
        read_tailscale_owner_pin(backend2.as_ref())
            .unwrap()
            .unwrap()
            .owner_login,
        "owner@example.com"
    );
    h2.shutdown().await.unwrap();
    mock2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t_cloud_04_concurrent_first_owner_cas_race_yields_single_winner() {
    let dir = TempDir::new().expect("tempdir");
    let ts_sock = dir.path().join("tailscaled.sock");
    let serve_sock = dir.path().join("tailscale-store.sock");
    let auth_dir = dir.path().join("auth");
    let uid = current_uid();

    let mut peers = HashMap::new();
    peers.insert(
        "100.64.3.1".into(),
        json!({
            "Node": { "ID": 1, "Tags": [] },
            "UserProfile": { "ID": 11, "LoginName": "alice@example.com", "DisplayName": "Alice" }
        }),
    );
    peers.insert(
        "100.64.3.2".into(),
        json!({
            "Node": { "ID": 2, "Tags": [] },
            "UserProfile": { "ID": 22, "LoginName": "mallory@example.com", "DisplayName": "Mallory" }
        }),
    );
    peers.insert(
        "100.64.3.3".into(),
        json!({
            "Node": { "ID": 3, "Tags": [] },
            "UserProfile": { "ID": 33, "LoginName": "carol@example.com", "DisplayName": "Carol" }
        }),
    );
    peers.insert(
        "100.64.3.4".into(),
        json!({
            "Node": { "ID": 4, "Tags": [] },
            "UserProfile": { "ID": 44, "LoginName": "carol@evil.example", "DisplayName": "Evil Carol" }
        }),
    );
    peers.insert(
        "100.64.3.5".into(),
        json!({
            "Node": { "ID": 5, "Tags": [] },
            "UserProfile": { "ID": 55, "LoginName": "dave@example.com", "DisplayName": "Dave" }
        }),
    );
    peers.insert(
        "100.64.3.6".into(),
        json!({
            "Node": { "ID": 6, "Tags": [] },
            "UserProfile": { "ID": 66, "LoginName": "dave@evil.example", "DisplayName": "Evil Dave" }
        }),
    );
    let barrier = Arc::new(Barrier::new(2));
    let mock_task = spawn_mock_tailscaled(
        &ts_sock,
        peers.clone(),
        Arc::new(AtomicUsize::new(0)),
        Some(Arc::clone(&barrier)),
    );

    let backend = Arc::new(MemoryBackend::new());
    // Pre-claim agent:* cannot squat `store:tailscale_owner_pin` via non-HTTP Store::from_backend.
    {
        let direct = impromptu_store::Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
        let squat_err = direct
            .commit_as(
                &impromptu_store::Caller::new("agent:lead"),
                &[],
                &[CommitOp::PutNode {
                    id: Some(TAILSCALE_OWNER_PIN_NODE_ID.into()),
                    tags: vec!["system".into(), "auth:tailscale_owner_pin".into()],
                    owner: impromptu_store::OMITTED_ACTOR.into(),
                    body: json!({
                        "owner_login": "attacker@example.com",
                        "principal": "human:attacker",
                        "claimed_at_ms": 1,
                    }),
                }],
            )
            .expect_err("pre-claim agent must not squat tailscale owner pin");
        assert!(
            matches!(squat_err, impromptu_store::CommitError::PermissionDenied(_)),
            "unexpected squat error: {squat_err:?}"
        );
        assert_eq!(read_tailscale_owner_pin(backend.as_ref()).unwrap(), None);
    }
    let dev_store = DeviceAuthStore::open(&auth_dir).unwrap();
    let make_cfg = |sock: &Path, ts: &Path| StoreHttpConfig {
        allow_remote: true,
        auth: AuthConfig {
            tailscale: TailscaleIdentityConfig {
                identity_auth: true,
                serve_socket: sock.display().to_string(),
                tailscaled_socket: ts.display().to_string(),
                expected_daemon_uid: Some(uid),
                owner_login: String::new(),
                auto_claim_owner: true,
                allow_users: Vec::new(),
                read_only_users: Vec::new(),
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(make_cfg(&serve_sock, &ts_sock))
        .device_auth(dev_store.clone())
        .server_auth(StoreServerAuth::with_secret([0x41; 32], None))
        .build()
        .unwrap();
    let handle = srv
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
        .unwrap();

    // (e) Race `alice@example.com` and `mallory@example.com` concurrently with empty pin.
    let sock_a = serve_sock.clone();
    let sock_m = serve_sock.clone();
    let (res_a, res_m) = tokio::join!(
        async move {
            send_raw_unix_http(
                &sock_a,
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n",
            )
            .await
        },
        async move {
            send_raw_unix_http(
                &sock_m,
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.2\r\nTailscale-User-Login: mallory@example.com\r\nConnection: close\r\n\r\n",
            )
            .await
        }
    );

    let (winner, loser, winner_ip, loser_ip, winner_login, winner_principal) =
        match (res_a.status, res_m.status) {
            (200, 403) => (
                res_a,
                res_m,
                "100.64.3.1",
                "100.64.3.2",
                "alice@example.com",
                "human:alice",
            ),
            (403, 200) => (
                res_m,
                res_a,
                "100.64.3.2",
                "100.64.3.1",
                "mallory@example.com",
                "human:mallory",
            ),
            other => panic!(
                "expected strictly one 200 and one 403, got {other:?} (a={}, m={})",
                res_a.body, res_m.body
            ),
        };

    let wj = winner.json();
    assert_eq!(wj["principal"], winner_principal);
    assert_eq!(wj["scope"], "owner");
    assert_eq!(loser.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    assert!(loser.set_cookies().is_empty());

    // Winner received paired __Host- owner session & device cookies; strictly 1 device exists.
    let w_cookies = winner.set_cookies();
    let w_sess = find_set_cookie(&w_cookies, HOST_SESSION_COOKIE_NAME).expect("winner session");
    let w_dev = find_set_cookie(&w_cookies, HOST_DEVICE_COOKIE_NAME).expect("winner device");
    assert_strict_host_cookie_flags(w_sess, HOST_SESSION_COOKIE_NAME, "/", 900);
    assert_strict_host_cookie_flags(w_dev, HOST_DEVICE_COOKIE_NAME, "/", 2_592_000);
    let sess_tok = extract_cookie_token(w_sess, HOST_SESSION_COOKIE_NAME);
    assert_eq!(dev_store.list_devices(None).unwrap().len(), 1);

    // Pin node has version == 1 (never overwritten) and matches the single CAS winner.
    let pin = read_tailscale_owner_pin(backend.as_ref()).unwrap().unwrap();
    assert_eq!(pin.owner_login, winner_login);
    assert_eq!(pin.principal, winner_principal);
    match backend
        .read(StoreRead::Node {
            id: TAILSCALE_OWNER_PIN_NODE_ID.into(),
        })
        .unwrap()
    {
        StoreReadResult::Node(Some(n)) => assert_eq!(n.version, 1),
        other => panic!("unexpected pin node: {other:?}"),
    }

    // Swap mock tailscaled to non-barrier mode for sequential post-race verification.
    mock_task.abort();
    let _ = mock_task.await;
    let mock_task =
        spawn_mock_tailscaled(&ts_sock, peers.clone(), Arc::new(AtomicUsize::new(0)), None);

    // Winner's `__Host-imp_ui_session` cookie authenticates directly as Owner.
    let cookie_check = send_raw_unix_http(
        &serve_sock,
        &format!(
            "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nCookie: {HOST_SESSION_COOKIE_NAME}={sess_tok}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(cookie_check.status, 200, "body={}", cookie_check.body);
    assert_eq!(cookie_check.json()["principal"], winner_principal);
    assert_eq!(cookie_check.json()["scope"], "owner");
    assert_eq!(cookie_check.json()["transport"], "cookie");

    // Client commit attempting to tamper with `store:tailscale_owner_pin` is rejected 403.
    let tamper_body = json!({
        "ops": [{
            "PutNode": {
                "id": TAILSCALE_OWNER_PIN_NODE_ID,
                "tags": ["system"],
                "owner": winner_principal,
                "body": { "owner_login": "attacker@example.com", "principal": winner_principal }
            }
        }]
    })
    .to_string();
    let tamper = send_raw_unix_http(
        &serve_sock,
        &format!(
            "POST /api/v1/commit HTTP/1.1\r\nHost: imp.tail.ts.net\r\nOrigin: https://imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{tamper_body}",
            tamper_body.len()
        ),
    )
    .await;
    assert_eq!(tamper.status, 403, "pin node must be immutable via /api/v1/commit");
    assert_eq!(
        tamper.json()["error"],
        "store:tailscale_owner_pin is immutable via client commit",
        "tamper body={}",
        tamper.body
    );
    for tag_op in [
        json!({ "AddTags": { "id": TAILSCALE_OWNER_PIN_NODE_ID, "tags": ["note"], "actor": winner_principal } }),
        json!({ "RemoveTags": { "id": TAILSCALE_OWNER_PIN_NODE_ID, "tags": ["auth:tailscale_owner_pin"], "actor": winner_principal } }),
    ] {
        let tag_body = json!({ "ops": [tag_op] }).to_string();
        let tag_tamper = send_raw_unix_http(
            &serve_sock,
            &format!(
                "POST /api/v1/commit HTTP/1.1\r\nHost: imp.tail.ts.net\r\nOrigin: https://imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{tag_body}",
                tag_body.len()
            ),
        )
        .await;
        assert_eq!(
            tag_tamper.status, 403,
            "AddTags/RemoveTags on pin node must 403: {}",
            tag_tamper.body
        );
        assert_eq!(
            tag_tamper.json()["error"],
            "store:tailscale_owner_pin is immutable via client commit",
            "tag_tamper body={}",
            tag_tamper.body
        );
    }
    for (reserved_id, expected_err) in [
        ("store:custom", "permission denied"),
        (
            "STORE:TAILSCALE_OWNER_PIN",
            "store:tailscale_owner_pin is immutable via client commit",
        ),
    ] {
        let body = json!({
            "ops": [{
                "PutNode": {
                    "id": reserved_id,
                    "tags": ["system"],
                    "owner": winner_principal,
                    "body": { "owner_login": "attacker@example.com" }
                }
            }]
        })
        .to_string();
        let resp = send_raw_unix_http(
            &serve_sock,
            &format!(
                "POST /api/v1/commit HTTP/1.1\r\nHost: imp.tail.ts.net\r\nOrigin: https://imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
        .await;
        assert_eq!(resp.status, 403, "{reserved_id} must 403 via /api/v1/commit: {}", resp.body);
        assert_eq!(
            resp.json()["error"],
            expected_err,
            "{reserved_id} must fail on reserved-node policy, not CSRF: {}",
            resp.body
        );
    }

    // Winner stays Owner after server restart; loser & uninvited carol get 403; invited carol
    // gets Peer (never Owner) while cross-domain `carol@evil.example` stays 403.
    handle.shutdown().await.unwrap();
    let srv_restarted = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(make_cfg(&serve_sock, &ts_sock))
        .device_auth(dev_store)
        .server_auth(StoreServerAuth::with_secret([0x41; 32], None))
        .build()
        .unwrap();
    let handle2 = srv_restarted
        .clone()
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
        .unwrap();

    let winner_again = send_raw_unix_http(
        &serve_sock,
        &format!(
            "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(winner_again.status, 200);
    assert_eq!(winner_again.json()["scope"], "owner");
    assert!(
        winner_again.set_cookies().is_empty(),
        "subsequent requests must not mint duplicate devices"
    );

    for uninvited_ip in [loser_ip, "100.64.3.3"] {
        let denied = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {uninvited_ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(denied.status, 403);
        assert_eq!(denied.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    }

    // Winner invites `human:carol` as `member`; Carol redeems and authenticates as `peer`.
    let inv_req = json!({ "role": "member", "bound_principal": "human:carol" }).to_string();
    let inv_resp = send_raw_unix_http(
        &serve_sock,
        &format!(
            "POST /api/v1/invites HTTP/1.1\r\nHost: imp.tail.ts.net\r\nOrigin: https://imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{inv_req}",
            inv_req.len()
        ),
    )
    .await;
    assert_eq!(inv_resp.status, 200, "invite create failed: {}", inv_resp.body);
    let invite_token = inv_resp.json()["invite_token"].as_str().unwrap().to_string();

    let redeem_req =
        json!({ "invite_token": invite_token, "principal": "human:carol" }).to_string();
    let redeem_resp = send_raw_unix_http(
        &serve_sock,
        &format!(
            "POST /api/v1/invites/redeem HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.3\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{redeem_req}",
            redeem_req.len()
        ),
    )
    .await;
    assert_eq!(redeem_resp.status, 200, "invite redeem failed: {}", redeem_resp.body);

    // R1 P1 regression (a): cross-domain `carol@evil.example` probing *BEFORE*
    // `carol@example.com`'s first post-redeem request is denied (`403 E_TAILSCALE_OWNER_MISMATCH`)
    // because `external_iss = "tailscale"` + `external_sub = "carol@example.com"` was pinned
    // atomically at redemption time (zero TOFU window).
    let evil_before = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.4\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(evil_before.status, 403, "body={}", evil_before.body);
    assert_eq!(evil_before.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");

    let carol_ok = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.3\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(carol_ok.status, 200, "carol body={}", carol_ok.body);
    assert_eq!(carol_ok.json()["principal"], "human:carol");
    assert_eq!(carol_ok.json()["scope"], "peer");

    // Non-HTTP `Store::from_backend` commits by agent:*, Member, Owner, and ScopeToken cannot
    // rewrite, patch, delete, or retag `TAILSCALE_OWNER_PIN_NODE_ID`.
    {
        use impromptu_store::{Caller, CommitError, Store, DEFAULT_SCOPE_ID, OMITTED_ACTOR};
        let direct = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
        let pin_ops = [
            CommitOp::PutNode {
                id: Some(TAILSCALE_OWNER_PIN_NODE_ID.into()),
                tags: vec!["system".into(), "auth:tailscale_owner_pin".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({
                    "owner_login": "carol@evil.example",
                    "principal": winner_principal,
                    "claimed_at_ms": 2,
                }),
            },
            CommitOp::PutNode {
                id: Some(TAILSCALE_OWNER_PIN_NODE_ID.into()),
                tags: vec!["system".into(), "auth:tailscale_owner_pin".into()],
                owner: winner_principal.into(),
                body: json!({
                    "owner_login": "carol@evil.example",
                    "principal": winner_principal,
                    "claimed_at_ms": 2,
                }),
            },
            CommitOp::PatchNode {
                id: TAILSCALE_OWNER_PIN_NODE_ID.into(),
                patch: json!({ "owner_login": "carol@evil.example" }),
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::DeleteNode {
                id: TAILSCALE_OWNER_PIN_NODE_ID.into(),
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::AddTags {
                id: TAILSCALE_OWNER_PIN_NODE_ID.into(),
                tags: vec!["note".into()],
                actor: OMITTED_ACTOR.into(),
            },
            CommitOp::RemoveTags {
                id: TAILSCALE_OWNER_PIN_NODE_ID.into(),
                tags: vec!["auth:tailscale_owner_pin".into()],
                actor: OMITTED_ACTOR.into(),
            },
        ];
        for who in ["agent:lead", "human:carol", winner_principal] {
            let caller = Caller::new(who);
            for op in &pin_ops {
                let err = direct
                    .commit_as(&caller, &[], std::slice::from_ref(op))
                    .expect_err(&format!("{who} must not mutate pin via {op:?}"));
                assert!(
                    matches!(err, CommitError::PermissionDenied(_)),
                    "{who} {op:?}: {err:?}"
                );
            }
        }
        let sec = [0x41u8; 32];
        let winner_caller = Caller::new(winner_principal);
        direct
            .create_scope(&winner_caller, DEFAULT_SCOPE_ID, winner_principal)
            .unwrap();
        let default_scopes = std::collections::BTreeSet::from([DEFAULT_SCOPE_ID.to_string()]);
        let tok = direct
            .mint_scope_token(
                &sec,
                winner_principal,
                default_scopes.clone(),
                default_scopes,
                direct.now_ms() + 60_000,
            )
            .unwrap();
        let scoped = direct.with_signed_scope_token(&sec, tok.as_str()).unwrap();
        for op in &pin_ops {
            let err = scoped
                .commit_as(&winner_caller, &[], std::slice::from_ref(op))
                .expect_err(&format!("ScopeToken must not mutate pin via {op:?}"));
            assert_eq!(
                err,
                CommitError::PermissionDenied(
                    impromptu_store::policy::OPAQUE_PERMISSION_DENIED.to_string()
                ),
                "ScopeToken {op:?}"
            );
        }
        let unchanged = read_tailscale_owner_pin(backend.as_ref()).unwrap().unwrap();
        assert_eq!(unchanged.owner_login, winner_login);
        assert_eq!(unchanged.principal, winner_principal);
    }

    // Cross-domain `carol@evil.example` and uninvited loser remain denied (403).
    for denied_ip in ["100.64.3.4", loser_ip] {
        let r = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {denied_ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(r.status, 403);
        assert_eq!(r.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    }

    // R1 P1 regression (b): non-Tailscale (TCP) invite redemption for `human:dave` leaves
    // `(external_iss, external_sub) = (NULL, NULL)`; neither `dave@example.com` nor
    // `dave@evil.example` can TOFU-hijack `human:dave` over Tailscale Serve (nor can
    // `carol@evil.example` redeem Dave's invite as `human:dave` over Tailscale Serve).
    let dave_inv_req = json!({ "role": "member", "bound_principal": "human:dave" }).to_string();
    let dave_inv_resp = send_raw_unix_http(
        &serve_sock,
        &format!(
            "POST /api/v1/invites HTTP/1.1\r\nHost: imp.tail.ts.net\r\nOrigin: https://imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{dave_inv_req}",
            dave_inv_req.len()
        ),
    )
    .await;
    assert_eq!(dave_inv_resp.status, 200, "body={}", dave_inv_resp.body);
    let dave_invite_token = dave_inv_resp.json()["invite_token"]
        .as_str()
        .unwrap()
        .to_string();

    let hijack_redeem =
        json!({ "invite_token": dave_invite_token, "principal": "human:dave" }).to_string();
    let hijack_resp = send_raw_unix_http(
        &serve_sock,
        &format!(
            "POST /api/v1/invites/redeem HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.4\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{hijack_redeem}",
            hijack_redeem.len()
        ),
    )
    .await;
    assert_eq!(hijack_resp.status, 403, "body={}", hijack_resp.body);

    let tcp_h = spawn_tcp(srv_restarted.clone()).await;
    let tcp_redeem = no_proxy_client()
        .post(format!("{}/api/v1/invites/redeem", tcp_h.base_url()))
        .json(&json!({ "invite_token": dave_invite_token, "principal": "human:dave" }))
        .send()
        .await
        .unwrap();
    assert_eq!(tcp_redeem.status(), StatusCode::OK);

    for unbound_ip in ["100.64.3.5", "100.64.3.6"] {
        let r = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {unbound_ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(
            r.status, 403,
            "unbound TCP-redeemed member must not TOFU-admit {unbound_ip}: {}",
            r.body
        );
        assert_eq!(r.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    }

    // R1 P2.1 regression: both a non-active `store_members` row (`suspended`) and a
    // `revoked`-tagged actor node make `verify_against_pin` fail closed with 403.
    let mut suspend_fields = std::collections::BTreeMap::new();
    suspend_fields.insert(
        "status".to_string(),
        impromptu_store::SqlVal::Text("suspended".into()),
    );
    backend
        .commit(
            &[],
            &[CommitOp::TablePatch {
                table: "store_members".into(),
                pk: impromptu_store::SqlVal::Text(winner_principal.into()),
                fields: suspend_fields,
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap();
    let suspended_owner = send_raw_unix_http(
        &serve_sock,
        &format!(
            "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(suspended_owner.status, 403, "body={}", suspended_owner.body);

    let mut reactivate_fields = std::collections::BTreeMap::new();
    reactivate_fields.insert(
        "status".to_string(),
        impromptu_store::SqlVal::Text("active".into()),
    );
    backend
        .commit(
            &[],
            &[
                CommitOp::TablePatch {
                    table: "store_members".into(),
                    pk: impromptu_store::SqlVal::Text(winner_principal.into()),
                    fields: reactivate_fields,
                    actor: "store".into(),
                    silent: false,
                },
                CommitOp::AddTags {
                    id: winner_principal.into(),
                    tags: vec!["role:revoked".into()],
                    actor: "store".into(),
                },
            ],
        )
        .unwrap();
    let revoked_owner = send_raw_unix_http(
        &serve_sock,
        &format!(
            "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {winner_ip}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(revoked_owner.status, 403, "body={}", revoked_owner.body);

    tcp_h.shutdown().await.unwrap();
    handle2.shutdown().await.unwrap();
    mock_task.abort();

    // 6-way concurrent distinct-user CAS storm -> strictly 1 winner and 5 403 losers.
    let storm_ts = dir.path().join("storm-ts.sock");
    let storm_serve = dir.path().join("storm-serve.sock");
    let mut storm_peers = HashMap::new();
    for idx in 1..=6u8 {
        storm_peers.insert(
            format!("100.64.9.{idx}"),
            json!({
                "Node": { "ID": idx, "Tags": [] },
                "UserProfile": { "ID": 100 + idx, "LoginName": format!("user{idx}@example.com") }
            }),
        );
    }
    let storm_mock = spawn_mock_tailscaled(
        &storm_ts,
        storm_peers,
        Arc::new(AtomicUsize::new(0)),
        Some(Arc::new(Barrier::new(6))),
    );
    let storm_backend = Arc::new(MemoryBackend::new());
    let storm_srv = StoreHttpServer::builder(Arc::clone(&storm_backend) as Arc<dyn StoreBackend>)
        .config(make_cfg(&storm_serve, &storm_ts))
        .server_auth(StoreServerAuth::with_secret([0x49; 32], None))
        .build()
        .unwrap();
    let storm_handle = storm_srv
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&storm_serve, uid).unwrap())
        .unwrap();
    let mut tasks = Vec::new();
    for idx in 1..=6u8 {
        let s = storm_serve.clone();
        tasks.push(tokio::spawn(async move {
            send_raw_unix_http(
                &s,
                &format!(
                    "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.{idx}\r\nConnection: close\r\n\r\n"
                ),
            )
            .await
        }));
    }
    let mut ok_count = 0usize;
    let mut forbidden_count = 0usize;
    for t in tasks {
        let r = t.await.unwrap();
        match r.status {
            200 => ok_count += 1,
            403 => {
                assert_eq!(r.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
                forbidden_count += 1;
            }
            other => panic!("unexpected status {other}: {}", r.body),
        }
    }
    assert_eq!(ok_count, 1);
    assert_eq!(forbidden_count, 5);
    storm_handle.shutdown().await.unwrap();
    storm_mock.abort();

    // First browser visit to `GET /` over Mode A Unix socket claims owner + sets `__Host-` cookies,
    // and rejects a second tailnet user on `GET /` with 403 E_TAILSCALE_OWNER_MISMATCH.
    let root_ts = dir.path().join("root-ts.sock");
    let root_serve = dir.path().join("root-serve.sock");
    let root_mock =
        spawn_mock_tailscaled(&root_ts, peers.clone(), Arc::new(AtomicUsize::new(0)), None);
    let root_backend = Arc::new(MemoryBackend::new());
    let root_dev = DeviceAuthStore::open(&dir.path().join("root-auth")).unwrap();
    let root_srv = StoreHttpServer::builder(Arc::clone(&root_backend) as Arc<dyn StoreBackend>)
        .config(make_cfg(&root_serve, &root_ts))
        .device_auth(root_dev)
        .server_auth(StoreServerAuth::with_secret([0x4a; 32], None))
        .build()
        .unwrap();
    let root_h = root_srv
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&root_serve, uid).unwrap())
        .unwrap();
    let first_root = send_raw_unix_http(
        &root_serve,
        "GET / HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.1\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(first_root.status, 200, "body={}", first_root.body);
    let rc = first_root.set_cookies();
    assert_strict_host_cookie_flags(
        find_set_cookie(&rc, HOST_SESSION_COOKIE_NAME).unwrap(),
        HOST_SESSION_COOKIE_NAME,
        "/",
        900,
    );
    assert_strict_host_cookie_flags(
        find_set_cookie(&rc, HOST_DEVICE_COOKIE_NAME).unwrap(),
        HOST_DEVICE_COOKIE_NAME,
        "/",
        2_592_000,
    );
    let second_root = send_raw_unix_http(
        &root_serve,
        "GET / HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.2\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(second_root.status, 403);
    assert_eq!(second_root.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    root_h.shutdown().await.unwrap();

    // If Mode B already paired an owner device in `devices.db`, unpinned Mode A `auto_claim_owner`
    // fails closed with 403 E_TAILSCALE_OWNER_MISMATCH instead of claiming a second owner.
    let prepaired_serve = dir.path().join("prepaired-serve.sock");
    let prepaired_dev = DeviceAuthStore::open(&dir.path().join("prepaired-auth")).unwrap();
    prepaired_dev
        .issue_direct_device_tokens(
            "human:owner",
            DeviceScope::Owner,
            Some("Mode B Owner"),
            Some("web"),
            None,
            prepaired_dev.instance_id(),
        )
        .unwrap();
    let prepaired_backend = Arc::new(MemoryBackend::new());
    let prepaired_srv =
        StoreHttpServer::builder(Arc::clone(&prepaired_backend) as Arc<dyn StoreBackend>)
            .config(make_cfg(&prepaired_serve, &root_ts))
            .device_auth(prepaired_dev)
            .server_auth(StoreServerAuth::with_secret([0x4b; 32], None))
            .build()
            .unwrap();
    let prepaired_h = prepaired_srv
        .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&prepaired_serve, uid).unwrap())
        .unwrap();
    let prepaired_r = send_raw_unix_http(
        &prepaired_serve,
        "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.3.2\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(prepaired_r.status, 403);
    assert_eq!(prepaired_r.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
    assert_eq!(read_tailscale_owner_pin(prepaired_backend.as_ref()).unwrap(), None);
    prepaired_h.shutdown().await.unwrap();
    root_mock.abort();
}

// ── T-CLOUD-05 (INV-CLOUD-05): Mode B 256-bit 15-min Single-Use Bootstrap ────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn t_cloud_05_get_non_burn_tls_gate_concurrent_single_use_burn_and_host_cookies() {
    let dir = TempDir::new().expect("tempdir");
    let auth_dir = dir.path().join("auth");
    let store_dir = dir.path().join("store");
    fs::create_dir_all(&store_dir).unwrap();
    let store_path = store_dir.join("store.db");

    let dev_store =
        DeviceAuthStore::open_outside_stores(&auth_dir, &[store_path.as_path()]).unwrap();
    let offer = dev_store
        .start_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: CLOUD_BOOTSTRAP_PAIR_TTL_SECS,
            label: Some("Cloud Bootstrap".into()),
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .expect("mint cloud bootstrap offer");

    // 256-bit entropy -> canonical 43-char unpadded base64url; 0600 `devices.db` stores
    // strictly `SHA-256("imp-cloud-pair-v1:" || raw_32_bytes)` and 0 raw token bytes.
    assert_eq!(offer.token.len(), CLOUD_BOOTSTRAP_TOKEN_B64_LEN);
    assert!(offer
        .token
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    let raw_bytes = URL_SAFE_NO_PAD.decode(&offer.token).expect("base64url decode");
    assert_eq!(raw_bytes.len(), CLOUD_BOOTSTRAP_TOKEN_BYTES);
    assert_eq!(
        offer.pair_url.as_deref(),
        Some(format!("https://imp.example.com/?pair={}", offer.token).as_str())
    );
    assert_eq!(offer.expires_in, 900);
    assert!(!format!("{offer:?}").contains(&offer.token));

    let auth_mode = fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777;
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let db_mode = fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(auth_mode, 0o700);
    assert_eq!(db_mode, 0o600);
    let raw_db = fs::read_to_string(&db_path).unwrap();
    assert!(!raw_db.contains(&offer.token), "raw token must never hit devices.db");
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_CLOUD_PAIR);
    hasher.update(&raw_bytes);
    let expected_digest = hex::encode(hasher.finalize());
    assert_eq!(
        digest_cloud_bootstrap_token(&offer.token).unwrap(),
        expected_digest
    );
    assert!(raw_db.contains(&expected_digest));

    // Trusted-proxy server simulating Caddy (`trusted_proxies = ["127.0.0.1/32"]`).
    let backend = Arc::new(MemoryBackend::new());
    let srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .config(StoreHttpConfig {
            allow_remote: true,
            public_url: "https://imp.example.com".into(),
            trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
            ..Default::default()
        })
        .device_auth(dev_store.clone())
        .build()
        .unwrap();
    let handle = spawn_tcp(srv).await;
    let base = handle.base_url();
    let http = no_proxy_client();

    // (a) `GET /?pair=<tok>`, `HEAD /?pair=<tok>`, and link-preview/prefetch `GET` never
    // burn, increment failures, or reflect the token, and include strict no-store/no-referrer
    // headers + synchronous `history.replaceState` URL stripping.
    let get_resp = http
        .get(format!("{base}/?pair={}", offer.token))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "203.0.113.1")
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), StatusCode::OK);
    let cc = get_resp
        .headers()
        .get(header::CACHE_CONTROL)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cc.contains("no-store") && cc.contains("private"), "cc={cc}");
    assert_eq!(
        get_resp.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );
    assert_eq!(
        get_resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    assert_eq!(get_resp.headers().get(header::X_FRAME_OPTIONS).unwrap(), "DENY");
    assert_eq!(
        get_resp.headers().get("cross-origin-opener-policy").unwrap(),
        "same-origin"
    );
    assert!(get_resp
        .headers()
        .get(header::STRICT_TRANSPORT_SECURITY)
        .is_some());
    let csp = get_resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(csp.contains("default-src 'none'") && csp.contains("script-src 'sha256-"), "csp={csp}");
    let html = get_resp.text().await.unwrap();
    let script_body = html
        .split_once("<script>")
        .and_then(|(_, rest)| rest.split_once("</script>"))
        .map(|(s, _)| s)
        .expect("inline script");
    let expected_csp_hash = format!(
        "script-src 'sha256-{}'",
        B64_STANDARD.encode(Sha256::digest(script_body.as_bytes()))
    );
    assert!(csp.contains(&expected_csp_hash), "CSP hash mismatch: {csp}");
    assert!(!html.contains(&offer.token), "GET HTML must never reflect token bytes");
    assert!(html.contains("history.replaceState(null,\"\",\"/\")"));
    assert!(html.contains("document.prerendering"));
    assert!(html.contains("/api/auth/pair/web"));
    assert!(html.contains("cloud_bootstrap"));

    let head_resp = http
        .head(format!("{base}/?pair={}", offer.token))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "203.0.113.2")
        .send()
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert!(head_resp
        .headers()
        .get(header::CACHE_CONTROL)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("no-store"));
    assert_eq!(
        head_resp.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );
    assert!(head_resp.bytes().await.unwrap().is_empty());

    // Prefetch bot GET (chat preview / browser prefetch) sets data-prefetch="1" and never burns.
    let prefetch_resp = http
        .get(format!("{base}/?pair={}", offer.token))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Sec-Purpose", "prefetch;prerender")
        .send()
        .await
        .unwrap();
    assert_eq!(prefetch_resp.status(), StatusCode::OK);
    let prefetch_html = prefetch_resp.text().await.unwrap();
    assert!(prefetch_html.contains("data-prefetch=\"1\""));
    assert!(!prefetch_html.contains(&offer.token));

    let st_after_gets = dev_store.cloud_bootstrap_status().unwrap().unwrap();
    assert_eq!(st_after_gets.state, CloudBootstrapState::Active);
    assert_eq!(st_after_gets.failed_attempts, 0);

    // (b) Non-TLS `POST /api/auth/pair/web` & `/api/auth/pair/exchange` -> 400 E_TLS_REQUIRED
    // without burning (including forged `X-Forwarded-Proto: https` from an untrusted peer).
    let plain_web = http
        .post(format!("{base}/api/auth/pair/web"))
        .header("Host", "imp.example.com")
        .header("Origin", "http://imp.example.com")
        .json(&json!({ "code": offer.token, "mode": "cloud_bootstrap", "platform": "web" }))
        .send()
        .await
        .unwrap();
    assert_eq!(plain_web.status(), StatusCode::BAD_REQUEST);
    assert_eq!(plain_web.json::<Value>().await.unwrap()["code"], "E_TLS_REQUIRED");

    let plain_exchange = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .header("Host", "imp.example.com")
        .json(&json!({ "code": offer.token, "mode": "cloud_bootstrap" }))
        .send()
        .await
        .unwrap();
    assert_eq!(plain_exchange.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        plain_exchange.json::<Value>().await.unwrap()["code"],
        "E_TLS_REQUIRED"
    );

    // Untrusted proxy forging `X-Forwarded-Proto: https` -> stripped -> 400 E_TLS_REQUIRED.
    let untrusted_srv = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .config(StoreHttpConfig {
            allow_remote: true,
            trusted_proxies: Vec::new(),
            ..Default::default()
        })
        .device_auth(dev_store.clone())
        .build()
        .unwrap();
    let untrusted_h = spawn_tcp(untrusted_srv).await;
    let forged_tls = http
        .post(format!("{}/api/auth/pair/web", untrusted_h.base_url()))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Origin", "https://imp.example.com")
        .json(&json!({ "code": offer.token, "mode": "cloud_bootstrap" }))
        .send()
        .await
        .unwrap();
    assert_eq!(forged_tls.status(), StatusCode::BAD_REQUEST);
    assert_eq!(forged_tls.json::<Value>().await.unwrap()["code"], "E_TLS_REQUIRED");
    untrusted_h.shutdown().await.unwrap();

    // Cross-site HTTPS POST is blocked by CSRF guard without burning or incrementing failures.
    let cross_site = http
        .post(format!("{base}/api/auth/pair/web"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Origin", "https://evil.example")
        .header("Sec-Fetch-Site", "cross-site")
        .json(&json!({ "code": offer.token, "mode": "cloud_bootstrap" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);

    let st_pre_race = dev_store.cloud_bootstrap_status().unwrap().unwrap();
    assert_eq!(st_pre_race.state, CloudBootstrapState::Active);
    assert_eq!(st_pre_race.failed_attempts, 0);

    // (c) Race two concurrent valid HTTPS `POST /api/auth/pair/web` calls:
    // strictly one 200 (with `__Host-` strict cookies) and one 401 E_PAIR_CODE_USED.
    let pair_post = |client: Client, url: String, tok: String, ip: &'static str| async move {
        client
            .post(format!("{url}/api/auth/pair/web"))
            .header("Host", "imp.example.com")
            .header("X-Forwarded-Proto", "https")
            .header("X-Forwarded-For", ip)
            .header("Origin", "https://imp.example.com")
            .header("Sec-Fetch-Site", "same-origin")
            .json(&json!({
                "code": tok,
                "mode": "cloud_bootstrap",
                "device_label": "Owner Browser",
                "platform": "web"
            }))
            .send()
            .await
            .unwrap()
    };
    let (r1, r2) = tokio::join!(
        pair_post(http.clone(), base.clone(), offer.token.clone(), "203.0.113.10"),
        pair_post(http.clone(), base.clone(), offer.token.clone(), "203.0.113.10"),
    );
    let (win, lose) = match (r1.status(), r2.status()) {
        (StatusCode::OK, StatusCode::UNAUTHORIZED) => (r1, r2),
        (StatusCode::UNAUTHORIZED, StatusCode::OK) => (r2, r1),
        other => panic!("expected (200, 401), got {other:?}"),
    };
    assert_eq!(lose.json::<Value>().await.unwrap()["code"], "E_PAIR_CODE_USED");
    assert_eq!(
        win.headers().get(header::REFERRER_POLICY).unwrap(),
        "no-referrer"
    );
    let win_cookies: Vec<String> = win
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    let win_cookie_refs: Vec<&str> = win_cookies.iter().map(String::as_str).collect();
    let sess_set =
        find_set_cookie(&win_cookie_refs, HOST_SESSION_COOKIE_NAME).expect("__Host-imp_ui_session");
    let dev_set =
        find_set_cookie(&win_cookie_refs, HOST_DEVICE_COOKIE_NAME).expect("__Host-imp_ui_device");
    assert_strict_host_cookie_flags(sess_set, HOST_SESSION_COOKIE_NAME, "/", 900);
    assert_strict_host_cookie_flags(dev_set, HOST_DEVICE_COOKIE_NAME, "/", 2_592_000);
    let sess_tok = extract_cookie_token(sess_set, HOST_SESSION_COOKIE_NAME);
    let dev_tok = extract_cookie_token(dev_set, HOST_DEVICE_COOKIE_NAME);

    let win_body: Value = win.json().await.unwrap();
    assert_eq!(win_body["ok"], true);
    assert_eq!(win_body["principal"], "human:owner");
    assert_eq!(win_body["scopes"], json!(["owner"]));

    // Burned offer slot is zeroed and raw cookie tokens never touch `devices.db`.
    let raw_db_after = fs::read_to_string(&db_path).unwrap();
    assert!(!raw_db_after.contains(&offer.token));
    assert!(!raw_db_after.contains(&expected_digest), "redeemed digest slot must be cleared");
    assert!(!raw_db_after.contains(&sess_tok));
    assert!(!raw_db_after.contains(&dev_tok));
    assert_eq!(
        dev_store.cloud_bootstrap_status().unwrap().unwrap().state,
        CloudBootstrapState::Redeemed
    );

    // (d) Replay of the valid token is rejected with 401 E_PAIR_CODE_USED on both endpoints.
    let replay_web = pair_post(http.clone(), base.clone(), offer.token.clone(), "203.0.113.11").await;
    assert_eq!(replay_web.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        replay_web.json::<Value>().await.unwrap()["code"],
        "E_PAIR_CODE_USED"
    );
    let replay_ex = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "203.0.113.12")
        .json(&json!({ "code": offer.token, "mode": "cloud_bootstrap" }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_ex.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        replay_ex.json::<Value>().await.unwrap()["code"],
        "E_PAIR_CODE_USED"
    );

    // Both `__Host-imp_ui_session` and `__Host-imp_ui_device` grant full Owner access,
    // enforce same-origin CSRF on POST, and revoke cleanly on logout.
    for cookie_hdr in [
        format!("{HOST_SESSION_COOKIE_NAME}={sess_tok}"),
        format!("{HOST_DEVICE_COOKIE_NAME}={dev_tok}"),
    ] {
        let st = http
            .get(format!("{base}/api/auth/status"))
            .header("Host", "imp.example.com")
            .header("X-Forwarded-Proto", "https")
            .header(header::COOKIE, &cookie_hdr)
            .send()
            .await
            .unwrap();
        assert_eq!(st.status(), StatusCode::OK);
        let sj: Value = st.json().await.unwrap();
        assert_eq!(sj["principal"], "human:owner");
        assert_eq!(sj["scope"], "owner");
        assert_eq!(sj["transport"], "cookie");
    }

    // Cross-origin POST with `__Host-imp_ui_session` rejected by CSRF guard (403).
    let csrf_fail = http
        .post(format!("{base}/api/v1/commit"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Origin", "https://attacker.example")
        .header("Sec-Fetch-Site", "cross-site")
        .header(header::COOKIE, format!("{HOST_SESSION_COOKIE_NAME}={sess_tok}"))
        .json(&CommitRequest::default())
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_fail.status(), StatusCode::FORBIDDEN);

    // Same-origin POST with `__Host-imp_ui_session` succeeds.
    let commit_ok = http
        .post(format!("{base}/api/v1/commit"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Origin", "https://imp.example.com")
        .header("Sec-Fetch-Site", "same-origin")
        .header(header::COOKIE, format!("{HOST_SESSION_COOKIE_NAME}={sess_tok}"))
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("note:owner-hello".into()),
                tags: vec!["note".into()],
                owner: "human:owner".into(),
                body: json!({ "text": "paired" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(commit_ok.status(), StatusCode::OK);

    // Logout revokes both `__Host-` cookies immediately.
    let logout = http
        .post(format!("{base}/api/auth/logout"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Origin", "https://imp.example.com")
        .header("Sec-Fetch-Site", "same-origin")
        .header(
            header::COOKIE,
            format!("{HOST_SESSION_COOKIE_NAME}={sess_tok}; {HOST_DEVICE_COOKIE_NAME}={dev_tok}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    let post_logout = http
        .get(format!("{base}/api/auth/status"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header(header::COOKIE, format!("{HOST_SESSION_COOKIE_NAME}={sess_tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(post_logout.status(), StatusCode::UNAUTHORIZED);

    // Standard short-code pairing continues to coexist untouched alongside cloud bootstrap.
    let std_offer = dev_store
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::ReadOnly,
            label: Some("Phone".into()),
            ttl_secs: 300,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
        })
        .unwrap();
    let std_ex = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .header("X-Forwarded-For", "203.0.113.20")
        .json(&json!({ "code": std_offer.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(std_ex.status(), StatusCode::OK);

    handle.shutdown().await.unwrap();

    // Non-root `base_path = "/sub"` RFC 6265bis fallback: `imp_ui_{device,session}` with
    // `Path=/sub; HttpOnly; Secure; SameSite=Strict`.
    let sub_auth = dir.path().join("auth_sub");
    let sub_dev = DeviceAuthStore::open(&sub_auth).unwrap();
    let sub_offer = sub_dev
        .start_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: None,
            base_url: Some("https://imp.example.com/sub".into()),
            instance_id: sub_dev.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();
    let sub_srv = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .config(StoreHttpConfig {
            base_path: "/sub".into(),
            allow_remote: true,
            trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
            ..Default::default()
        })
        .device_auth(sub_dev)
        .build()
        .unwrap();
    let sub_h = spawn_tcp(sub_srv).await;
    let sub_r = http
        .post(format!("{}/api/auth/pair/web", sub_h.base_url()))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("Origin", "https://imp.example.com")
        .header("Sec-Fetch-Site", "same-origin")
        .json(&json!({ "code": sub_offer.token, "mode": "cloud_bootstrap" }))
        .send()
        .await
        .unwrap();
    assert_eq!(sub_r.status(), StatusCode::OK);
    let sub_cookies: Vec<String> = sub_r
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    let sub_refs: Vec<&str> = sub_cookies.iter().map(String::as_str).collect();
    assert_strict_host_cookie_flags(
        find_set_cookie(&sub_refs, SESSION_COOKIE_NAME).unwrap(),
        SESSION_COOKIE_NAME,
        "/sub",
        900,
    );
    assert_strict_host_cookie_flags(
        find_set_cookie(&sub_refs, DEVICE_COOKIE_NAME).unwrap(),
        DEVICE_COOKIE_NAME,
        "/sub",
        2_592_000,
    );
    sub_h.shutdown().await.unwrap();
}

#[tokio::test]
async fn t_cloud_05_ttl_expiry_ip_rate_limit_global_lockout_and_regenerate_cli() {
    let dir = TempDir::new().expect("tempdir");
    let auth_dir = dir.path().join("auth");
    let clock_ms = Arc::new(AtomicI64::new(1_800_000_000_000));
    let clock_c = Arc::clone(&clock_ms);
    let dev_store =
        DeviceAuthStore::open_with_clock(&auth_dir, &[], Arc::new(move || clock_c.load(Ordering::SeqCst)))
            .expect("open DeviceAuthStore with clock");

    let srv = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .config(StoreHttpConfig {
            allow_remote: true,
            public_url: "https://imp.example.com".into(),
            trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
            ..Default::default()
        })
        .device_auth(dev_store.clone())
        .build()
        .unwrap();
    let handle = spawn_tcp(srv).await;
    let base = handle.base_url();
    let http = no_proxy_client();

    let post_web = |tok: String, ip: String| {
        let http = http.clone();
        let base = base.clone();
        async move {
            http.post(format!("{base}/api/auth/pair/web"))
                .header("Host", "imp.example.com")
                .header("X-Forwarded-Proto", "https")
                .header("X-Forwarded-For", ip)
                .header("Origin", "https://imp.example.com")
                .header("Sec-Fetch-Site", "same-origin")
                .json(&json!({ "code": tok, "mode": "cloud_bootstrap", "platform": "web" }))
                .send()
                .await
                .unwrap()
        }
    };

    // (e) Strict 15-min (900 s) TTL expiry: `+901 s` (and exact `+900 s`) -> 401 E_PAIR_CODE_EXPIRED.
    let exp_exact = dev_store
        .start_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: None,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();
    clock_ms.fetch_add(900_000, Ordering::SeqCst);
    let r_exact = post_web(exp_exact.token.clone(), "198.51.100.10".into()).await;
    assert_eq!(r_exact.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        r_exact.json::<Value>().await.unwrap()["code"],
        "E_PAIR_CODE_EXPIRED"
    );

    let exp_901 = dev_store
        .regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 1800, // clamped to 900s!
            label: None,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();
    assert_eq!(exp_901.expires_in, 900);
    clock_ms.fetch_add(901_000, Ordering::SeqCst);
    let r_901 = post_web(exp_901.token.clone(), "198.51.100.11".into()).await;
    assert_eq!(r_901.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        r_901.json::<Value>().await.unwrap()["code"],
        "E_PAIR_CODE_EXPIRED"
    );
    assert_eq!(
        dev_store.cloud_bootstrap_status().unwrap().unwrap().state,
        CloudBootstrapState::Expired
    );

    // (f1) Per-IP 3/min rate limit: 3 bad attempts from one IP -> 401; 4th -> 429 + Retry-After: 60.
    let rl_offer = dev_store
        .regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: None,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();
    let near_miss = flip_first_token_char(&rl_offer.token);
    for attempt in 1..=CLOUD_BOOTSTRAP_IP_RATE_LIMIT_PER_MIN {
        let r = post_web(near_miss.clone(), "203.0.113.77".into()).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "attempt {attempt}");
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "E_UNAUTHORIZED");
    }
    let throttled = post_web(near_miss.clone(), "203.0.113.77".into()).await;
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        throttled.headers().get(header::RETRY_AFTER).unwrap(),
        "60"
    );
    // Throttled 4th attempt did not bump global failed_attempts past 3; after +60s window expires.
    assert_eq!(
        dev_store.cloud_bootstrap_status().unwrap().unwrap().failed_attempts,
        3
    );
    clock_ms.fetch_add(60_000, Ordering::SeqCst);
    let post_window = post_web(near_miss, "203.0.113.77".into()).await;
    assert_eq!(post_window.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        dev_store.cloud_bootstrap_status().unwrap().unwrap().failed_attempts,
        4
    );

    // (f2) Global 5-attempt irreversible lockout across rotating IPs -> 423 E_PAIR_LOCKED_OUT,
    // even when submitting the REAL token afterwards and even after reopening `devices.db`.
    let lock_offer = dev_store
        .regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: None,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();
    let lock_digest = digest_cloud_bootstrap_token(&lock_offer.token).unwrap();
    let wrong_43 = flip_first_token_char(&lock_offer.token);
    for i in 1..MAX_PAIR_FAILED_ATTEMPTS {
        let candidate = if i == 2 {
            "malformed-short".to_string()
        } else {
            wrong_43.clone()
        };
        let r = post_web(candidate, format!("198.51.100.{i}")).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "fail {i}");
    }
    let fifth = post_web(wrong_43.clone(), "198.51.100.5".into()).await;
    assert_eq!(fifth.status(), StatusCode::LOCKED);
    assert_eq!(
        fifth.json::<Value>().await.unwrap()["code"],
        "E_PAIR_LOCKED_OUT"
    );

    // Real original token is now permanently rejected with 423 E_PAIR_LOCKED_OUT.
    let real_after_lock = post_web(lock_offer.token.clone(), "198.51.100.6".into()).await;
    assert_eq!(real_after_lock.status(), StatusCode::LOCKED);
    assert_eq!(
        real_after_lock.json::<Value>().await.unwrap()["code"],
        "E_PAIR_LOCKED_OUT"
    );
    // Advance clock +120s and check reopen from disk -> still irreversibly LockedOut.
    clock_ms.fetch_add(120_000, Ordering::SeqCst);
    let reopened = DeviceAuthStore::open(&auth_dir).unwrap();
    assert_eq!(
        reopened.cloud_bootstrap_status().unwrap().unwrap().state,
        CloudBootstrapState::LockedOut
    );
    let real_after_wait = post_web(lock_offer.token.clone(), "198.51.100.7".into()).await;
    assert_eq!(real_after_wait.status(), StatusCode::LOCKED);
    assert_eq!(
        real_after_wait.json::<Value>().await.unwrap()["code"],
        "E_PAIR_LOCKED_OUT"
    );

    // Redacted audit record persisted with `/24` prefix and zero token/digest bytes.
    let audit = dev_store.cloud_bootstrap_audit().unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].pairing_id, lock_offer.pairing_id);
    assert_eq!(audit[0].source_ip_prefix, "198.51.100.0/24");
    assert_eq!(audit[0].failed_attempts, MAX_PAIR_FAILED_ATTEMPTS);
    let locked_raw_db = fs::read_to_string(auth_dir.join(DEVICES_DB_FILENAME)).unwrap();
    assert!(!locked_raw_db.contains(&lock_offer.token));
    assert!(!locked_raw_db.contains(&wrong_43));
    assert!(!locked_raw_db.contains(&lock_digest));
    assert!(!locked_raw_db.contains("198.51.100.5"));

    // (g1) Direct store regeneration recovers from lockout; after redemption, a second
    // regenerate without `allow_add_device` fails with `OwnerAlreadyPaired`.
    let recovered = dev_store
        .regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: None,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap();
    let rec_ok = post_web(recovered.token.clone(), "198.51.100.50".into()).await;
    assert_eq!(rec_ok.status(), StatusCode::OK);
    let refuse = dev_store
        .regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: None,
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: false,
        })
        .unwrap_err();
    assert_eq!(refuse, DeviceAuthError::OwnerAlreadyPaired);

    // Bearer exchange via `POST /api/auth/pair/exchange` with `allow_add_device: true`.
    let bearer_offer = dev_store
        .regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: "human:owner".into(),
            ttl_secs: 900,
            label: Some("Local Connect".into()),
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev_store.instance_id().to_string(),
            allow_add_device: true,
        })
        .unwrap();
    let bearer_r = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .header("Host", "imp.example.com")
        .header("X-Forwarded-Proto", "https")
        .header("X-Forwarded-For", "198.51.100.51")
        .json(&json!({ "code": bearer_offer.token, "mode": "cloud_bootstrap", "platform": "desktop" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bearer_r.status(), StatusCode::OK);
    let bearer_json: Value = bearer_r.json().await.unwrap();
    let access_tok = bearer_json["access_token"].as_str().unwrap();
    let bearer_st = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(access_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(bearer_st.status(), StatusCode::OK);
    assert_eq!(bearer_st.json::<Value>().await.unwrap()["scope"], "owner");

    handle.shutdown().await.unwrap();

    // (g2) End-to-end `imp pair --cloud-bootstrap` & `imp pair --cloud-bootstrap --regenerate`
    // subprocess verification (mandatory whenever `imp` is staged in test runfiles).
    let imp_bin = locate_imp_binary();
    if std::env::var_os("TEST_SRCDIR").is_some() {
        assert!(imp_bin.is_some(), "expected imp binary in test runfiles");
    }
    if let Some(imp) = imp_bin {
        let cli_dir = TempDir::new().unwrap();
        let cli_auth = cli_dir.path().join("auth");
        let cli_data = cli_dir.path().join("data");
        fs::create_dir_all(&cli_data).unwrap();
        let cfg_path = cli_dir.path().join("config.toml");
        fs::write(
            &cfg_path,
            format!(
                "[store]\npath = '{}'\n\n[ui]\nauth_dir = '{}'\npublic_url = 'https://cloud.example.com'\ndevice_auth = true\n",
                cli_data.join("store.db").display(),
                cli_auth.display(),
            ),
        )
        .unwrap();

        // 1. `imp pair --cloud-bootstrap --ttl 900` emits strictly the HTTPS URL on stdout
        //    and 0 bytes on stderr.
        let create_out = Command::new(&imp)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "pair",
                "--cloud-bootstrap",
                "--ttl",
                "900",
            ])
            .output()
            .expect("run imp pair --cloud-bootstrap");
        assert!(
            create_out.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&create_out.stderr)
        );
        assert!(
            create_out.stderr.is_empty(),
            "expected zero stderr logging, got {:?}",
            String::from_utf8_lossy(&create_out.stderr)
        );
        let create_stdout = String::from_utf8(create_out.stdout).unwrap();
        let create_url = create_stdout.trim_end_matches('\n');
        assert!(!create_url.contains('\n'), "expected single line URL: {create_url:?}");
        let tok1 = create_url
            .strip_prefix("https://cloud.example.com/?pair=")
            .expect("expected https://cloud.example.com/?pair=<tok>");
        assert_eq!(tok1.len(), CLOUD_BOOTSTRAP_TOKEN_B64_LEN);
        assert!(!fs::read_to_string(cli_auth.join(DEVICES_DB_FILENAME))
            .unwrap()
            .contains(tok1));

        // Mount a live StoreHttpServer against the same `cli_auth/devices.db`.
        let live_dev = DeviceAuthStore::open(&cli_auth).unwrap();
        let live_srv = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
            .config(StoreHttpConfig {
                allow_remote: true,
                public_url: "https://cloud.example.com".into(),
                trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
                ..Default::default()
            })
            .device_auth(live_dev)
            .build()
            .unwrap();
        let live_h = spawn_tcp(live_srv).await;
        let live_base = live_h.base_url();

        // Trigger 5-attempt lockout on tok1 -> 423 E_PAIR_LOCKED_OUT.
        let bad = flip_first_token_char(tok1);
        for i in 1..=5u8 {
            let r = http
                .post(format!("{live_base}/api/auth/pair/web"))
                .header("Host", "cloud.example.com")
                .header("X-Forwarded-Proto", "https")
                .header("X-Forwarded-For", format!("192.0.2.{i}"))
                .header("Origin", "https://cloud.example.com")
                .header("Sec-Fetch-Site", "same-origin")
                .json(&json!({ "code": bad, "mode": "cloud_bootstrap" }))
                .send()
                .await
                .unwrap();
            let want = if i < 5 {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::LOCKED
            };
            assert_eq!(r.status(), want);
        }

        // 2. `imp pair --cloud-bootstrap --regenerate` recovers atomically while server is live.
        let regen_out = Command::new(&imp)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "pair",
                "--cloud-bootstrap",
                "--regenerate",
            ])
            .output()
            .expect("run imp pair --cloud-bootstrap --regenerate");
        assert!(regen_out.status.success());
        assert!(regen_out.stderr.is_empty());
        let regen_stdout = String::from_utf8(regen_out.stdout).unwrap();
        let tok2 = regen_stdout
            .trim()
            .strip_prefix("https://cloud.example.com/?pair=")
            .expect("expected regenerated pair URL");
        assert_eq!(tok2.len(), CLOUD_BOOTSTRAP_TOKEN_B64_LEN);
        assert_ne!(tok2, tok1);

        // New token succeeds even from an IP (`192.0.2.1`) that failed against the old offer.
        let redeem_ok = http
            .post(format!("{live_base}/api/auth/pair/web"))
            .header("Host", "cloud.example.com")
            .header("X-Forwarded-Proto", "https")
            .header("X-Forwarded-For", "192.0.2.1")
            .header("Origin", "https://cloud.example.com")
            .header("Sec-Fetch-Site", "same-origin")
            .json(&json!({ "code": tok2, "mode": "cloud_bootstrap" }))
            .send()
            .await
            .unwrap();
        assert_eq!(redeem_ok.status(), StatusCode::OK);
        let rc: Vec<String> = redeem_ok
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap().to_string())
            .collect();
        let rc_refs: Vec<&str> = rc.iter().map(String::as_str).collect();
        assert_strict_host_cookie_flags(
            find_set_cookie(&rc_refs, HOST_SESSION_COOKIE_NAME).unwrap(),
            HOST_SESSION_COOKIE_NAME,
            "/",
            900,
        );

        // 3. Re-running `imp pair --cloud-bootstrap --regenerate` without `--add-device` now
        //    exits with status 4 (`E_OWNER_ALREADY_PAIRED`) in both text and `--json` modes.
        let blocked = Command::new(&imp)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "pair",
                "--cloud-bootstrap",
                "--regenerate",
            ])
            .output()
            .unwrap();
        assert_eq!(blocked.status.code(), Some(4));
        assert!(blocked.stdout.is_empty());
        let blocked_err = String::from_utf8_lossy(&blocked.stderr);
        assert!(
            blocked_err.contains("E_OWNER_ALREADY_PAIRED"),
            "stderr={blocked_err}"
        );
        assert!(!blocked_err.contains(tok2));

        let blocked_json = Command::new(&imp)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "pair",
                "--cloud-bootstrap",
                "--regenerate",
                "--json",
            ])
            .output()
            .unwrap();
        assert_eq!(blocked_json.status.code(), Some(4));
        let bj: Value = serde_json::from_slice(&blocked_json.stdout).unwrap();
        assert_eq!(bj["ok"], false);
        assert_eq!(bj["code"], "E_OWNER_ALREADY_PAIRED");

        // 4. With explicit `--add-device`, a second owner device can be paired cleanly.
        let add_dev = Command::new(&imp)
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "pair",
                "--cloud-bootstrap",
                "--regenerate",
                "--add-device",
            ])
            .output()
            .unwrap();
        assert!(add_dev.status.success());
        assert!(add_dev.stderr.is_empty());
        let add_stdout = String::from_utf8(add_dev.stdout).unwrap();
        let tok3 = add_stdout
            .trim()
            .strip_prefix("https://cloud.example.com/?pair=")
            .unwrap();
        let redeem_second = http
            .post(format!("{live_base}/api/auth/pair/web"))
            .header("Host", "cloud.example.com")
            .header("X-Forwarded-Proto", "https")
            .header("X-Forwarded-For", "192.0.2.99")
            .header("Origin", "https://cloud.example.com")
            .header("Sec-Fetch-Site", "same-origin")
            .json(&json!({ "code": tok3, "mode": "cloud_bootstrap" }))
            .send()
            .await
            .unwrap();
        assert_eq!(redeem_second.status(), StatusCode::OK);

        live_h.shutdown().await.unwrap();
    }
}

mod cloud_bootstrap_hardening {
    use super::*;
    use impromptu_store::orm::{ColSpec, ColType, RowData, SqlVal, TableSpec};
    use impromptu_store::{
        CommitError, CommitMeta, CommitResult, Handle, Node, Precondition, StoreSubscription,
        TableSchema,
    };
    use impromptu_store_http::{
        parse_weak_etag, AuthScope, CloudBootstrapOutput, DigestTokenAuthBackend, Principal,
        TokenGrant,
    };
    use std::collections::BTreeMap;
    use std::fs::OpenOptions;
    use std::sync::{Condvar, Mutex};

    const REVOCATION_TAGS: [&str; 4] =
        ["disabled", "status:suspended", "role:revoked", "rbac:denied"];
    const RAW_REVOCATION_TAGS: [&str; 4] = [
        " DISABLED ",
        " Status:Suspended\t",
        "Role:Revoked",
        " rbac:denied ",
    ];
    const ENDPOINTS: [&str; 2] = ["/api/auth/pair/web", "/api/auth/pair/exchange"];

    #[derive(Clone)]
    enum NodeFault {
        Err(&'static str),
        Unexpected,
        Override(Node),
    }

    #[derive(Clone, Default)]
    struct MemberPatch {
        role: Option<Option<SqlVal>>,
        status: Option<Option<SqlVal>>,
        external_iss: Option<Option<SqlVal>>,
        external_sub: Option<Option<SqlVal>>,
    }

    impl MemberPatch {
        fn apply(&self, row: &mut RowData) {
            for (col, patch) in [
                ("role", &self.role),
                ("status", &self.status),
                ("external_iss", &self.external_iss),
                ("external_sub", &self.external_sub),
            ] {
                if let Some(val) = patch {
                    match val {
                        Some(v) => {
                            row.columns.insert(col.into(), v.clone());
                        }
                        None => {
                            row.columns.remove(col);
                        }
                    }
                }
            }
        }
    }

    type CommitHook = Arc<dyn Fn(&[CommitOp], &MemoryBackend) -> Option<CommitError> + Send + Sync>;
    type OnceBackendHook = Box<dyn FnOnce(&MemoryBackend) + Send>;
    type NodeReadHook = Arc<dyn Fn(&str) + Send + Sync>;
    type HookFn = Arc<dyn Fn() + Send + Sync>;

    #[derive(Default)]
    struct FaultState {
        node_faults: HashMap<String, NodeFault>,
        member_patches: HashMap<String, MemberPatch>,
        fail_member_get: Option<&'static str>,
        fail_member_query: Option<&'static str>,
        fail_ensure_table: Option<&'static str>,
        on_ensure_table: Option<OnceBackendHook>,
        on_member_get: Option<OnceBackendHook>,
        on_member_get_each: Option<HookFn>,
        on_member_query_after: Option<HookFn>,
        on_node_read_after: Option<NodeReadHook>,
        on_commit: Option<CommitHook>,
        all_reads: usize,
        sync_meta_reads: usize,
        node_reads: usize,
        table_reads: usize,
        commits: usize,
        ensure_table_calls: usize,
        precondition_failures: usize,
    }

    struct FaultBackend {
        inner: MemoryBackend,
        faults: Mutex<FaultState>,
    }

    impl FaultBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                faults: Mutex::new(FaultState::default()),
            })
        }

        fn with_faults<R>(&self, f: impl FnOnce(&mut FaultState) -> R) -> R {
            f(&mut self.faults.lock().unwrap())
        }

        fn clear(&self) {
            *self.faults.lock().unwrap() = FaultState::default();
        }

        fn reset_counts(&self) {
            self.with_faults(|st| {
                st.all_reads = 0;
                st.node_reads = 0;
                st.table_reads = 0;
                st.commits = 0;
                st.ensure_table_calls = 0;
                st.precondition_failures = 0;
            });
        }

        fn write_count(&self) -> usize {
            self.with_faults(|st| st.commits + st.ensure_table_calls)
        }

        fn before_commit(&self, ops: &[CommitOp]) -> Result<(), CommitError> {
            let hook = self.with_faults(|st| {
                st.commits += 1;
                st.on_commit.clone()
            });
            if let Some(f) = hook {
                if let Some(err) = f(ops, &self.inner) {
                    if matches!(err, CommitError::PreconditionFailed(_)) {
                        self.with_faults(|st| st.precondition_failures += 1);
                    }
                    return Err(err);
                }
            }
            Ok(())
        }

        fn record_commit_res(
            &self,
            res: Result<CommitResult, CommitError>,
        ) -> Result<CommitResult, CommitError> {
            if matches!(res, Err(CommitError::PreconditionFailed(_))) {
                self.with_faults(|st| st.precondition_failures += 1);
            }
            res
        }
    }

    impl StoreBackend for FaultBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.with_faults(|st| st.ensure_table_calls += 1);
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            let (fail, hook) = self.with_faults(|st| {
                st.ensure_table_calls += 1;
                (st.fail_ensure_table, st.on_ensure_table.take())
            });
            if let Some(msg) = fail {
                return Err(msg.to_string());
            }
            self.inner.ensure_table_spec(spec)?;
            if let Some(f) = hook {
                f(&self.inner);
            }
            Ok(())
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            self.before_commit(ops)?;
            self.record_commit_res(self.inner.commit(pre, ops))
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.before_commit(ops)?;
            self.record_commit_res(self.inner.commit_as_caller(caller, pre, ops, delegated_tags))
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.before_commit(ops)?;
            self.record_commit_res(self.inner.commit_with_meta(caller, pre, ops, meta))
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let (fault, after_hook) = self.with_faults(|st| {
                st.all_reads += 1;
                match &req {
                    StoreRead::SyncMeta => {
                        st.sync_meta_reads += 1;
                        (None, None)
                    }
                    StoreRead::Node { id } => {
                        st.node_reads += 1;
                        (
                            st.node_faults.get(id).cloned(),
                            st.on_node_read_after.clone().map(|f| (f, id.clone())),
                        )
                    }
                    _ => (None, None),
                }
            });
            if let Some(fault) = fault {
                return match fault {
                    NodeFault::Err(msg) => Err(msg.to_string()),
                    NodeFault::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                    NodeFault::Override(node) => Ok(StoreReadResult::Node(Some(node))),
                };
            }
            let res = self.inner.read(req);
            if let Some((f, id)) = after_hook {
                f(&id);
            }
            res
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            let mut once_hook = None;
            let mut each_hook = None;
            let mut query_after = None;
            {
                let mut st = self.faults.lock().unwrap();
                st.all_reads += 1;
                st.table_reads += 1;
                if spec.name == "store_members" {
                    match &req {
                        StoreRead::TableGet { .. } => {
                            if let Some(msg) = st.fail_member_get {
                                return Err(msg.to_string());
                            }
                            once_hook = st.on_member_get.take();
                            each_hook = st.on_member_get_each.clone();
                        }
                        StoreRead::TableQuery { .. } => {
                            if let Some(msg) = st.fail_member_query {
                                return Err(msg.to_string());
                            }
                            query_after = st.on_member_query_after.clone();
                        }
                        _ => {}
                    }
                }
            }
            if let Some(f) = once_hook {
                f(&self.inner);
            }
            if let Some(f) = each_hook {
                f();
            }
            let mut res = self.inner.try_read_table_spec(spec, req)?;
            if spec.name == "store_members" {
                let apply_patch = |row: &mut RowData, patches: &HashMap<String, MemberPatch>| {
                    if let Some(SqlVal::Text(pk)) = row.columns.get("principal").cloned() {
                        if let Some(patch) = patches.get(&pk) {
                            patch.apply(row);
                        }
                    }
                };
                match res {
                    Some(StoreReadResult::TableRow(Some(ref mut row))) => {
                        let st = self.faults.lock().unwrap();
                        apply_patch(row, &st.member_patches);
                    }
                    Some(StoreReadResult::TableRows(ref mut rows)) => {
                        let st = self.faults.lock().unwrap();
                        for row in rows {
                            apply_patch(row, &st.member_patches);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(f) = query_after {
                f();
            }
            Ok(res)
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    #[derive(Default)]
    struct GateState {
        per_thread: HashMap<std::thread::ThreadId, usize>,
        ready: usize,
    }

    struct TimedPairGate {
        state: Mutex<GateState>,
        cv: Condvar,
    }

    impl TimedPairGate {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(GateState::default()),
                cv: Condvar::new(),
            })
        }

        fn wait_on_nth_for_two(&self, nth: usize, timeout: Duration) {
            let tid = std::thread::current().id();
            let mut guard = self.state.lock().unwrap();
            let seen = guard.per_thread.entry(tid).or_insert(0);
            *seen += 1;
            if *seen != nth {
                return;
            }
            guard.ready += 1;
            if guard.ready >= 2 {
                self.cv.notify_all();
                return;
            }
            let _ = self
                .cv
                .wait_timeout_while(guard, timeout, |st| st.ready < 2)
                .unwrap();
        }
    }

    fn full_members_spec() -> TableSpec {
        let nullable_text = |name: &str| ColSpec {
            name: name.into(),
            ty: ColType::Text,
            nullable: true,
        };
        TableSpec {
            name: "store_members".into(),
            primary_key: "principal".into(),
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                nullable_text("external_iss"),
                nullable_text("external_sub"),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
                nullable_text("invited_by"),
                ColSpec::new("joined_at_ms", ColType::Int),
                ColSpec::new("updated_at_ms", ColType::Int),
            ],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    fn upsert_member(backend: &MemoryBackend, principal: &str, role: &str, status: &str) {
        backend.ensure_table_spec(&full_members_spec()).unwrap();
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Text(principal.into())),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(1)),
        ]);
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values,
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn put_node(backend: &MemoryBackend, id: &str, tags: &[&str], body: Value) {
        backend
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: "store".into(),
                    body,
                }],
            )
            .unwrap();
    }

    fn delete_node(backend: &MemoryBackend, id: &str) {
        backend
            .commit(
                &[],
                &[CommitOp::DeleteNode {
                    id: id.into(),
                    actor: "store".into(),
                }],
            )
            .unwrap();
    }

    fn read_node(backend: &MemoryBackend, id: &str) -> Option<Node> {
        match backend.read(StoreRead::Node { id: id.into() }).unwrap() {
            StoreReadResult::Node(n) => n.filter(|node| !node.deleted),
            other => panic!("expected Node, got {other:?}"),
        }
    }

    fn make_node(id: &str, tags: &[&str], deleted: bool) -> Node {
        Node {
            id: id.into(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: "store".into(),
            body: json!({}),
            version: 2,
            updated_at: 1_700_000_000_000,
            deleted,
        }
    }

    fn ops_touch_node(ops: &[CommitOp], target: &str) -> bool {
        ops.iter().any(|op| {
            matches!(op, CommitOp::PutNode { id: Some(id), .. } if id == target)
        })
    }

    fn ops_touch_members(ops: &[CommitOp]) -> bool {
        ops.iter().any(|op| {
            matches!(op, CommitOp::TablePut { table, .. } if table == "store_members")
        })
    }

    fn mint_offer(
        dev: &DeviceAuthStore,
        principal: &str,
        allow_add_device: bool,
    ) -> CloudBootstrapOutput {
        dev.regenerate_cloud_bootstrap(CloudBootstrapInput {
            principal: principal.into(),
            ttl_secs: 900,
            label: Some("Bootstrap".into()),
            base_url: Some("https://imp.example.com".into()),
            instance_id: dev.instance_id().to_string(),
            allow_add_device,
        })
        .expect("mint cloud bootstrap offer")
    }

    fn assert_offer_unburned(
        dev: &DeviceAuthStore,
        pairing_id: &str,
        expected_devices: usize,
        ctx: &str,
    ) {
        let st = dev
            .cloud_bootstrap_status()
            .unwrap()
            .expect("cloud bootstrap offer present");
        assert_eq!(st.pairing_id, pairing_id, "{ctx}: pairing_id");
        assert_eq!(st.state, CloudBootstrapState::Active, "{ctx}: offer burned");
        assert_eq!(st.failed_attempts, 0, "{ctx}: failed_attempts bumped");
        let devices = dev.list_devices(None).unwrap();
        assert_eq!(devices.len(), expected_devices, "{ctx}: orphan device persisted");
        let raw: Value = serde_json::from_slice(&fs::read(dev.db_path()).unwrap()).unwrap();
        assert_eq!(
            raw["devices"].as_array().unwrap().len(),
            expected_devices,
            "{ctx}: persisted device count"
        );
        if expected_devices == 0 {
            assert!(raw["access_tokens"].as_array().unwrap().is_empty(), "{ctx}: access_tokens");
            assert!(raw["sessions"].as_array().unwrap().is_empty(), "{ctx}: sessions");
        }
    }

    async fn spawn_cloud_server(
        fb: &Arc<FaultBackend>,
        dev: &DeviceAuthStore,
        server_mu: bool,
        read_only: bool,
        grants: &[(&str, &str, AuthScope)],
    ) -> StoreHttpHandle {
        let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
        for &(tok, principal, scope) in grants {
            auth.insert(
                tok,
                TokenGrant::bearer(Principal::parse(principal).unwrap(), scope),
            )
            .unwrap();
        }
        let srv = StoreHttpServer::builder(Arc::clone(fb) as Arc<dyn StoreBackend>)
            .config(StoreHttpConfig {
                allow_remote: true,
                read_only,
                public_url: "https://imp.example.com".into(),
                trusted_proxies: vec!["127.0.0.1/32".parse::<IpCidr>().unwrap()],
                ..Default::default()
            })
            .server_auth(StoreServerAuth::with_secret([0x51u8; 32], None).with_multi_user(server_mu))
            .auth_backend(auth)
            .device_auth(dev.clone())
            .sse_catchup_poll_interval(Duration::from_secs(60))
            .build()
            .unwrap();
        fb.with_faults(|st| st.sync_meta_reads = 0);
        spawn_tcp(srv).await
    }

    async fn wait_for_initial_tailer(fb: &FaultBackend, http: &Client, base: &str) {
        let _ = http.get(format!("{base}/healthz")).send().await.unwrap();
        for _ in 0..200 {
            if fb.with_faults(|st| st.sync_meta_reads) >= 1 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("SSE tailer did not perform initial SyncMeta read");
    }

    async fn post_cloud(
        http: &Client,
        base: &str,
        endpoint: &str,
        code: &str,
        ip: &str,
    ) -> reqwest::Response {
        http.post(format!("{base}{endpoint}"))
            .header("Host", "imp.example.com")
            .header("X-Forwarded-Proto", "https")
            .header("X-Forwarded-For", ip)
            .header("Origin", "https://imp.example.com")
            .header("Sec-Fetch-Site", "same-origin")
            .json(&json!({ "code": code, "mode": "cloud_bootstrap" }))
            .send()
            .await
            .unwrap()
    }

    async fn assert_sanitized_500(resp: reqwest::Response, secret: &str, ctx: &str) {
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "{ctx}");
        let text = resp.text().await.unwrap();
        assert!(!text.contains(secret), "{ctx}: leaked secret: {text}");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["error"], "internal server error", "{ctx}");
    }

    async fn read_acl_epoch(http: &Client, base: &str, tok: &str) -> u64 {
        let resp = http
            .get(format!("{base}/api/push/delta?since=0&limit=1"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp.headers().get(header::ETAG).unwrap().to_str().unwrap();
        parse_weak_etag(etag).expect("parse weak etag").viewer_rev
    }

    fn mutate_cloud_offer(db_path: &Path, edit: impl FnOnce(&mut Value)) {
        let mut db: Value = serde_json::from_slice(&fs::read(db_path).unwrap()).unwrap();
        edit(&mut db["cloud_bootstrap"]);
        fs::write(db_path, serde_json::to_vec(&db).unwrap()).unwrap();
    }

    #[tokio::test]
    async fn cloud_bootstrap_rejects_revoked_roster_collision_and_mu_owner_without_burn() {
        let http = no_proxy_client();

        for endpoint in ENDPOINTS {
            // 0. Invalid token fails 401/423 and increments failed_attempts with 0 Store reads/writes.
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            let handle = spawn_cloud_server(&fb, &dev, false, false, &[]).await;
            let base = handle.base_url();
            wait_for_initial_tailer(&fb, &http, &base).await;

            let offer = mint_offer(&dev, "human:alice", false);
            let bad = flip_first_token_char(&offer.token);
            fb.reset_counts();
            for i in 1..=5u32 {
                let ip = format!("198.51.100.{i}");
                let resp = post_cloud(&http, &base, endpoint, &bad, &ip).await;
                let want = if i < 5 {
                    StatusCode::UNAUTHORIZED
                } else {
                    StatusCode::LOCKED
                };
                assert_eq!(resp.status(), want, "{endpoint} bad #{i}");
                let st = dev.cloud_bootstrap_status().unwrap().unwrap();
                assert_eq!(st.failed_attempts, i, "{endpoint} failed_attempts #{i}");
            }
            let (all_r, node_r, tbl_r) =
                fb.with_faults(|st| (st.all_reads, st.node_reads, st.table_reads));
            assert_eq!((all_r, node_r, tbl_r), (0, 0, 0), "{endpoint} invalid token read Store");
            assert_eq!(fb.write_count(), 0, "{endpoint} invalid token wrote Store");

            // Also verify non-human tampered offer principal is rejected 403 without burn.
            let tampered = mint_offer(&dev, "human:alice", false);
            mutate_cloud_offer(dev.db_path(), |o| o["principal"] = json!("agent:bot"));
            fb.reset_counts();
            let resp = post_cloud(&http, &base, endpoint, &tampered.token, "198.51.100.9").await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{endpoint} non-human");
            assert_offer_unburned(&dev, &tampered.pairing_id, 0, &format!("{endpoint} non-human"));
            assert_eq!(fb.write_count(), 0, "{endpoint} non-human writes");

            // (a) 4 revocation tags (canonical stored + raw padded/mixed-case) on named
            // human:alice and SingleUser human:owner leave offer Active and tags untouched.
            for principal in ["human:alice", "human:owner"] {
                let offer = mint_offer(&dev, principal, false);
                for (canon_tag, raw_tag) in REVOCATION_TAGS.into_iter().zip(RAW_REVOCATION_TAGS) {
                    put_node(&fb.inner, principal, &["actor", canon_tag], json!({ "keep": true }));
                    let before_tags = read_node(&fb.inner, principal).unwrap().tags;
                    fb.reset_counts();
                    let ctx = format!("{endpoint} {principal} {canon_tag}");
                    let resp =
                        post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.1").await;
                    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                    assert_offer_unburned(&dev, &offer.pairing_id, 0, &ctx);
                    assert_eq!(fb.write_count(), 0, "{ctx}: unexpected Store write");
                    assert_eq!(
                        read_node(&fb.inner, principal).unwrap().tags,
                        before_tags,
                        "{ctx}: tags overwritten"
                    );

                    fb.with_faults(|st| {
                        st.node_faults.insert(
                            principal.into(),
                            NodeFault::Override(make_node(principal, &[raw_tag], false)),
                        );
                    });
                    fb.reset_counts();
                    let raw_ctx = format!("{endpoint} {principal} raw {raw_tag:?}");
                    let resp =
                        post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.1").await;
                    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{raw_ctx}");
                    assert_offer_unburned(&dev, &offer.pairing_id, 0, &raw_ctx);
                    assert_eq!(fb.write_count(), 0, "{raw_ctx}: unexpected Store write");
                    fb.clear();
                    assert_eq!(
                        read_node(&fb.inner, principal).unwrap().tags,
                        before_tags,
                        "{raw_ctx}: tags overwritten"
                    );
                    delete_node(&fb.inner, principal);
                }
            }

            // (a2) Deleted human:* tombstone carrying all 4 revocation tags is treated as absent.
            for principal in ["human:owner", "human:alice"] {
                let t_dir = TempDir::new().unwrap();
                let t_dev = DeviceAuthStore::open(t_dir.path()).unwrap();
                let t_fb = FaultBackend::new();
                t_fb.with_faults(|st| {
                    st.node_faults.insert(
                        principal.into(),
                        NodeFault::Override(make_node(principal, &RAW_REVOCATION_TAGS, true)),
                    );
                });
                let t_h = spawn_cloud_server(&t_fb, &t_dev, false, false, &[]).await;
                let t_offer = mint_offer(&t_dev, principal, false);
                let resp =
                    post_cloud(&http, &t_h.base_url(), endpoint, &t_offer.token, "203.0.113.2")
                        .await;
                assert_eq!(resp.status(), StatusCode::OK, "{endpoint} tombstone {principal}");
                t_h.shutdown().await.unwrap();
            }

            // (d) agent:alice collision returns 409 on NodeVersion(agent:alice, 0) without burn.
            put_node(&fb.inner, "agent:alice", &["actor", "agent"], json!({}));
            let col_offer = mint_offer(&dev, "human:alice", false);
            let resp = post_cloud(&http, &base, endpoint, &col_offer.token, "203.0.113.3").await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "{endpoint} agent:alice collision");
            assert_offer_unburned(&dev, &col_offer.pairing_id, 0, &format!("{endpoint} collision"));
            assert!(!store_members_is_populated(&fb.inner).unwrap());
            delete_node(&fb.inner, "agent:alice");

            // (b) Existing store_members row for human:alice: suspended/revoked, non-owner, malformed.
            let alice_offer = mint_offer(&dev, "human:alice", false);
            for status in ["suspended", "revoked"] {
                upsert_member(&fb.inner, "human:alice", "owner", status);
                fb.reset_counts();
                let ctx = format!("{endpoint} status={status}");
                let resp =
                    post_cloud(&http, &base, endpoint, &alice_offer.token, "203.0.113.4").await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                assert_eq!(resp.json::<Value>().await.unwrap()["error"], "member_revoked", "{ctx}");
                assert_offer_unburned(&dev, &alice_offer.pairing_id, 0, &ctx);
                assert_eq!(fb.write_count(), 0, "{ctx}: writes");
            }
            for role in ["admin", "member", "guest"] {
                upsert_member(&fb.inner, "human:alice", role, "active");
                fb.reset_counts();
                let ctx = format!("{endpoint} role={role}");
                let resp =
                    post_cloud(&http, &base, endpoint, &alice_offer.token, "203.0.113.4").await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                assert_offer_unburned(&dev, &alice_offer.pairing_id, 0, &ctx);
                assert_eq!(fb.write_count(), 0, "{ctx}: writes");
            }
            upsert_member(&fb.inner, "human:alice", "owner", "active");
            let malformed = [
                (
                    "missing-role",
                    MemberPatch { role: Some(None), ..Default::default() },
                ),
                (
                    "non-text-role",
                    MemberPatch { role: Some(Some(SqlVal::Int(7))), ..Default::default() },
                ),
                (
                    "unknown-role",
                    MemberPatch {
                        role: Some(Some(SqlVal::Text("wizard".into()))),
                        ..Default::default()
                    },
                ),
                (
                    "unknown-role-revoked",
                    MemberPatch {
                        role: Some(Some(SqlVal::Text("wizard".into()))),
                        status: Some(Some(SqlVal::Text("revoked".into()))),
                        ..Default::default()
                    },
                ),
                (
                    "missing-status",
                    MemberPatch { status: Some(None), ..Default::default() },
                ),
                (
                    "non-text-status",
                    MemberPatch { status: Some(Some(SqlVal::Bool(true))), ..Default::default() },
                ),
                (
                    "unknown-status",
                    MemberPatch {
                        status: Some(Some(SqlVal::Text("paused".into()))),
                        ..Default::default()
                    },
                ),
            ];
            for (label, patch) in malformed {
                fb.clear();
                fb.with_faults(|st| {
                    st.member_patches.insert("human:alice".into(), patch);
                });
                let ctx = format!("{endpoint} malformed {label}");
                let resp =
                    post_cloud(&http, &base, endpoint, &alice_offer.token, "203.0.113.4").await;
                assert_sanitized_500(resp, "wizard", &ctx).await;
                assert_offer_unburned(&dev, &alice_offer.pairing_id, 0, &ctx);
                assert_eq!(fb.write_count(), 0, "{ctx}: writes");
            }
            fb.clear();

            // (c) Populated roster with human:alice rejects human:bob (403), while --add-device
            // for active unrevoked owner human:alice succeeds 200 with 0 duplicate writes.
            put_node(&fb.inner, "store:meta", &[], json!({ "profile": "shared" }));
            let bob_offer = mint_offer(&dev, "human:bob", false);
            fb.reset_counts();
            let resp = post_cloud(&http, &base, endpoint, &bob_offer.token, "203.0.113.5").await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{endpoint} populated bob");
            assert_offer_unburned(&dev, &bob_offer.pairing_id, 0, &format!("{endpoint} bob"));
            assert_eq!(fb.write_count(), 0, "{endpoint} bob writes");

            // Pair alice's first device, then --add-device for alice with 0 duplicate Store writes.
            let alice_first = mint_offer(&dev, "human:alice", false);
            fb.reset_counts();
            let r1 = post_cloud(&http, &base, endpoint, &alice_first.token, "203.0.113.6").await;
            assert_eq!(r1.status(), StatusCode::OK, "{endpoint} existing alice first");
            assert_eq!(fb.write_count(), 0, "{endpoint} existing alice first writes");
            let alice_add = mint_offer(&dev, "human:alice", true);
            fb.reset_counts();
            let r2 = post_cloud(&http, &base, endpoint, &alice_add.token, "203.0.113.6").await;
            assert_eq!(r2.status(), StatusCode::OK, "{endpoint} alice add-device");
            assert_eq!(fb.write_count(), 0, "{endpoint} alice add-device duplicate writes");
            assert_eq!(dev.list_devices(None).unwrap().len(), 2);
            handle.shutdown().await.unwrap();

            // (c2) Roster populated concurrently during ensure_table_spec rejects human:bob (403).
            let e_dir = TempDir::new().unwrap();
            let e_dev = DeviceAuthStore::open(e_dir.path()).unwrap();
            let e_fb = FaultBackend::new();
            e_fb.with_faults(|st| {
                st.on_ensure_table = Some(Box::new(|inner| {
                    upsert_member(inner, "human:alice", "owner", "active");
                }));
            });
            let e_h = spawn_cloud_server(&e_fb, &e_dev, false, false, &[]).await;
            let e_bob = mint_offer(&e_dev, "human:bob", false);
            let resp =
                post_cloud(&http, &e_h.base_url(), endpoint, &e_bob.token, "203.0.113.7").await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{endpoint} post-ensure bob");
            assert_offer_unburned(&e_dev, &e_bob.pairing_id, 0, &format!("{endpoint} post-ensure"));
            assert_eq!(e_fb.with_faults(|st| st.commits), 0, "{endpoint} post-ensure commits");
            e_h.shutdown().await.unwrap();

            // (e) human:owner, human:Alice, human:a--b rejected in MultiUser across all 3 triggers.
            for mode in ["server_mu", "store_meta", "store_members"] {
                let m_dir = TempDir::new().unwrap();
                let m_dev = DeviceAuthStore::open(m_dir.path()).unwrap();
                let m_fb = FaultBackend::new();
                let server_mu = mode == "server_mu";
                if mode == "store_meta" {
                    put_node(&m_fb.inner, "store:meta", &[], json!({ "tenancy": "multi_user" }));
                } else if mode == "store_members" {
                    upsert_member(&m_fb.inner, "human:alice", "owner", "active");
                }
                let m_h = spawn_cloud_server(&m_fb, &m_dev, server_mu, false, &[]).await;
                for bad_p in ["human:owner", "human:Alice", "human:a--b"] {
                    let off = mint_offer(&m_dev, bad_p, false);
                    m_fb.reset_counts();
                    let ctx = format!("{endpoint} {mode} {bad_p}");
                    let resp =
                        post_cloud(&http, &m_h.base_url(), endpoint, &off.token, "203.0.113.8")
                            .await;
                    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                    assert_eq!(
                        resp.json::<Value>().await.unwrap()["error"],
                        "principal is not permitted in MultiUser mode",
                        "{ctx}"
                    );
                    assert_offer_unburned(&m_dev, &off.pairing_id, 0, &ctx);
                    assert_eq!(m_fb.write_count(), 0, "{ctx}: writes");
                }
                m_h.shutdown().await.unwrap();
            }

            // (f) MAX_ACTIVE_DEVICES (256) fails 409 before any Store reads/writes.
            let c_dir = TempDir::new().unwrap();
            let c_dev = DeviceAuthStore::open(c_dir.path()).unwrap();
            let _ = c_dev
                .issue_direct_device_tokens(
                    "human:alice",
                    DeviceScope::Owner,
                    Some("seed"),
                    None,
                    None,
                    c_dev.instance_id(),
                )
                .unwrap();
            let c_offer = mint_offer(&c_dev, "human:alice", true);
            {
                let mut db: Value =
                    serde_json::from_slice(&fs::read(c_dev.db_path()).unwrap()).unwrap();
                let devs = db["devices"].as_array_mut().unwrap();
                let tmpl = devs[0].clone();
                for i in 1..256 {
                    let mut d = tmpl.clone();
                    d["device_id"] = json!(format!("dev_fill_{i}"));
                    devs.push(d);
                }
                fs::write(c_dev.db_path(), serde_json::to_vec(&db).unwrap()).unwrap();
            }
            let c_fb = FaultBackend::new();
            let c_h = spawn_cloud_server(&c_fb, &c_dev, false, false, &[]).await;
            wait_for_initial_tailer(&c_fb, &http, &c_h.base_url()).await;
            c_fb.reset_counts();
            let resp =
                post_cloud(&http, &c_h.base_url(), endpoint, &c_offer.token, "203.0.113.9").await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "{endpoint} max devices");
            assert_offer_unburned(&c_dev, &c_offer.pairing_id, 256, &format!("{endpoint} max dev"));
            assert_eq!(
                c_fb.with_faults(|st| (st.all_reads, st.commits, st.ensure_table_calls)),
                (0, 0, 0),
                "{endpoint} max devices touched Store"
            );
            c_h.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn cloud_bootstrap_concurrent_race_and_precondition_rereads() {
        let http = no_proxy_client();

        // 1. Two concurrent valid requests forced into commit simultaneously yield strictly
        // (200, 401 E_PAIR_CODE_USED) for both SingleUser human:owner and fresh named human:alice.
        for endpoint in ENDPOINTS {
            for principal in ["human:owner", "human:alice"] {
                let dir = TempDir::new().unwrap();
                let dev = DeviceAuthStore::open(dir.path()).unwrap();
                let fb = FaultBackend::new();
                let handle = spawn_cloud_server(&fb, &dev, false, false, &[]).await;
                let base = handle.base_url();
                // Rendezvous right after each caller's final pre-commit read (before
                // Store's serialized commit gate) so both enter commit_as without stalling.
                let gate = TimedPairGate::new();
                let gate_c = Arc::clone(&gate);
                fb.with_faults(|st| {
                    if principal == "human:owner" {
                        st.on_node_read_after = Some(Arc::new(move |id| {
                            if id == principal {
                                gate_c.wait_on_nth_for_two(2, Duration::from_secs(3));
                            }
                        }));
                    } else {
                        st.on_member_query_after = Some(Arc::new(move || {
                            gate_c.wait_on_nth_for_two(2, Duration::from_secs(3));
                        }));
                    }
                });
                let offer = mint_offer(&dev, principal, false);
                let (r1, r2) = tokio::join!(
                    post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.10"),
                    post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.10"),
                );
                let lose = match (r1.status(), r2.status()) {
                    (StatusCode::OK, StatusCode::UNAUTHORIZED) => r2,
                    (StatusCode::UNAUTHORIZED, StatusCode::OK) => r1,
                    other => panic!("{endpoint} {principal}: expected (200, 401), got {other:?}"),
                };
                assert_eq!(
                    lose.json::<Value>().await.unwrap()["code"],
                    "E_PAIR_CODE_USED",
                    "{endpoint} {principal}"
                );
                assert_eq!(dev.list_devices(None).unwrap().len(), 1);
                assert!(
                    fb.with_faults(|st| st.precondition_failures) >= 1,
                    "{endpoint} {principal}: both callers should race into Store commit"
                );
                if principal == "human:alice" {
                    assert_eq!(
                        read_node(&fb.inner, "store:meta").unwrap().body["profile"],
                        "shared"
                    );
                } else {
                    assert!(read_node(&fb.inner, "store:meta").is_none());
                }
                handle.shutdown().await.unwrap();
            }
        }

        // 2. Named human:alice populated by a peer during ensure_table_spec succeeds idempotently.
        {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            fb.with_faults(|st| {
                st.on_ensure_table = Some(Box::new(|inner| {
                    upsert_member(inner, "human:alice", "owner", "active");
                }));
            });
            let handle = spawn_cloud_server(&fb, &dev, false, false, &[]).await;
            let offer = mint_offer(&dev, "human:alice", false);
            let resp = post_cloud(
                &http,
                &handle.base_url(),
                "/api/auth/pair/web",
                &offer.token,
                "203.0.113.11",
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(read_node(&fb.inner, "store:meta").unwrap().body["profile"], "shared");
            handle.shutdown().await.unwrap();
        }

        // 3. SingleUser PreconditionFailed re-read: absent -> 409, revoked -> 403, live -> 200.
        for (case, want) in [
            ("absent", StatusCode::CONFLICT),
            ("revoked", StatusCode::FORBIDDEN),
            ("live", StatusCode::OK),
        ] {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            fb.with_faults(|st| {
                st.on_commit = Some(Arc::new(move |ops, inner| {
                    if !ops_touch_node(ops, "human:owner") {
                        return None;
                    }
                    match case {
                        "revoked" => put_node(inner, "human:owner", &["disabled"], json!({})),
                        "live" => put_node(inner, "human:owner", &["actor", "human"], json!({})),
                        _ => {}
                    }
                    Some(CommitError::PreconditionFailed("cas conflict".into()))
                }));
            });
            let handle = spawn_cloud_server(&fb, &dev, false, false, &[]).await;
            let offer = mint_offer(&dev, "human:owner", false);
            let resp = post_cloud(
                &http,
                &handle.base_url(),
                "/api/auth/pair/exchange",
                &offer.token,
                "203.0.113.12",
            )
            .await;
            assert_eq!(resp.status(), want, "single-user cas {case}");
            if want != StatusCode::OK {
                assert_offer_unburned(&dev, &offer.pairing_id, 0, &format!("su cas {case}"));
            }
            handle.shutdown().await.unwrap();
        }

        // 4. Named PreconditionFailed re-read: suspended/member/node-revoked/other -> 403,
        //    absent -> 409, active unrevoked owner -> 200 (completing set_multi_user).
        for (case, want, want_err) in [
            ("absent", StatusCode::CONFLICT, None),
            ("node-revoked-empty", StatusCode::FORBIDDEN, None),
            ("owner-node-revoked", StatusCode::FORBIDDEN, None),
            ("suspended", StatusCode::FORBIDDEN, Some("member_revoked")),
            ("member", StatusCode::FORBIDDEN, None),
            ("other-owner", StatusCode::FORBIDDEN, None),
            ("active-owner", StatusCode::OK, None),
        ] {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            fb.with_faults(|st| {
                st.on_commit = Some(Arc::new(move |ops, inner| {
                    if !ops_touch_members(ops) {
                        return None;
                    }
                    match case {
                        "node-revoked-empty" => {
                            put_node(inner, "human:alice", &["role:revoked"], json!({}));
                        }
                        "owner-node-revoked" => {
                            upsert_member(inner, "human:alice", "owner", "active");
                            put_node(inner, "human:alice", &["rbac:denied"], json!({}));
                        }
                        "suspended" => upsert_member(inner, "human:alice", "owner", "suspended"),
                        "member" => upsert_member(inner, "human:alice", "member", "active"),
                        "other-owner" => upsert_member(inner, "human:bob", "owner", "active"),
                        "active-owner" => upsert_member(inner, "human:alice", "owner", "active"),
                        _ => {}
                    }
                    Some(CommitError::PreconditionFailed("cas conflict".into()))
                }));
            });
            let handle = spawn_cloud_server(&fb, &dev, false, false, &[]).await;
            let offer = mint_offer(&dev, "human:alice", false);
            let resp = post_cloud(
                &http,
                &handle.base_url(),
                "/api/auth/pair/web",
                &offer.token,
                "203.0.113.13",
            )
            .await;
            assert_eq!(resp.status(), want, "named cas {case}");
            if let Some(msg) = want_err {
                assert_eq!(resp.json::<Value>().await.unwrap()["error"], msg, "named cas {case}");
            }
            if want == StatusCode::OK {
                assert_eq!(read_node(&fb.inner, "store:meta").unwrap().body["profile"], "shared");
            } else {
                assert_offer_unburned(&dev, &offer.pairing_id, 0, &format!("named cas {case}"));
            }
            handle.shutdown().await.unwrap();
        }

        // 5. set_multi_user(true) PreconditionFailed: accepted iff store:meta is now multi-user.
        for (flip_on_last, want) in [(false, StatusCode::CONFLICT), (true, StatusCode::OK)] {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            let meta_tries = Arc::new(AtomicUsize::new(0));
            let tries_c = Arc::clone(&meta_tries);
            fb.with_faults(|st| {
                st.on_commit = Some(Arc::new(move |ops, inner| {
                    if ops_touch_node(ops, "store:meta") {
                        let n = tries_c.fetch_add(1, Ordering::SeqCst) + 1;
                        if flip_on_last && n == 4 {
                            put_node(inner, "store:meta", &[], json!({ "profile": "shared" }));
                        }
                        return Some(CommitError::PreconditionFailed("meta cas".into()));
                    }
                    None
                }));
            });
            let handle = spawn_cloud_server(&fb, &dev, false, false, &[]).await;
            let offer = mint_offer(&dev, "human:alice", false);
            let resp = post_cloud(
                &http,
                &handle.base_url(),
                "/api/auth/pair/exchange",
                &offer.token,
                "203.0.113.14",
            )
            .await;
            assert_eq!(meta_tries.load(Ordering::SeqCst), 4, "flip={flip_on_last}");
            assert_eq!(resp.status(), want, "set_multi_user cas flip={flip_on_last}");
            if want != StatusCode::OK {
                assert_offer_unburned(&dev, &offer.pairing_id, 0, "set_multi_user cas 409");
            }
            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn cloud_bootstrap_transient_faults_acl_epoch_and_read_only() {
        let http = no_proxy_client();
        const SECRET: &str = "SECRET_BOOTSTRAP_BACKEND_ERR";

        // 1. Named human:alice transient faults on read, ensure_table_spec, commit_as, and
        //    set_multi_user(true) (verifying acl_epoch bumps on commit and on Ok(true) retry).
        for endpoint in ENDPOINTS {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let fb = FaultBackend::new();
            let handle = spawn_cloud_server(
                &fb,
                &dev,
                false,
                false,
                &[("tok-alice", "human:alice", AuthScope::Owner)],
            )
            .await;
            let base = handle.base_url();
            let offer = mint_offer(&dev, "human:alice", false);
            let epoch0 = read_acl_epoch(&http, &base, "tok-alice").await;

            type Inject = Box<dyn FnOnce(&mut FaultState)>;
            let pre_commit_faults: Vec<(&str, Inject)> = vec![
                (
                    "node-err",
                    Box::new(|st| {
                        st.node_faults.insert("human:alice".into(), NodeFault::Err(SECRET));
                    }),
                ),
                (
                    "node-unexpected",
                    Box::new(|st| {
                        st.node_faults.insert("human:alice".into(), NodeFault::Unexpected);
                    }),
                ),
                ("member-get", Box::new(|st| st.fail_member_get = Some(SECRET))),
                ("member-query", Box::new(|st| st.fail_member_query = Some(SECRET))),
                ("ensure-table", Box::new(|st| st.fail_ensure_table = Some(SECRET))),
                (
                    "commit-members",
                    Box::new(|st| {
                        st.on_commit = Some(Arc::new(|ops, _| {
                            ops_touch_members(ops).then(|| CommitError::Backend(SECRET.into()))
                        }));
                    }),
                ),
            ];
            for (label, inject) in pre_commit_faults {
                fb.clear();
                fb.with_faults(inject);
                let ctx = format!("{endpoint} {label}");
                let resp = post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.20").await;
                assert_sanitized_500(resp, SECRET, &ctx).await;
                assert_offer_unburned(&dev, &offer.pairing_id, 0, &ctx);
                assert!(!dev.has_active_owner_device().unwrap(), "{ctx}: owner paired");
            }
            fb.clear();
            assert_eq!(read_acl_epoch(&http, &base, "tok-alice").await, epoch0);

            // Fail set_multi_user(true) after store_members commit succeeds.
            fb.with_faults(|st| {
                st.on_commit = Some(Arc::new(|ops, _| {
                    ops_touch_node(ops, "store:meta").then(|| CommitError::Backend(SECRET.into()))
                }));
            });
            let ctx = format!("{endpoint} set_multi_user");
            let resp = post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.20").await;
            assert_sanitized_500(resp, SECRET, &ctx).await;
            assert_offer_unburned(&dev, &offer.pairing_id, 0, &ctx);
            assert!(store_members_is_populated(&fb.inner).unwrap(), "{ctx}: member committed");
            assert!(read_node(&fb.inner, "store:meta").is_none(), "{ctx}: meta not set yet");
            fb.clear();
            let epoch1 = read_acl_epoch(&http, &base, "tok-alice").await;
            assert_eq!(epoch1, epoch0 + 1, "{ctx}: acl_epoch bumped on commit");

            // Also fail store:meta read on the existing-row retry -> still 500 unburned.
            fb.with_faults(|st| {
                st.node_faults.insert("store:meta".into(), NodeFault::Err(SECRET));
            });
            let resp = post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.20").await;
            assert_sanitized_500(resp, SECRET, &format!("{endpoint} meta-read")).await;
            assert_offer_unburned(&dev, &offer.pairing_id, 0, &format!("{endpoint} meta-read"));

            // Clear fault and retry -> completes set_multi_user(true), bumps acl_epoch, returns 200.
            fb.clear();
            let ok = post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.20").await;
            assert_eq!(ok.status(), StatusCode::OK, "{endpoint} retry after set_multi_user");
            assert_eq!(read_node(&fb.inner, "store:meta").unwrap().body["profile"], "shared");
            let epoch2 = read_acl_epoch(&http, &base, "tok-alice").await;
            assert_eq!(epoch2, epoch1 + 1, "{ctx}: acl_epoch bumped on set_multi_user Ok(true)");
            assert_eq!(dev.list_devices(None).unwrap().len(), 1);
            handle.shutdown().await.unwrap();

            // 2. SingleUser human:owner transient read and commit faults return 500 unburned, then retry 200.
            let su_dir = TempDir::new().unwrap();
            let su_dev = DeviceAuthStore::open(su_dir.path()).unwrap();
            let su_fb = FaultBackend::new();
            let su_h = spawn_cloud_server(&su_fb, &su_dev, false, false, &[]).await;
            let su_base = su_h.base_url();
            let su_offer = mint_offer(&su_dev, "human:owner", false);
            let su_faults: Vec<(&str, Inject)> = vec![
                ("su-member-query", Box::new(|st| st.fail_member_query = Some(SECRET))),
                (
                    "su-meta-read",
                    Box::new(|st| {
                        st.node_faults.insert("store:meta".into(), NodeFault::Err(SECRET));
                    }),
                ),
                (
                    "su-node-read",
                    Box::new(|st| {
                        st.node_faults.insert("human:owner".into(), NodeFault::Err(SECRET));
                    }),
                ),
                (
                    "su-commit",
                    Box::new(|st| {
                        st.on_commit = Some(Arc::new(|ops, _| {
                            ops_touch_node(ops, "human:owner")
                                .then(|| CommitError::Backend(SECRET.into()))
                        }));
                    }),
                ),
            ];
            for (label, inject) in su_faults {
                su_fb.clear();
                su_fb.with_faults(inject);
                let ctx = format!("{endpoint} {label}");
                let resp =
                    post_cloud(&http, &su_base, endpoint, &su_offer.token, "203.0.113.21").await;
                assert_sanitized_500(resp, SECRET, &ctx).await;
                assert_offer_unburned(&su_dev, &su_offer.pairing_id, 0, &ctx);
            }
            su_fb.clear();
            let ok = post_cloud(&http, &su_base, endpoint, &su_offer.token, "203.0.113.21").await;
            assert_eq!(ok.status(), StatusCode::OK, "{endpoint} su retry");
            assert!(read_node(&su_fb.inner, "human:owner").is_some());
            su_h.shutdown().await.unwrap();

            // 3. read_only: true behavior (always 0 Store writes).
            let ro_dir = TempDir::new().unwrap();
            let ro_dev = DeviceAuthStore::open(ro_dir.path()).unwrap();
            let ro_fb = FaultBackend::new();
            let ro_h = spawn_cloud_server(&ro_fb, &ro_dev, false, true, &[]).await;
            let ro_base = ro_h.base_url();

            let ro_alice = mint_offer(&ro_dev, "human:alice", false);
            ro_fb.reset_counts();
            let r = post_cloud(&http, &ro_base, endpoint, &ro_alice.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{endpoint} ro unclaimed alice");
            assert_eq!(r.json::<Value>().await.unwrap()["error"], "store is read-only");
            assert_offer_unburned(&ro_dev, &ro_alice.pairing_id, 0, "ro unclaimed alice");
            assert_eq!(ro_fb.write_count(), 0);

            // Revoked SingleUser human:owner fails 403 on read_only.
            put_node(&ro_fb.inner, "human:owner", &["status:suspended"], json!({}));
            let ro_owner = mint_offer(&ro_dev, "human:owner", false);
            ro_fb.reset_counts();
            let r = post_cloud(&http, &ro_base, endpoint, &ro_owner.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{endpoint} ro revoked owner");
            assert_offer_unburned(&ro_dev, &ro_owner.pairing_id, 0, "ro revoked owner");
            assert_eq!(ro_fb.write_count(), 0);
            delete_node(&ro_fb.inner, "human:owner");

            // Unrevoked SingleUser human:owner succeeds 200 with 0 Store writes.
            ro_fb.reset_counts();
            let r = post_cloud(&http, &ro_base, endpoint, &ro_owner.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::OK, "{endpoint} ro unrevoked owner");
            assert_eq!(ro_fb.write_count(), 0);
            assert!(read_node(&ro_fb.inner, "human:owner").is_none());

            // MultiUser human:owner fails 403 on read_only.
            upsert_member(&ro_fb.inner, "human:alice", "owner", "active");
            let ro_mu_owner = mint_offer(&ro_dev, "human:owner", true);
            ro_fb.reset_counts();
            let r =
                post_cloud(&http, &ro_base, endpoint, &ro_mu_owner.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{endpoint} ro mu owner");
            assert_eq!(
                r.json::<Value>().await.unwrap()["error"],
                "principal is not permitted in MultiUser mode"
            );
            assert_offer_unburned(&ro_dev, &ro_mu_owner.pairing_id, 1, "ro mu owner");
            assert_eq!(ro_fb.write_count(), 0);

            // Revoked/non-owner/other-principal on read_only still fail 403; active owner alice 200.
            let ro_bob = mint_offer(&ro_dev, "human:bob", true);
            ro_fb.reset_counts();
            let r = post_cloud(&http, &ro_base, endpoint, &ro_bob.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{endpoint} ro bob");
            assert_offer_unburned(&ro_dev, &ro_bob.pairing_id, 1, "ro bob");
            assert_eq!(ro_fb.write_count(), 0);

            let ro_alice2 = mint_offer(&ro_dev, "human:alice", true);
            put_node(&ro_fb.inner, "human:alice", &["disabled"], json!({}));
            ro_fb.reset_counts();
            let r = post_cloud(&http, &ro_base, endpoint, &ro_alice2.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{endpoint} ro revoked alice");
            assert_offer_unburned(&ro_dev, &ro_alice2.pairing_id, 1, "ro revoked alice");
            assert_eq!(ro_fb.write_count(), 0);
            delete_node(&ro_fb.inner, "human:alice");

            // Active unrevoked owner alice succeeds 200 with 0 writes even without store:meta.
            ro_fb.reset_counts();
            let r = post_cloud(&http, &ro_base, endpoint, &ro_alice2.token, "203.0.113.22").await;
            assert_eq!(r.status(), StatusCode::OK, "{endpoint} ro active alice");
            assert_eq!(ro_fb.write_count(), 0);
            assert!(read_node(&ro_fb.inner, "store:meta").is_none());
            ro_h.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn cloud_bootstrap_callback_drops_locks_and_handles_offer_rotation() {
        let http = no_proxy_client();

        for endpoint in ENDPOINTS {
            let dir = TempDir::new().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let lock_path = dir.path().join(".devices.db.lock");
            let fb = FaultBackend::new();
            upsert_member(&fb.inner, "human:alice", "owner", "active");
            put_node(&fb.inner, "store:meta", &[], json!({ "profile": "shared" }));
            let handle = spawn_cloud_server(&fb, &dev, true, false, &[]).await;
            let base = handle.base_url();

            // 1. Mutex & exclusive flock are dropped during the Store callback, and offer is still
            //    Active with 0 devices persisted.
            let offer = mint_offer(&dev, "human:alice", false);
            let dev_h = dev.clone();
            let lock_h = lock_path.clone();
            let hook_ran = Arc::new(AtomicUsize::new(0));
            let ran_c = Arc::clone(&hook_ran);
            fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move |_| {
                    let st = dev_h.cloud_bootstrap_status().unwrap().unwrap();
                    assert_eq!(st.state, CloudBootstrapState::Active, "burned before callback");
                    assert!(dev_h.list_devices(None).unwrap().is_empty(), "device before callback");
                    let probe = OpenOptions::new().read(true).write(true).open(&lock_h).unwrap();
                    probe.try_lock().expect("exclusive flock must be released during callback");
                    drop(probe);
                    ran_c.fetch_add(1, Ordering::SeqCst);
                }));
            });
            let resp = tokio::time::timeout(
                Duration::from_secs(5),
                post_cloud(&http, &base, endpoint, &offer.token, "203.0.113.30"),
            )
            .await
            .expect("must not deadlock during callback");
            assert_eq!(resp.status(), StatusCode::OK, "{endpoint} lock-free");
            assert_eq!(hook_ran.load(Ordering::SeqCst), 1);

            // 2. Concurrent regenerate_cloud_bootstrap (new pairing_id + token) during callback:
            //    old request fails 401 without adding a device or bumping new offer failed_attempts.
            let old_offer = mint_offer(&dev, "human:alice", true);
            let dev_r = dev.clone();
            let rotated = Arc::new(Mutex::new(None));
            let rotated_c = Arc::clone(&rotated);
            fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move |_| {
                    let next = mint_offer(&dev_r, "human:alice", true);
                    *rotated_c.lock().unwrap() = Some(next);
                }));
            });
            let resp = post_cloud(&http, &base, endpoint, &old_offer.token, "203.0.113.31").await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{endpoint} rotated old token");
            let new_offer = rotated.lock().unwrap().take().expect("rotated offer");
            assert_offer_unburned(&dev, &new_offer.pairing_id, 1, &format!("{endpoint} rotated"));
            let ok_new =
                post_cloud(&http, &base, endpoint, &new_offer.token, "203.0.113.31").await;
            assert_eq!(ok_new.status(), StatusCode::OK, "{endpoint} rotated new token");

            // 3. Same-token pairing_id change triggers re-check (catches concurrent revocation).
            let id_offer = mint_offer(&dev, "human:alice", true);
            let db_p = dev.db_path().to_path_buf();
            fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move |inner| {
                    mutate_cloud_offer(&db_p, |o| o["pairing_id"] = json!("pair_rotated_same_tok"));
                    put_node(inner, "human:alice", &["disabled"], json!({}));
                }));
            });
            let resp = post_cloud(&http, &base, endpoint, &id_offer.token, "203.0.113.32").await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{endpoint} pairing_id re-check");
            assert_offer_unburned(
                &dev,
                "pair_rotated_same_tok",
                2,
                &format!("{endpoint} pairing_id re-check"),
            );
            delete_node(&fb.inner, "human:alice");

            // 4. Same-token principal swap to human:bob triggers re-check and rejects 403.
            let swap_offer = mint_offer(&dev, "human:alice", true);
            let db_p = dev.db_path().to_path_buf();
            fb.with_faults(|st| {
                st.on_member_get = Some(Box::new(move |_| {
                    mutate_cloud_offer(&db_p, |o| o["principal"] = json!("human:bob"));
                }));
            });
            let resp = post_cloud(&http, &base, endpoint, &swap_offer.token, "203.0.113.33").await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{endpoint} principal swap");
            assert_offer_unburned(&dev, &swap_offer.pairing_id, 2, &format!("{endpoint} swap"));

            // 5. Bounded retries: continuous pairing_id churn returns 409 without burning.
            let churn_offer = mint_offer(&dev, "human:alice", true);
            let db_p = dev.db_path().to_path_buf();
            let churn_n = Arc::new(AtomicUsize::new(0));
            let churn_c = Arc::clone(&churn_n);
            fb.with_faults(|st| {
                st.on_member_get_each = Some(Arc::new(move || {
                    let n = churn_c.fetch_add(1, Ordering::SeqCst) + 1;
                    mutate_cloud_offer(&db_p, |o| o["pairing_id"] = json!(format!("pair_churn_{n}")));
                }));
            });
            let resp = post_cloud(&http, &base, endpoint, &churn_offer.token, "203.0.113.34").await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "{endpoint} churn");
            assert_eq!(churn_n.load(Ordering::SeqCst), 4, "{endpoint} bounded at 4 checks");
            assert_offer_unburned(&dev, "pair_churn_4", 2, &format!("{endpoint} churn"));
            fb.clear();

            handle.shutdown().await.unwrap();
        }
    }

    const MODE_A_HOST: &str = "imp.tail.ts.net";
    const ALICE_IP: &str = "100.64.8.1";
    const BOB_IP: &str = "100.64.8.2";
    const CAROL_IP: &str = "100.64.8.3";
    const EVIL_IP: &str = "100.64.8.4";
    const NOT_ACTIVE_MEMBER_MSG: &str = "principal is not an active store member";

    fn mode_a_test_peers() -> HashMap<String, Value> {
        HashMap::from([
            (
                ALICE_IP.into(),
                json!({
                    "Node": { "ID": 1, "Tags": [] },
                    "UserProfile": { "ID": 101, "LoginName": "alice@example.com", "DisplayName": "Alice" }
                }),
            ),
            (
                BOB_IP.into(),
                json!({
                    "Node": { "ID": 2, "Tags": [] },
                    "UserProfile": { "ID": 102, "LoginName": "bob@example.com", "DisplayName": "Bob" }
                }),
            ),
            (
                CAROL_IP.into(),
                json!({
                    "Node": { "ID": 3, "Tags": [] },
                    "UserProfile": { "ID": 103, "LoginName": "carol@example.com", "DisplayName": "Carol" }
                }),
            ),
            (
                EVIL_IP.into(),
                json!({
                    "Node": { "ID": 4, "Tags": [] },
                    "UserProfile": { "ID": 104, "LoginName": "evil@other.example", "DisplayName": "Evil" }
                }),
            ),
        ])
    }

    fn upsert_bound_member(
        backend: &MemoryBackend,
        principal: &str,
        role: &str,
        status: &str,
        login: &str,
    ) {
        backend.ensure_table_spec(&full_members_spec()).unwrap();
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Text("tailscale".into())),
            ("external_sub".into(), SqlVal::Text(login.into())),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Text(principal.into())),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(1)),
        ]);
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values,
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn delete_member(backend: &MemoryBackend, principal: &str) {
        backend
            .commit(
                &[],
                &[CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }

    fn read_member_row(backend: &MemoryBackend, principal: &str) -> Option<RowData> {
        let req = StoreRead::TableGet {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
        };
        match backend
            .try_read_table_spec(&full_members_spec(), req)
            .unwrap()
        {
            None | Some(StoreReadResult::TableRow(None)) => None,
            Some(StoreReadResult::TableRow(Some(row))) => Some(row),
            other => panic!("unexpected store_members read: {other:?}"),
        }
    }

    struct ModeAServerOpts<'a> {
        serve_sock: &'a Path,
        ts_sock: &'a Path,
        uid: u32,
        auto_claim_owner: bool,
        owner_login: &'a str,
        read_only_users: Vec<String>,
        dev: Option<DeviceAuthStore>,
        server_mu: bool,
    }

    fn spawn_mode_a_unix(
        fb: &Arc<FaultBackend>,
        opts: ModeAServerOpts<'_>,
    ) -> impromptu_store_http::StoreHttpUnixHandle {
        let cfg = StoreHttpConfig {
            allow_remote: false,
            auth: AuthConfig {
                tailscale: TailscaleIdentityConfig {
                    identity_auth: true,
                    serve_socket: opts.serve_sock.display().to_string(),
                    tailscaled_socket: opts.ts_sock.display().to_string(),
                    expected_daemon_uid: Some(opts.uid),
                    auto_claim_owner: opts.auto_claim_owner,
                    owner_login: opts.owner_login.into(),
                    read_only_users: opts.read_only_users,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut builder = StoreHttpServer::builder(Arc::clone(fb) as Arc<dyn StoreBackend>)
            .config(cfg)
            .server_auth(
                StoreServerAuth::with_secret([0x68u8; 32], None).with_multi_user(opts.server_mu),
            );
        if let Some(dev) = opts.dev {
            builder = builder.device_auth(dev);
        }
        builder
            .build()
            .unwrap()
            .spawn_tailscale_unix(
                TailscaleServeUnixListener::bind(opts.serve_sock, opts.uid).unwrap(),
            )
            .unwrap()
    }

    async fn unix_get(sock: &Path, path: &str, ip: &str) -> RawHttpResp {
        send_raw_unix_http(
            sock,
            &format!(
                "GET {path} HTTP/1.1\r\nHost: {MODE_A_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await
    }

    async fn unix_post_json(sock: &Path, path: &str, ip: &str, payload: &Value) -> RawHttpResp {
        let body = payload.to_string();
        send_raw_unix_http(
            sock,
            &format!(
                "POST {path} HTTP/1.1\r\nHost: {MODE_A_HOST}\r\nOrigin: https://{MODE_A_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            ),
        )
        .await
    }

    fn assert_raw_sanitized_500(resp: &RawHttpResp, secret: &str, ctx: &str) {
        assert_eq!(resp.status, 500, "{ctx}: {}", resp.body);
        assert!(
            !resp.body.contains(secret),
            "{ctx}: leaked secret: {}",
            resp.body
        );
        assert_eq!(resp.json()["error"], "internal server error", "{ctx}");
    }

    #[tokio::test]
    async fn tailscale_mode_a_rejects_claim_on_populated_unpinned_roster_and_races() {
        let dir = TempDir::new().unwrap();
        let uid = current_uid();
        let ts_sock = dir.path().join("ts.sock");
        let mock = spawn_mock_tailscaled(
            &ts_sock,
            mode_a_test_peers(),
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let mut seq = 0usize;
        let mut next_sock = || {
            seq += 1;
            (
                dir.path().join(format!("s{seq}.sock")),
                dir.path().join(format!("a{seq}")),
            )
        };

        // Pre-ensure populated unpinned rosters without any active owner.
        let roster_cases: [(&str, &str, &str, Option<MemberPatch>); 9] = [
            ("suspended-owner", "owner", "suspended", None),
            ("revoked-owner", "owner", "revoked", None),
            ("active-admin", "admin", "active", None),
            ("active-member", "member", "active", None),
            ("active-guest", "guest", "active", None),
            ("malformed-role-text", "wizard", "active", None),
            ("malformed-status-text", "owner", "pending", None),
            (
                "malformed-role-int",
                "owner",
                "active",
                Some(MemberPatch {
                    role: Some(Some(SqlVal::Int(1))),
                    ..Default::default()
                }),
            ),
            (
                "malformed-status-null",
                "owner",
                "active",
                Some(MemberPatch {
                    status: Some(Some(SqlVal::Null)),
                    ..Default::default()
                }),
            ),
        ];
        for (auto_claim_owner, owner_login) in [(true, ""), (false, "alice@example.com")] {
            for (label, role, status, patch) in &roster_cases {
                let (sock, auth_dir) = next_sock();
                let fb = FaultBackend::new();
                upsert_member(&fb.inner, "human:bob", role, status);
                if let Some(p) = patch {
                    fb.with_faults(|st| {
                        st.member_patches.insert("human:bob".into(), p.clone());
                    });
                }
                let dev = DeviceAuthStore::open(&auth_dir).unwrap();
                let handle = spawn_mode_a_unix(
                    &fb,
                    ModeAServerOpts {
                        serve_sock: &sock,
                        ts_sock: &ts_sock,
                        uid,
                        auto_claim_owner,
                        owner_login,
                        read_only_users: Vec::new(),
                        dev: Some(dev.clone()),
                        server_mu: false,
                    },
                );
                for path in ["/", "/api/auth/status"] {
                    let ctx = format!("auto={auto_claim_owner} pin={owner_login} {label} {path}");
                    fb.reset_counts();
                    let resp = unix_get(&sock, path, ALICE_IP).await;
                    assert_eq!(resp.status, 403, "{ctx}: {}", resp.body);
                    assert_eq!(resp.json()["code"], "E_TAILSCALE_OWNER_MISMATCH", "{ctx}");
                    assert!(resp.set_cookies().is_empty(), "{ctx}: unexpected cookies");
                    let (ensures, commits) =
                        fb.with_faults(|st| (st.ensure_table_calls, st.commits));
                    assert_eq!(ensures, 0, "{ctx}: ensure_table_spec calls");
                    assert_eq!(commits, 0, "{ctx}: commits");
                    assert_eq!(read_tailscale_owner_pin(&fb.inner).unwrap(), None, "{ctx}");
                    assert!(dev.list_devices(None).unwrap().is_empty(), "{ctx}: devices");
                    assert!(read_member_row(&fb.inner, "human:alice").is_none(), "{ctx}");
                }
                handle.shutdown().await.unwrap();
            }

            // Already-bound active member in an unpinned ownerless roster is admitted as peer.
            let (sock, auth_dir) = next_sock();
            let fb = FaultBackend::new();
            upsert_bound_member(
                &fb.inner,
                "human:carol",
                "member",
                "active",
                "carol@example.com",
            );
            let dev = DeviceAuthStore::open(&auth_dir).unwrap();
            let handle = spawn_mode_a_unix(
                &fb,
                ModeAServerOpts {
                    serve_sock: &sock,
                    ts_sock: &ts_sock,
                    uid,
                    auto_claim_owner,
                    owner_login,
                    read_only_users: Vec::new(),
                    dev: Some(dev.clone()),
                    server_mu: false,
                },
            );
            let ctx = format!("bound-member auto={auto_claim_owner} pin={owner_login}");
            fb.reset_counts();
            let root = unix_get(&sock, "/", CAROL_IP).await;
            assert_eq!(root.status, 200, "{ctx} /: {}", root.body);
            assert!(root.set_cookies().is_empty(), "{ctx} / cookies");
            let status = unix_get(&sock, "/api/auth/status", CAROL_IP).await;
            assert_eq!(status.status, 200, "{ctx} status: {}", status.body);
            assert_eq!(status.json()["principal"], "human:carol", "{ctx}");
            assert_eq!(status.json()["scope"], "peer", "{ctx}");
            assert!(status.set_cookies().is_empty(), "{ctx} status cookies");
            assert_eq!(fb.write_count(), 0, "{ctx}: writes");
            assert_eq!(read_tailscale_owner_pin(&fb.inner).unwrap(), None, "{ctx}");
            assert!(dev.list_devices(None).unwrap().is_empty(), "{ctx}: devices");
            handle.shutdown().await.unwrap();
        }

        // Concurrent insertion during ensure_table_spec:
        // (1) distinct user (no pin, non-owner row) -> 403 E_TAILSCALE_OWNER_MISMATCH, 0 commits
        // (2) distinct user with valid pin -> 403 E_TAILSCALE_OWNER_MISMATCH, 0 commits
        // (3) same user with valid pin -> 200, 0 commits, 0 new cookies/devices
        // (4) corrupt pin -> 403, 0 commits
        // (5) same user bound member, absent pin -> 200 peer, 0 commits, 0 new cookies/devices
        for race in [
            "distinct-unpinned-member",
            "distinct-valid-pin",
            "same-valid-pin",
            "corrupt-pin",
            "same-unpinned-bound-member",
        ] {
            let (sock, auth_dir) = next_sock();
            let fb = FaultBackend::new();
            fb.with_faults(|st| {
                st.on_ensure_table = Some(Box::new(move |inner| match race {
                    "distinct-unpinned-member" => {
                        upsert_member(inner, "human:bob", "member", "active");
                    }
                    "distinct-valid-pin" => {
                        upsert_bound_member(
                            inner,
                            "human:bob",
                            "owner",
                            "active",
                            "bob@example.com",
                        );
                        put_node(
                            inner,
                            TAILSCALE_OWNER_PIN_NODE_ID,
                            &["system", "auth:tailscale_owner_pin"],
                            json!({
                                "owner_login": "bob@example.com",
                                "principal": "human:bob",
                                "claimed_at_ms": 1,
                            }),
                        );
                    }
                    "same-valid-pin" => {
                        upsert_bound_member(
                            inner,
                            "human:alice",
                            "owner",
                            "active",
                            "alice@example.com",
                        );
                        put_node(
                            inner,
                            TAILSCALE_OWNER_PIN_NODE_ID,
                            &["system", "auth:tailscale_owner_pin"],
                            json!({
                                "owner_login": "alice@example.com",
                                "principal": "human:alice",
                                "claimed_at_ms": 1,
                            }),
                        );
                    }
                    "corrupt-pin" => {
                        upsert_bound_member(
                            inner,
                            "human:alice",
                            "owner",
                            "active",
                            "alice@example.com",
                        );
                        put_node(
                            inner,
                            TAILSCALE_OWNER_PIN_NODE_ID,
                            &["system", "auth:tailscale_owner_pin"],
                            json!({ "owner_login": 42 }),
                        );
                    }
                    "same-unpinned-bound-member" => {
                        upsert_bound_member(
                            inner,
                            "human:alice",
                            "member",
                            "active",
                            "alice@example.com",
                        );
                    }
                    _ => unreachable!(),
                }));
            });
            let dev = DeviceAuthStore::open(&auth_dir).unwrap();
            let handle = spawn_mode_a_unix(
                &fb,
                ModeAServerOpts {
                    serve_sock: &sock,
                    ts_sock: &ts_sock,
                    uid,
                    auto_claim_owner: true,
                    owner_login: "",
                    read_only_users: Vec::new(),
                    dev: Some(dev.clone()),
                    server_mu: false,
                },
            );
            fb.reset_counts();
            let resp = unix_get(&sock, "/api/auth/status", ALICE_IP).await;
            let (ensures, commits) = fb.with_faults(|st| (st.ensure_table_calls, st.commits));
            assert_eq!(ensures, 1, "race {race}: ensure_table_spec");
            assert_eq!(commits, 0, "race {race}: commits");
            assert!(resp.set_cookies().is_empty(), "race {race}: cookies");
            assert!(dev.list_devices(None).unwrap().is_empty(), "race {race}: devices");
            match race {
                "distinct-unpinned-member" | "distinct-valid-pin" => {
                    assert_eq!(resp.status, 403, "race {race}: {}", resp.body);
                    assert_eq!(resp.json()["code"], "E_TAILSCALE_OWNER_MISMATCH", "{race}");
                }
                "same-valid-pin" => {
                    assert_eq!(resp.status, 200, "race {race}: {}", resp.body);
                    assert_eq!(resp.json()["principal"], "human:alice");
                    assert_eq!(resp.json()["scope"], "owner");
                }
                "corrupt-pin" => {
                    assert_eq!(resp.status, 403, "race {race}: {}", resp.body);
                    assert_eq!(resp.json()["code"], "E_PERMISSION_DENIED", "{race}");
                }
                "same-unpinned-bound-member" => {
                    assert_eq!(resp.status, 200, "race {race}: {}", resp.body);
                    assert_eq!(resp.json()["principal"], "human:alice");
                    assert_eq!(resp.json()["scope"], "peer");
                    assert_eq!(read_tailscale_owner_pin(&fb.inner).unwrap(), None);
                }
                _ => unreachable!(),
            }
            handle.shutdown().await.unwrap();
        }

        // Backend try_read_table_spec error returns sanitized 500 with 0 writes.
        let secret = "SECRET_BACKEND_DSN_9f8e7d";
        let (sock, auth_dir) = next_sock();
        let fb = FaultBackend::new();
        fb.with_faults(|st| st.fail_member_query = Some(secret));
        let dev = DeviceAuthStore::open(&auth_dir).unwrap();
        let handle = spawn_mode_a_unix(
            &fb,
            ModeAServerOpts {
                serve_sock: &sock,
                ts_sock: &ts_sock,
                uid,
                auto_claim_owner: true,
                owner_login: "",
                read_only_users: Vec::new(),
                dev: Some(dev.clone()),
                server_mu: false,
            },
        );
        for path in ["/", "/api/auth/status"] {
            fb.reset_counts();
            let resp = unix_get(&sock, path, ALICE_IP).await;
            assert_raw_sanitized_500(&resp, secret, &format!("query-err {path}"));
            assert!(resp.set_cookies().is_empty());
            assert_eq!(fb.write_count(), 0, "query-err {path}: writes");
            assert!(dev.list_devices(None).unwrap().is_empty());
        }
        handle.shutdown().await.unwrap();

        mock.abort();
    }

    #[tokio::test]
    async fn tailscale_mode_a_strict_invited_member_role_status_and_binding() {
        let dir = TempDir::new().unwrap();
        let uid = current_uid();
        let ts_sock = dir.path().join("ts.sock");
        let mock = spawn_mock_tailscaled(
            &ts_sock,
            mode_a_test_peers(),
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let mut seq = 0usize;
        let mut next_sock = || {
            seq += 1;
            (
                dir.path().join(format!("s{seq}.sock")),
                dir.path().join(format!("a{seq}")),
            )
        };

        let invalid_patches = [
            (
                "role-viewer",
                MemberPatch {
                    role: Some(Some(SqlVal::Text("viewer".into()))),
                    ..Default::default()
                },
            ),
            (
                "role-wizard",
                MemberPatch {
                    role: Some(Some(SqlVal::Text("wizard".into()))),
                    ..Default::default()
                },
            ),
            (
                "role-empty",
                MemberPatch {
                    role: Some(Some(SqlVal::Text(String::new()))),
                    ..Default::default()
                },
            ),
            (
                "role-null",
                MemberPatch {
                    role: Some(Some(SqlVal::Null)),
                    ..Default::default()
                },
            ),
            (
                "role-int",
                MemberPatch {
                    role: Some(Some(SqlVal::Int(1))),
                    ..Default::default()
                },
            ),
            (
                "role-missing",
                MemberPatch {
                    role: Some(None),
                    ..Default::default()
                },
            ),
            (
                "status-suspended",
                MemberPatch {
                    status: Some(Some(SqlVal::Text("suspended".into()))),
                    ..Default::default()
                },
            ),
            (
                "status-revoked",
                MemberPatch {
                    status: Some(Some(SqlVal::Text("revoked".into()))),
                    ..Default::default()
                },
            ),
            (
                "status-pending",
                MemberPatch {
                    status: Some(Some(SqlVal::Text("pending".into()))),
                    ..Default::default()
                },
            ),
            (
                "status-empty",
                MemberPatch {
                    status: Some(Some(SqlVal::Text(String::new()))),
                    ..Default::default()
                },
            ),
            (
                "status-int",
                MemberPatch {
                    status: Some(Some(SqlVal::Int(1))),
                    ..Default::default()
                },
            ),
            (
                "status-missing",
                MemberPatch {
                    status: Some(None),
                    ..Default::default()
                },
            ),
        ];

        for with_device_auth in [false, true] {
            let (sock, auth_dir) = next_sock();
            let fb = FaultBackend::new();
            let dev = with_device_auth.then(|| DeviceAuthStore::open(&auth_dir).unwrap());
            let handle = spawn_mode_a_unix(
                &fb,
                ModeAServerOpts {
                    serve_sock: &sock,
                    ts_sock: &ts_sock,
                    uid,
                    auto_claim_owner: true,
                    owner_login: "",
                    read_only_users: Vec::new(),
                    dev,
                    server_mu: false,
                },
            );
            let claim = unix_get(&sock, "/api/auth/status", ALICE_IP).await;
            assert_eq!(claim.status, 200, "claim: {}", claim.body);
            upsert_bound_member(&fb.inner, "human:bob", "member", "active", "bob@example.com");

            for path in ["/", "/pair", "/api/auth/status"] {
                let evil = unix_get(&sock, path, EVIL_IP).await;
                assert_eq!(evil.status, 403, "evil {path}: {}", evil.body);
                assert_eq!(evil.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");

                for (label, patch) in &invalid_patches {
                    fb.clear();
                    fb.with_faults(|st| {
                        st.member_patches.insert("human:bob".into(), patch.clone());
                    });
                    let ctx = format!("dev={with_device_auth} {path} {label}");
                    let resp = unix_get(&sock, path, BOB_IP).await;
                    assert_eq!(resp.status, 403, "{ctx}: {}", resp.body);
                    assert_eq!(resp.json(), evil.json(), "{ctx}: must match cross-domain 403");
                    assert_eq!(fb.write_count(), 0, "{ctx}: writes");
                }
            }
            handle.shutdown().await.unwrap();
        }

        // Unpinned owner row with malformed external_iss/external_sub fails closed with 0 commits
        // even when matching owner_login; valid (Null, Null) binds only when matching owner_login.
        let malformed_bindings = [
            (
                "iss-int",
                MemberPatch {
                    external_iss: Some(Some(SqlVal::Int(1))),
                    ..Default::default()
                },
            ),
            (
                "sub-int",
                MemberPatch {
                    external_sub: Some(Some(SqlVal::Int(1))),
                    ..Default::default()
                },
            ),
            (
                "both-int",
                MemberPatch {
                    external_iss: Some(Some(SqlVal::Int(1))),
                    external_sub: Some(Some(SqlVal::Int(1))),
                    ..Default::default()
                },
            ),
            (
                "both-empty-text",
                MemberPatch {
                    external_iss: Some(Some(SqlVal::Text(String::new()))),
                    external_sub: Some(Some(SqlVal::Text(String::new()))),
                    ..Default::default()
                },
            ),
            (
                "partial-iss-only",
                MemberPatch {
                    external_iss: Some(Some(SqlVal::Text("tailscale".into()))),
                    ..Default::default()
                },
            ),
        ];
        {
            let (sock, _) = next_sock();
            let fb = FaultBackend::new();
            upsert_member(&fb.inner, "human:alice", "owner", "active");
            let handle = spawn_mode_a_unix(
                &fb,
                ModeAServerOpts {
                    serve_sock: &sock,
                    ts_sock: &ts_sock,
                    uid,
                    auto_claim_owner: false,
                    owner_login: "alice@example.com",
                    read_only_users: Vec::new(),
                    dev: None,
                    server_mu: false,
                },
            );
            for (label, patch) in &malformed_bindings {
                fb.clear();
                fb.with_faults(|st| {
                    st.member_patches.insert("human:alice".into(), patch.clone());
                });
                for path in ["/", "/api/auth/status"] {
                    fb.reset_counts();
                    let resp = unix_get(&sock, path, ALICE_IP).await;
                    assert_eq!(resp.status, 403, "{label} {path}: {}", resp.body);
                    assert_eq!(resp.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
                    assert_eq!(fb.with_faults(|st| st.commits), 0, "{label} {path}: commits");
                }
            }
            // Valid (Null, Null) active owner matching owner_login binds and succeeds.
            fb.clear();
            let bound = unix_get(&sock, "/api/auth/status", ALICE_IP).await;
            assert_eq!(bound.status, 200, "bind owner: {}", bound.body);
            assert_eq!(bound.json()["principal"], "human:alice");
            assert_eq!(bound.json()["scope"], "owner");
            let row = read_member_row(&fb.inner, "human:alice").expect("alice row");
            assert_eq!(
                row.columns.get("external_iss"),
                Some(&SqlVal::Text("tailscale".into()))
            );
            assert_eq!(
                row.columns.get("external_sub"),
                Some(&SqlVal::Text("alice@example.com".into()))
            );
            handle.shutdown().await.unwrap();
        }
        {
            // Unbound owner with allow_unpinned_owner == false (auto_claim_owner, empty owner_login)
            // stays rejected with 0 commits.
            let (sock, _) = next_sock();
            let fb = FaultBackend::new();
            upsert_member(&fb.inner, "human:alice", "owner", "active");
            let handle = spawn_mode_a_unix(
                &fb,
                ModeAServerOpts {
                    serve_sock: &sock,
                    ts_sock: &ts_sock,
                    uid,
                    auto_claim_owner: true,
                    owner_login: "",
                    read_only_users: Vec::new(),
                    dev: None,
                    server_mu: false,
                },
            );
            fb.reset_counts();
            let denied = unix_get(&sock, "/api/auth/status", ALICE_IP).await;
            assert_eq!(denied.status, 403, "unbound owner: {}", denied.body);
            assert_eq!(denied.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
            assert_eq!(fb.with_faults(|st| st.commits), 0);
            handle.shutdown().await.unwrap();
        }

        // Valid bound active roles map to expected HTTP scope, admin can create invites
        // (not barred by has_peer_or_ro_ceiling), member/guest cannot, and read_only_users
        // clamps every role to read_only.
        for in_ro in [false, true] {
            let (sock, _) = next_sock();
            let fb = FaultBackend::new();
            let ro_users = if in_ro {
                vec!["bob@example.com".to_string()]
            } else {
                Vec::new()
            };
            let handle = spawn_mode_a_unix(
                &fb,
                ModeAServerOpts {
                    serve_sock: &sock,
                    ts_sock: &ts_sock,
                    uid,
                    auto_claim_owner: true,
                    owner_login: "",
                    read_only_users: ro_users,
                    dev: None,
                    server_mu: false,
                },
            );
            assert_eq!(unix_get(&sock, "/api/auth/status", ALICE_IP).await.status, 200);
            for (role, expected_scope) in [
                ("owner", "owner"),
                ("admin", "peer"),
                ("member", "peer"),
                ("guest", "read_only"),
                (" GUEST ", "read_only"),
            ] {
                upsert_bound_member(&fb.inner, "human:bob", role, "active", "bob@example.com");
                let want = if in_ro { "read_only" } else { expected_scope };
                let st = unix_get(&sock, "/api/auth/status", BOB_IP).await;
                assert_eq!(st.status, 200, "role={role} in_ro={in_ro}: {}", st.body);
                assert_eq!(st.json()["scope"], want, "role={role} in_ro={in_ro}");
                if !in_ro && role == "admin" {
                    let inv = unix_post_json(
                        &sock,
                        "/api/v1/invites",
                        BOB_IP,
                        &json!({ "role": "member", "bound_principal": "human:carol" }),
                    )
                    .await;
                    assert_eq!(inv.status, 200, "admin invite: {}", inv.body);
                } else if !in_ro && matches!(role, "member" | "guest") {
                    let inv = unix_post_json(
                        &sock,
                        "/api/v1/invites",
                        BOB_IP,
                        &json!({ "role": "member", "bound_principal": "human:carol" }),
                    )
                    .await;
                    assert_eq!(inv.status, 403, "{role} invite: {}", inv.body);
                }
            }
            handle.shutdown().await.unwrap();
        }

        mock.abort();
    }

    #[tokio::test]
    async fn tailscale_mode_a_verify_against_pin_checks_row_status_role_and_demotion() {
        let dir = TempDir::new().unwrap();
        let uid = current_uid();
        let ts_sock = dir.path().join("ts.sock");
        let mock = spawn_mock_tailscaled(
            &ts_sock,
            mode_a_test_peers(),
            Arc::new(AtomicUsize::new(0)),
            None,
        );
        let mut seq = 0usize;
        let mut next_sock = || {
            seq += 1;
            dir.path().join(format!("s{seq}.sock"))
        };

        // Deleted pinned owner row -> 403 NOT_ACTIVE_MEMBER_REASON on /, /pair, /api/auth/status.
        for meta_mu in [true, false] {
            for keep_other_member in [false, true] {
                let sock = next_sock();
                let fb = FaultBackend::new();
                let handle = spawn_mode_a_unix(
                    &fb,
                    ModeAServerOpts {
                        serve_sock: &sock,
                        ts_sock: &ts_sock,
                        uid,
                        auto_claim_owner: true,
                        owner_login: "",
                        read_only_users: Vec::new(),
                        dev: None,
                        server_mu: false,
                    },
                );
                assert_eq!(unix_get(&sock, "/api/auth/status", ALICE_IP).await.status, 200);
                if !meta_mu {
                    delete_node(&fb.inner, "store:meta");
                    assert!(read_node(&fb.inner, "store:meta").is_none());
                } else {
                    assert!(read_node(&fb.inner, "store:meta").is_some());
                }
                if keep_other_member {
                    upsert_member(&fb.inner, "human:carol", "owner", "active");
                }
                delete_member(&fb.inner, "human:alice");
                assert_eq!(
                    store_members_is_populated(&fb.inner),
                    Ok(keep_other_member)
                );
                for path in ["/", "/pair", "/api/auth/status"] {
                    let ctx = format!("meta_mu={meta_mu} keep_other={keep_other_member} {path}");
                    let resp = unix_get(&sock, path, ALICE_IP).await;
                    assert_eq!(resp.status, 403, "{ctx}: {}", resp.body);
                    assert_eq!(resp.json()["error"], NOT_ACTIVE_MEMBER_MSG, "{ctx}");
                }
                handle.shutdown().await.unwrap();
            }
        }

        // Inactive/malformed status -> 403 "member_revoked"; invalid role -> 403 "invalid store_members role".
        let sock = next_sock();
        let fb = FaultBackend::new();
        let handle = spawn_mode_a_unix(
            &fb,
            ModeAServerOpts {
                serve_sock: &sock,
                ts_sock: &ts_sock,
                uid,
                auto_claim_owner: true,
                owner_login: "",
                read_only_users: Vec::new(),
                dev: None,
                server_mu: false,
            },
        );
        assert_eq!(unix_get(&sock, "/api/auth/status", ALICE_IP).await.status, 200);

        for (label, status_val) in [
            ("suspended", Some(SqlVal::Text("suspended".into()))),
            ("revoked", Some(SqlVal::Text("revoked".into()))),
            ("pending", Some(SqlVal::Text("pending".into()))),
            ("empty", Some(SqlVal::Text(String::new()))),
            ("int", Some(SqlVal::Int(1))),
            ("null", Some(SqlVal::Null)),
            ("missing", None),
        ] {
            fb.clear();
            fb.with_faults(|st| {
                st.member_patches.insert(
                    "human:alice".into(),
                    MemberPatch {
                        status: Some(status_val),
                        ..Default::default()
                    },
                );
            });
            for path in ["/", "/pair", "/api/auth/status"] {
                let resp = unix_get(&sock, path, ALICE_IP).await;
                assert_eq!(resp.status, 403, "status={label} {path}: {}", resp.body);
                assert_eq!(resp.json()["error"], "member_revoked", "status={label} {path}");
            }
        }

        for (label, role_val) in [
            ("viewer", Some(SqlVal::Text("viewer".into()))),
            ("wizard", Some(SqlVal::Text("wizard".into()))),
            ("empty", Some(SqlVal::Text(String::new()))),
            ("int", Some(SqlVal::Int(1))),
            ("null", Some(SqlVal::Null)),
            ("missing", None),
        ] {
            fb.clear();
            fb.with_faults(|st| {
                st.member_patches.insert(
                    "human:alice".into(),
                    MemberPatch {
                        role: Some(role_val),
                        ..Default::default()
                    },
                );
            });
            for path in ["/", "/pair", "/api/auth/status"] {
                let resp = unix_get(&sock, path, ALICE_IP).await;
                assert_eq!(resp.status, 403, "role={label} {path}: {}", resp.body);
                assert_eq!(
                    resp.json()["error"],
                    "invalid store_members role",
                    "role={label} {path}"
                );
            }
        }

        // Demoted pinned owner gets matching HTTP scope (and admin can still create invites).
        fb.clear();
        for (role, expected_scope) in [
            ("admin", "peer"),
            ("member", "peer"),
            ("guest", "read_only"),
        ] {
            upsert_bound_member(&fb.inner, "human:alice", role, "active", "alice@example.com");
            let st = unix_get(&sock, "/api/auth/status", ALICE_IP).await;
            assert_eq!(st.status, 200, "demoted {role}: {}", st.body);
            assert_eq!(st.json()["scope"], expected_scope, "demoted {role}");
            if role == "admin" {
                let inv = unix_post_json(
                    &sock,
                    "/api/v1/invites",
                    ALICE_IP,
                    &json!({ "role": "member", "bound_principal": "human:bob" }),
                )
                .await;
                assert_eq!(inv.status, 200, "demoted admin invite: {}", inv.body);
            }
        }
        handle.shutdown().await.unwrap();

        // Pinned owner listed in read_only_users is clamped to read_only across every valid role.
        let ro_sock = next_sock();
        let ro_handle = spawn_mode_a_unix(
            &fb,
            ModeAServerOpts {
                serve_sock: &ro_sock,
                ts_sock: &ts_sock,
                uid,
                auto_claim_owner: true,
                owner_login: "",
                read_only_users: vec!["alice@example.com".into()],
                dev: None,
                server_mu: false,
            },
        );
        for role in ["owner", "admin", "member", "guest"] {
            upsert_bound_member(&fb.inner, "human:alice", role, "active", "alice@example.com");
            let st = unix_get(&ro_sock, "/api/auth/status", ALICE_IP).await;
            assert_eq!(st.status, 200, "ro {role}: {}", st.body);
            assert_eq!(st.json()["scope"], "read_only", "ro {role}");
        }
        ro_handle.shutdown().await.unwrap();

        mock.abort();
    }
}

mod tailscale_ambient_csrf_and_cors {
    use super::*;
    use impromptu_store::orm::SqlVal;
    use impromptu_store::{Caller, Store, StoreFileAction, StoreFileResult};
    use impromptu_store_http::{
        AuthScope, DigestTokenAuthBackend, Principal, PushConfig, ReadProjectionOpts, ReadRequest,
        TokenGrant,
    };
    use std::collections::{BTreeMap, BTreeSet};

    const ALLOWED_ORIGINS: [&str; 2] = ["https://app.example.com", "capacitor://localhost"];
    const TEST_RELAY_URL: &str = "https://relay.example.com/push";
    const TS_HOST: &str = "imp.tail.ts.net";
    const TS_ORIGIN: &str = "https://imp.tail.ts.net";

    fn header_val<'a>(resp: &'a RawHttpResp, name: &str) -> Option<&'a str> {
        resp.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn assert_no_cors(resp: &RawHttpResp, ctx: &str) {
        for name in [
            "access-control-allow-origin",
            "access-control-expose-headers",
            "access-control-allow-credentials",
        ] {
            assert!(
                header_val(resp, name).is_none(),
                "{ctx}: unexpected {name}={:?} (status={}, body={})",
                header_val(resp, name),
                resp.status,
                resp.body
            );
        }
    }

    fn assert_bearer_cors(resp: &RawHttpResp, origin: &str, ctx: &str) {
        assert_eq!(
            header_val(resp, "access-control-allow-origin"),
            Some(origin),
            "{ctx}: missing ACAO (status={}, body={})",
            resp.status,
            resp.body
        );
        assert!(
            header_val(resp, "access-control-expose-headers").is_some(),
            "{ctx}: missing ACEH"
        );
        assert!(
            header_val(resp, "access-control-allow-credentials").is_none(),
            "{ctx}: unexpected ACAC"
        );
    }

    fn assert_ambient_csrf_403(resp: &RawHttpResp, ctx: &str) {
        assert_eq!(resp.status, 403, "{ctx}: body={}", resp.body);
        assert_no_cors(resp, ctx);
        let body = resp.json();
        assert_eq!(body["code"], "E_PERMISSION_DENIED", "{ctx}: body={body}");
        let err = body["error"].as_str().unwrap_or_default();
        assert!(
            !err.to_ascii_lowercase().contains("cookie"),
            "{ctx}: must not mention cookie: {err}"
        );
        assert!(
            matches!(
                err,
                "cross-origin ambient auth request rejected"
                    | "missing Origin header for ambient auth request"
                    | "invalid Origin header"
                    | "missing or invalid Host header"
            ),
            "{ctx}: unexpected CSRF error: {err}"
        );
    }

    async fn send_raw_unix_bytes(sock: &Path, raw_req: &[u8]) -> RawHttpResp {
        let mut stream = UnixStream::connect(sock).await.expect("connect unix");
        stream.write_all(raw_req).await.expect("write unix");
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.expect("read unix");
        let raw = String::from_utf8_lossy(&buf);
        let (head, body) = raw.split_once("\r\n\r\n").expect("http header split");
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .expect("http status");
        let headers = lines
            .filter_map(|l| l.split_once(':'))
            .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
            .collect();
        RawHttpResp {
            status,
            headers,
            body: body.to_string(),
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn alice_bob_peers() -> HashMap<String, Value> {
        HashMap::from([
            (
                "100.64.9.1".into(),
                json!({
                    "Node": { "ID": 1, "Tags": [] },
                    "UserProfile": { "ID": 11, "LoginName": "alice@example.com", "DisplayName": "Alice" }
                }),
            ),
            (
                "100.64.9.2".into(),
                json!({
                    "Node": { "ID": 2, "Tags": [] },
                    "UserProfile": { "ID": 22, "LoginName": "bob@example.com", "DisplayName": "Bob" }
                }),
            ),
        ])
    }

    fn mode_a_cfg(serve_sock: &Path, ts_sock: &Path, uid: u32) -> StoreHttpConfig {
        StoreHttpConfig {
            allow_remote: false,
            auth: AuthConfig {
                tailscale: TailscaleIdentityConfig {
                    identity_auth: true,
                    serve_socket: serve_sock.display().to_string(),
                    tailscaled_socket: ts_sock.display().to_string(),
                    expected_daemon_uid: Some(uid),
                    auto_claim_owner: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn assert_unclaimed(
        backend: &MemoryBackend,
        dev: &DeviceAuthStore,
        whois_hits: &AtomicUsize,
        ctx: &str,
    ) {
        assert_eq!(
            read_tailscale_owner_pin(backend).unwrap(),
            None,
            "{ctx}: unexpected owner pin"
        );
        assert_eq!(
            store_members_is_populated(backend),
            Ok(false),
            "{ctx}: unexpected store_members row"
        );
        assert!(
            dev.list_devices(None).unwrap().is_empty(),
            "{ctx}: unexpected devices.db record"
        );
        if dev.db_path().exists() {
            let db: Value = serde_json::from_slice(&fs::read(dev.db_path()).unwrap()).unwrap();
            assert_eq!(db["devices"].as_array().unwrap().len(), 0, "{ctx}: devices");
            assert_eq!(
                db["sessions"].as_array().unwrap().len(),
                0,
                "{ctx}: sessions"
            );
            assert_eq!(
                db["pairings"].as_array().unwrap().len(),
                0,
                "{ctx}: pairings"
            );
        }
        assert_eq!(
            whois_hits.load(Ordering::SeqCst),
            0,
            "{ctx}: whois must not run before guard"
        );
    }

    fn read_member_status(backend: &MemoryBackend, principal: &str) -> Option<String> {
        let res = backend
            .read(StoreRead::TableGet {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
            })
            .unwrap();
        match res {
            StoreReadResult::TableRow(Some(row)) => match row.columns.get("status") {
                Some(SqlVal::Text(s)) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn node_exists(backend: &MemoryBackend, id: &str) -> bool {
        let res = backend.read(StoreRead::Node { id: id.into() }).unwrap();
        matches!(res, StoreReadResult::Node(Some(_)))
    }

    fn blob_exists(backend: &MemoryBackend, digest: &str) -> bool {
        matches!(
            backend
                .file_action(&format!("blobs/{digest}"), StoreFileAction::Exists)
                .unwrap(),
            StoreFileResult::Exists { exists: true }
        )
    }

    fn pairing_count(dev: &DeviceAuthStore) -> usize {
        if !dev.db_path().exists() {
            return 0;
        }
        let db: Value = serde_json::from_slice(&fs::read(dev.db_path()).unwrap()).unwrap();
        db["pairings"].as_array().unwrap().len()
    }

    #[tokio::test]
    async fn tailscale_unix_csrf_blocks_no_preflight_posts_and_withholds_cors() {
        let dir = TempDir::new().unwrap();
        let uid = current_uid();
        let ts_sock = dir.path().join("ts.sock");
        let serve_sock = dir.path().join("serve.sock");
        let hits = Arc::new(AtomicUsize::new(0));
        let mock = spawn_mock_tailscaled(&ts_sock, alice_bob_peers(), Arc::clone(&hits), None);

        let backend = Arc::new(MemoryBackend::new());
        let dev = DeviceAuthStore::open(&dir.path().join("auth")).unwrap();
        let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
        auth.insert(
            "tok-alice",
            TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
        )
        .unwrap();
        let secret = [0x73u8; 32];
        let srv = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
            .config(mode_a_cfg(&serve_sock, &ts_sock, uid))
            .cors_origin("https://app.example.com")
            .cors_origin(TS_ORIGIN)
            .push_config(PushConfig {
                enabled: true,
                allowed_relays: vec![TEST_RELAY_URL.into()],
                vapid_subject: None,
            })
            .auth_backend(auth)
            .device_auth(dev.clone())
            .server_auth(StoreServerAuth::with_secret(secret, None))
            .build()
            .unwrap();
        let unix_h = srv
            .clone()
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
            .unwrap();
        let tcp_h = spawn_tcp(srv).await;
        let http = no_proxy_client();
        let base = tcp_h.base_url();

        // Claim Mode A owner as alice@example.com over a headerless GET /api/auth/status.
        let claim = send_raw_unix_http(
            &serve_sock,
            "GET /api/auth/status HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(claim.status, 200, "claim body={}", claim.body);
        assert_eq!(claim.json()["principal"], "human:alice");
        assert_eq!(claim.json()["scope"], "owner");
        assert_eq!(claim.json()["transport"], "bearer");
        assert_no_cors(&claim, "claim");

        // HTTP/1.0 GET without Host, Origin, or Sec-Fetch-Site stays 200 and keeps transport="bearer".
        let no_host = send_raw_unix_http(
            &serve_sock,
            "GET /api/auth/status HTTP/1.0\r\nX-Forwarded-For: 100.64.9.1\r\n\r\n",
        )
        .await;
        assert_eq!(no_host.status, 200, "no_host body={}", no_host.body);
        assert_eq!(no_host.json()["transport"], "bearer");
        assert_no_cors(&no_host, "no_host");

        // Seed active member human:bob, scope proj-ts, and a live relay tab + SSE listener.
        let bob_vals = BTreeMap::from([
            ("principal".into(), SqlVal::Text("human:bob".into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text("member".into())),
            ("status".into(), SqlVal::Text("active".into())),
            ("invited_by".into(), SqlVal::Text("human:alice".into())),
            ("joined_at_ms".into(), SqlVal::Int(1)),
            ("updated_at_ms".into(), SqlVal::Int(1)),
        ]);
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    values: bob_vals,
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
        let store = Store::from_backend(Arc::clone(&backend) as Arc<dyn StoreBackend>);
        let scope_before = store
            .create_scope(&Caller::new("human:alice"), "proj-ts", "human:alice")
            .unwrap();
        let reg = http
            .post(format!("{base}/api/v1/relay/clients"))
            .bearer_auth("tok-alice")
            .json(&json!({ "tab_id": "tab-ts", "visible": true, "view": "/inbox" }))
            .send()
            .await
            .unwrap();
        assert_eq!(reg.status(), StatusCode::OK);
        let mut relay_sse = http
            .get(format!("{base}/api/v1/relay/events?tab_id=tab-ts"))
            .bearer_auth("tok-alice")
            .send()
            .await
            .unwrap();
        assert_eq!(relay_sse.status(), StatusCode::OK);

        let blob_payload = "csrf-tailscale-blob-payload";
        let blob_sha = sha256_hex(blob_payload.as_bytes());
        let push_body = json!({
            "id": "sub-csrf-ts",
            "transport": "relay",
            "relay_url": TEST_RELAY_URL,
            "relay_token": "csrf-relay-tok",
            "route_id": "csrf-route",
            "mode": "wake",
        })
        .to_string();
        let relay_body = json!({
            "tab_id": "tab-ts",
            "tool": "ui.click",
            "args": {},
            "timeout_ms": 50,
        })
        .to_string();

        let bad_cases: [(&str, &str); 15] = [
            ("evil-origin", "Origin: https://evil.example\r\n"),
            ("allowlisted-app-origin", "Origin: https://app.example.com\r\n"),
            ("capacitor-origin", "Origin: capacitor://localhost\r\n"),
            (
                "android-origin",
                "Origin: https://appassets.androidplatform.net\r\n",
            ),
            ("null-origin", "Origin: null\r\n"),
            (
                "dup-origin",
                "Origin: https://imp.tail.ts.net\r\nOrigin: https://imp.tail.ts.net\r\n",
            ),
            ("malformed-origin", "Origin: https://imp.tail.ts.net/path\r\n"),
            ("scheme-downgrade", "Origin: http://imp.tail.ts.net\r\n"),
            (
                "sfs-cross-site-matching-origin",
                "Origin: https://imp.tail.ts.net\r\nSec-Fetch-Site: cross-site\r\n",
            ),
            (
                "sfs-same-site-matching-origin",
                "Origin: https://imp.tail.ts.net\r\nSec-Fetch-Site: same-site\r\n",
            ),
            (
                "dup-sfs",
                "Origin: https://imp.tail.ts.net\r\nSec-Fetch-Site: same-origin\r\nSec-Fetch-Site: same-origin\r\n",
            ),
            (
                "malformed-sfs",
                "Origin: https://imp.tail.ts.net\r\nSec-Fetch-Site: bogus\r\n",
            ),
            (
                "sfs-same-origin-cross-origin",
                "Origin: https://evil.example\r\nSec-Fetch-Site: same-origin\r\n",
            ),
            ("sfs-none-no-origin", "Sec-Fetch-Site: none\r\n"),
            ("missing-both", ""),
        ];

        let targets: [(&str, Option<&str>, &str); 7] = [
            ("/api/v1/members/human:bob/revoke", None, ""),
            ("/api/v1/scopes/proj-ts/epoch", None, ""),
            ("/api/v1/relay/call", Some("text/plain"), &relay_body),
            ("/api/push/subscriptions", Some("text/plain"), &push_body),
            ("/api/v1/blobs", Some("text/plain"), blob_payload),
            ("/api/auth/pair/start", None, ""),
            ("/api/auth/pair/start", Some("text/plain"), "{}"),
        ];

        let hits_before = hits.load(Ordering::SeqCst);
        for (case_name, extra_hdrs) in bad_cases {
            for (path, ct, body) in targets {
                let ct_line = ct.map_or_else(String::new, |v| format!("Content-Type: {v}\r\n"));
                let req = format!(
                    "POST {path} HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra_hdrs}{ct_line}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let resp = send_raw_unix_http(&serve_sock, &req).await;
                assert_ambient_csrf_403(&resp, &format!("ts {case_name} {path}"));
            }
        }
        // Non-UTF-8 Sec-Fetch-Site is also rejected 403 with zero CORS headers and zero whois.
        let bad_utf8 = send_raw_unix_bytes(
            &serve_sock,
            b"POST /api/v1/members/human:bob/revoke HTTP/1.1\r\nHost: imp.tail.ts.net\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: https://app.example.com\r\nSec-Fetch-Site: \xff\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert_eq!(bad_utf8.status, 403, "bad_utf8 body={}", bad_utf8.body);
        assert_no_cors(&bad_utf8, "ts bad-utf8 sfs");
        assert_eq!(
            hits.load(Ordering::SeqCst),
            hits_before,
            "rejected ambient POSTs must not query whois"
        );

        // Zero side effects across all six endpoints.
        assert_eq!(
            read_member_status(backend.as_ref(), "human:bob").as_deref(),
            Some("active")
        );
        assert_eq!(
            store.get_scope("proj-ts").unwrap().unwrap().epoch,
            scope_before.epoch
        );
        assert!(!node_exists(backend.as_ref(), &format!("blob:{blob_sha}")));
        assert!(!blob_exists(backend.as_ref(), &blob_sha));
        assert_eq!(pairing_count(&dev), 0);
        let subs: Value = http
            .get(format!("{base}/api/push/subscriptions"))
            .bearer_auth("tok-alice")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(subs["subscriptions"], json!([]));
        let relay_chunk = tokio::time::timeout(Duration::from_millis(80), relay_sse.chunk()).await;
        if let Ok(Ok(Some(bytes))) = relay_chunk {
            let txt = String::from_utf8_lossy(&bytes);
            assert!(
                !txt.contains("ui.click"),
                "relay call leaked to SSE: {txt}"
            );
        }

        // Same-origin POSTs succeed (exact Origin, default :443, X-Forwarded-Host, Sec-Fetch-Site: same-origin).
        let read_body = serde_json::to_string(&ReadRequest::Read {
            read: StoreRead::HeadSeq,
            opts: ReadProjectionOpts::default(),
        })
        .unwrap();
        for (label, extra) in [
            ("exact-origin", "Origin: https://imp.tail.ts.net\r\n"),
            ("default-443", "Origin: https://imp.tail.ts.net:443\r\n"),
            (
                "xfh",
                "X-Forwarded-Host: edge.tail.ts.net:443\r\nOrigin: https://edge.tail.ts.net\r\n",
            ),
            ("sfs-same-origin", "Sec-Fetch-Site: same-origin\r\n"),
        ] {
            let req = format!(
                "POST /api/v1/read HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{read_body}",
                read_body.len()
            );
            let resp = send_raw_unix_http(&serve_sock, &req).await;
            assert_eq!(resp.status, 200, "ts ok {label}: {}", resp.body);
            // Even though TS_ORIGIN is in cors_origins, ambient responses withhold CORS headers.
            assert_no_cors(&resp, &format!("ts ok {label}"));
        }

        // Already-claimed GET/HEAD and GET / withhold CORS (even when TS_ORIGIN is allowlisted).
        for origin in ALLOWED_ORIGINS {
            let g = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "GET /api/auth/status HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            assert_ambient_csrf_403(&g, &format!("ts claimed GET {origin}"));

            let h = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "HEAD /api/auth/status HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(h.status, 403, "ts claimed HEAD {origin}");
            assert_no_cors(&h, &format!("ts claimed HEAD {origin}"));

            // Public GET /api/hello and OPTIONS preflight retain ACAO for allowed origins.
            let hello = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "GET /api/hello HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(hello.status, 200, "hello {origin}: {}", hello.body);
            assert_bearer_cors(&hello, origin, &format!("ts hello {origin}"));

            let preflight = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "OPTIONS /api/v1/read HTTP/1.1\r\nHost: {TS_HOST}\r\nOrigin: {origin}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: authorization, content-type\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(preflight.status, 204, "preflight {origin}");
            assert_eq!(
                header_val(&preflight, "access-control-allow-origin"),
                Some(origin)
            );
            assert!(header_val(&preflight, "access-control-allow-credentials").is_none());
        }
        let same_origin_get = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET /api/auth/status HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: {TS_ORIGIN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(same_origin_get.status, 200);
        assert!(same_origin_get.set_cookies().is_empty());
        assert_no_cors(&same_origin_get, "ts same-origin allowlisted GET 200");

        let same_origin_root = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET / HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: {TS_ORIGIN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(same_origin_root.status, 200);
        assert!(same_origin_root.set_cookies().is_empty());
        assert_no_cors(&same_origin_root, "ts same-origin allowlisted GET / 200");

        let mismatch_root = send_raw_unix_http(
            &serve_sock,
            &format!(
                "GET / HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.2\r\nOrigin: {TS_ORIGIN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(mismatch_root.status, 403);
        assert_eq!(mismatch_root.json()["code"], "E_TAILSCALE_OWNER_MISMATCH");
        assert_no_cors(&mismatch_root, "ts GET / 403 owner mismatch");

        // Explicit Bearer (including st1.* ScopeToken) over Tailscale Unix socket keeps
        // Origin-less POST and receives ACAO/ACEH for allowed origins.
        let scopes = BTreeSet::from(["proj-ts".to_string()]);
        let scope_tok = store
            .mint_scope_token(
                &secret,
                "human:alice",
                scopes.clone(),
                scopes,
                store.now_ms() + 60_000,
            )
            .unwrap();
        for (label, tok) in [("bearer", "tok-alice"), ("scope-token", scope_tok.as_str())] {
            let no_origin = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "POST /api/v1/read HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nAuthorization: Bearer {tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{read_body}",
                    read_body.len()
                ),
            )
            .await;
            assert_eq!(no_origin.status, 200, "ts {label} no-origin: {}", no_origin.body);

            for origin in ALLOWED_ORIGINS {
                let cors_post = send_raw_unix_http(
                    &serve_sock,
                    &format!(
                        "POST /api/v1/read HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nAuthorization: Bearer {tok}\r\nOrigin: {origin}\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{read_body}",
                        read_body.len()
                    ),
                )
                .await;
                assert_eq!(cors_post.status, 200, "ts {label} {origin}: {}", cors_post.body);
                assert_bearer_cors(&cors_post, origin, &format!("ts {label} {origin}"));
            }
            let retired_android = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "POST /api/v1/read HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nAuthorization: Bearer {tok}\r\nOrigin: https://appassets.androidplatform.net\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{read_body}",
                    read_body.len()
                ),
            )
            .await;
            assert_no_cors(&retired_android, &format!("ts {label} retired android origin"));
        }

        // Tailscale identity_auth = false keeps 401 with ACAO for allowed origins.
        let off_sock = dir.path().join("off.sock");
        let off_cfg = StoreHttpConfig {
            auth: AuthConfig {
                tailscale: TailscaleIdentityConfig {
                    identity_auth: false,
                    expected_daemon_uid: Some(uid),
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let off_h = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
            .config(off_cfg)
            .cors_origin("https://app.example.com")
            .build()
            .unwrap()
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&off_sock, uid).unwrap())
            .unwrap();
        for origin in ALLOWED_ORIGINS {
            let r = send_raw_unix_http(
                &off_sock,
                &format!(
                    "GET /api/auth/status HTTP/1.1\r\nHost: {TS_HOST}\r\nOrigin: {origin}\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(r.status, 401, "identity_auth=false {origin}");
            assert_bearer_cors(&r, origin, &format!("identity_auth=false {origin}"));
        }

        off_h.shutdown().await.unwrap();
        unix_h.shutdown().await.unwrap();
        tcp_h.shutdown().await.unwrap();
        mock.abort();
    }

    #[tokio::test]
    async fn tailscale_mode_a_pre_claim_guards_api_and_landing_routes() {
        let dir = TempDir::new().unwrap();
        let uid = current_uid();
        let ts_sock = dir.path().join("ts.sock");
        let serve_sock = dir.path().join("serve.sock");
        let hits = Arc::new(AtomicUsize::new(0));
        let mock = spawn_mock_tailscaled(&ts_sock, alice_bob_peers(), Arc::clone(&hits), None);

        let backend = Arc::new(MemoryBackend::new());
        let dev = DeviceAuthStore::open(&dir.path().join("auth")).unwrap();
        let mut cfg = mode_a_cfg(&serve_sock, &ts_sock, uid);
        // Allow `/pair` past the outer Funnel path filter so the landing handler's own
        // Funnel 403 guard is also exercised directly on prefetch requests.
        cfg.allow_funnel = true;
        cfg.funnel_allow_paths = vec!["/pair".into()];
        let h = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
            .config(cfg)
            .cors_origin("https://app.example.com")
            .cors_origin(TS_ORIGIN)
            .device_auth(dev.clone())
            .server_auth(StoreServerAuth::with_secret([0x74u8; 32], None))
            .build()
            .unwrap()
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
            .unwrap();

        // Unclaimed POST /api/v1/blobs and cross-origin/cross-site GET/HEAD /api/auth/status.
        let blob_body = "preclaim-blob";
        let blob_sha = sha256_hex(blob_body.as_bytes());
        for (label, extra) in [
            ("post-missing-origin", ""),
            ("post-evil", "Origin: https://evil.example\r\n"),
            ("post-capacitor", "Origin: capacitor://localhost\r\n"),
            ("post-app", "Origin: https://app.example.com\r\n"),
            ("post-cross-site", "Sec-Fetch-Site: cross-site\r\n"),
        ] {
            let r = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "POST /api/v1/blobs HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{blob_body}",
                    blob_body.len()
                ),
            )
            .await;
            assert_ambient_csrf_403(&r, label);
            assert!(r.set_cookies().is_empty(), "{label}: unexpected Set-Cookie");
            assert_unclaimed(backend.as_ref(), &dev, &hits, label);
        }
        assert!(!node_exists(backend.as_ref(), &format!("blob:{blob_sha}")));

        for (label, extra) in [
            ("evil", "Origin: https://evil.example\r\n"),
            ("app", "Origin: https://app.example.com\r\n"),
            ("capacitor", "Origin: capacitor://localhost\r\n"),
            ("android", "Origin: https://appassets.androidplatform.net\r\n"),
            ("cross-site", "Sec-Fetch-Site: cross-site\r\n"),
            ("same-site", "Sec-Fetch-Site: same-site\r\n"),
            ("dup-sfs", "Sec-Fetch-Site: none\r\nSec-Fetch-Site: none\r\n"),
            ("malformed-origin", "Origin: not-a-url\r\n"),
        ] {
            let g = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "GET /api/auth/status HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Connection: close\r\n\r\n"
                ),
            )
            .await;
            assert_ambient_csrf_403(&g, &format!("preclaim GET {label}"));
            assert!(g.set_cookies().is_empty());
            assert_unclaimed(backend.as_ref(), &dev, &hits, &format!("preclaim GET {label}"));

            let hd = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "HEAD /api/auth/status HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Connection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(hd.status, 403, "preclaim HEAD {label}");
            assert_no_cors(&hd, &format!("preclaim HEAD {label}"));
            assert!(hd.set_cookies().is_empty());
            assert_unclaimed(backend.as_ref(), &dev, &hits, &format!("preclaim HEAD {label}"));
        }

        // Landing GET / and GET /pair: reject subresources, malformed/cross-origin Origin,
        // and Origin paired with cross-site/same-site Sec-Fetch-Site.
        let bad_landing: [(&str, &str); 18] = [
            (
                "cs-no-cors-img",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: image\r\n",
            ),
            (
                "cs-cors-empty",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: cors\r\nSec-Fetch-Dest: empty\r\n",
            ),
            (
                "cs-nav-iframe",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: iframe\r\n",
            ),
            (
                "cs-no-cors-doc",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "ss-cors-doc",
                "Sec-Fetch-Site: same-site\r\nSec-Fetch-Mode: cors\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "ss-nav-iframe",
                "Sec-Fetch-Site: same-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: iframe\r\n",
            ),
            (
                "cs-missing-mode",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "cs-missing-dest",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\n",
            ),
            (
                "cs-dup-mode",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "cs-dup-dest",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "cs-dup-sfs",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n",
            ),
            ("origin-evil", "Origin: https://evil.example\r\n"),
            ("origin-app", "Origin: https://app.example.com\r\n"),
            ("origin-capacitor", "Origin: capacitor://localhost\r\n"),
            (
                "origin-android",
                "Origin: https://appassets.androidplatform.net\r\n",
            ),
            ("origin-malformed", "Origin: null\r\n"),
            (
                "cs-nav-with-same-origin",
                "Origin: https://imp.tail.ts.net\r\nSec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "cs-nav-with-app-origin",
                "Origin: https://app.example.com\r\nSec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n",
            ),
        ];
        for path in ["/", "/pair"] {
            for (label, extra) in bad_landing {
                let ctx = format!("GET {path} {label}");
                let r = send_raw_unix_http(
                    &serve_sock,
                    &format!(
                        "GET {path} HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Connection: close\r\n\r\n"
                    ),
                )
                .await;
                assert_ambient_csrf_403(&r, &ctx);
                assert!(r.set_cookies().is_empty(), "{ctx}: unexpected Set-Cookie");
                assert_unclaimed(backend.as_ref(), &dev, &hits, &ctx);
            }

            // Prefetch skips claiming (0 claim, 0 Set-Cookie, 0 ACAO even with allowlisted TS_ORIGIN).
            for (label, extra) in [
                (
                    "prefetch-same-origin",
                    "Origin: https://imp.tail.ts.net\r\nSec-Fetch-Site: same-origin\r\nSec-Purpose: prefetch\r\n",
                ),
                (
                    "prefetch-top-level",
                    "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\nSec-Purpose: prefetch\r\n",
                ),
            ] {
                let ctx = format!("GET {path} {label}");
                let r = send_raw_unix_http(
                    &serve_sock,
                    &format!(
                        "GET {path} HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Connection: close\r\n\r\n"
                    ),
                )
                .await;
                assert_eq!(r.status, 200, "{ctx}: body={}", r.body);
                assert!(r.set_cookies().is_empty(), "{ctx}: unexpected Set-Cookie");
                assert_no_cors(&r, &ctx);
                assert_unclaimed(backend.as_ref(), &dev, &hits, &ctx);
            }

            // Funnel header stays 403 even on prefetch (and withholds CORS on `/pair`).
            let funnel = send_raw_unix_http(
                &serve_sock,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: https://app.example.com\r\nSec-Purpose: prefetch\r\nTailscale-Funnel-Request: ?1\r\nConnection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(funnel.status, 403, "funnel GET {path}: {}", funnel.body);
            assert_eq!(
                funnel.json()["error"],
                "Tailscale Funnel requests are not accepted",
                "funnel GET {path}: {}",
                funnel.body
            );
            assert_no_cors(&funnel, &format!("funnel GET {path}"));
            assert!(funnel.set_cookies().is_empty());
            assert_unclaimed(backend.as_ref(), &dev, &hits, &format!("funnel GET {path}"));
        }
        h.shutdown().await.unwrap();

        // Also check GET / 200 without device_auth (no Set-Cookie) withholds ACAO.
        let nodev_sock = dir.path().join("nodev.sock");
        let nodev_h = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
            .config(mode_a_cfg(&nodev_sock, &ts_sock, uid))
            .cors_origin(TS_ORIGIN)
            .server_auth(StoreServerAuth::with_secret([0x75u8; 32], None))
            .build()
            .unwrap()
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&nodev_sock, uid).unwrap())
            .unwrap();
        let nodev_r = send_raw_unix_http(
            &nodev_sock,
            &format!(
                "GET / HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\nOrigin: {TS_ORIGIN}\r\nConnection: close\r\n\r\n"
            ),
        )
        .await;
        assert_eq!(nodev_r.status, 200, "nodev GET /: {}", nodev_r.body);
        assert!(nodev_r.set_cookies().is_empty());
        assert_no_cors(&nodev_r, "nodev GET / 200");
        nodev_h.shutdown().await.unwrap();

        // Allowed landing visits still claim cleanly.
        let allowed_claims = [
            ("headerless", "/", ""),
            ("sfs-none", "/", "Sec-Fetch-Site: none\r\n"),
            ("sfs-same-origin", "/", "Sec-Fetch-Site: same-origin\r\n"),
            (
                "cs-top-level-nav",
                "/",
                "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n",
            ),
            (
                "ss-top-level-nav",
                "/pair",
                "Sec-Fetch-Site: same-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n",
            ),
        ];
        for (idx, (label, path, extra)) in allowed_claims.into_iter().enumerate() {
            let sock = dir.path().join(format!("ok-{idx}.sock"));
            let be = Arc::new(MemoryBackend::new());
            let dv = DeviceAuthStore::open(&dir.path().join(format!("ok-auth-{idx}"))).unwrap();
            let ok_h = StoreHttpServer::builder(Arc::clone(&be) as Arc<dyn StoreBackend>)
                .config(mode_a_cfg(&sock, &ts_sock, uid))
                .cors_origin("https://app.example.com")
                .device_auth(dv.clone())
                .server_auth(StoreServerAuth::with_secret([0x76u8; 32], None))
                .build()
                .unwrap()
                .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&sock, uid).unwrap())
                .unwrap();
            let r = send_raw_unix_http(
                &sock,
                &format!(
                    "GET {path} HTTP/1.1\r\nHost: {TS_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.9.1\r\n{extra}Connection: close\r\n\r\n"
                ),
            )
            .await;
            assert_eq!(r.status, 200, "claim {label}: {}", r.body);
            assert_eq!(r.set_cookies().len(), 2, "claim {label}: cookies");
            assert_no_cors(&r, &format!("claim {label}"));
            let pin = read_tailscale_owner_pin(be.as_ref())
                .unwrap()
                .expect("owner pin");
            assert_eq!(pin.owner_login, "alice@example.com", "claim {label}");
            assert_eq!(dv.list_devices(None).unwrap().len(), 1, "claim {label}");
            ok_h.shutdown().await.unwrap();
        }

        mock.abort();
    }
}

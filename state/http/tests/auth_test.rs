//! Integration tests for fail-closed auth, principal binding, RBAC/ACL error
//! sanitization, CORS/CSRF, discovery `HelloResponse` v2, commit hooks, blobs,
//! fenced leases, 2-phase ops, tables/ensure, scratch, admin, and manifest
//! parity.

use async_trait::async_trait;
use impromptu_core::StateFn;
use impromptu_store::{
    mint_store_auth_token, Caller, ColSpec, ColType, CommitError, CommitNormalizeContext,
    CommitNormalizer, CommitOp, CommitValidateContext, CommitValidator, GraphSchemaProvider,
    GraphSchemaRegistry, MemoryBackend, Node, NodeKind, NodeSchema, OpCompletion, OpStatusKind,
    OpStatusRecord, PipelineFut, Precondition, ReadAuthContext, ReadAuthorizer,
    ScratchCommitRequest, Store, StoreBackend, StoreExportRequest, StoreFileAction, StoreRead,
    StoreReadFn, StoreServerAuth, TableSpec, OMITTED_ACTOR,
};
use impromptu_store_http::{
    AuthScope, CommitRequest, DigestTokenAuthBackend, HelloResponse, HmacTokenAuthBackend,
    LeaseResponse, OpRenewHandler, Principal, PrincipalKind, ReadProjectionOpts, ReadRequest,
    ServerRole, StoreHttpConfig, StoreHttpHandle, StoreHttpServer, TokenGrant,
    DISCOVERY_PROTOCOL_VERSION, HELLO_NONE_SENTINEL, MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS,
    PLUGIN_TOML, PRINCIPAL_HEADER, PROTOCOL_VERSION_HEADER, SESSION_COOKIE_NAME, STORE_API_PREFIX,
};
use reqwest::{Client, Method, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use tokio::net::TcpListener;

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex::encode(h.finalize())
}

#[test]
fn plugin_manifest_validates_without_external_only_and_matches_config_defaults() {
    use impromptu_core::plugin::{
        parse_plugin_manifest_str, PluginPolicyConfig,
        CORE_PLUGIN_RPC_VERSION,
    };
    use impromptu_core::PluginGroupKind;

    let manifest: toml::Value = toml::from_str(PLUGIN_TOML).expect("parse plugin.toml");
    assert_eq!(manifest["name"].as_str(), Some("store_http"));
    assert!(
        manifest.get("distribution").is_none(),
        "store_http plugin.toml must not declare external-only distribution"
    );
    assert_eq!(manifest["default_enabled"].as_bool(), Some(false));
    assert!(manifest.get("contracts").is_none());
    assert!(manifest.get("cmd").is_none());

    let (spec, enabled) =
        parse_plugin_manifest_str("store_http", std::path::Path::new("."), PLUGIN_TOML, None)
            .expect("validate store_http plugin.toml via PluginManifest");
    assert!(!enabled, "store_http must default to disabled until configured");
    assert_eq!(spec.name, "store_http");
    assert_eq!(spec.version.as_deref(), Some("0.1.0"));
    assert_eq!(spec.rpc_version, CORE_PLUGIN_RPC_VERSION);
    assert!(spec.cmd.is_empty());
    assert!(spec.contracts.is_empty());
    assert!(spec.allowed.0.is_empty());
    assert!(!spec.allow_in_subagent);
    assert_eq!(spec.groups.len(), 1);
    assert_eq!(spec.groups[0].name, "store_http");
    assert_eq!(spec.groups[0].scope.as_deref(), Some("store"));
    assert_eq!(spec.groups[0].kind, Some(PluginGroupKind::Capability));
    assert_eq!(spec.groups[0].default_enabled, Some(false));
    assert_eq!(
        spec.config_schema
            .as_ref()
            .and_then(|s| s.get("x-section"))
            .and_then(Value::as_str),
        Some("store.http")
    );

    let (_, explicitly_enabled) = parse_plugin_manifest_str(
        "store_http",
        std::path::Path::new("."),
        PLUGIN_TOML,
        Some(&PluginPolicyConfig {
            enabled: Some(true),
            ..PluginPolicyConfig::default()
        }),
    )
    .expect("validate store_http plugin.toml with explicit enable policy");
    assert!(explicitly_enabled);

    let tmp = tempfile::tempdir().expect("tempdir");
    let pkg_dir = tmp.path().join("store_http");
    std::fs::create_dir_all(&pkg_dir).expect("mkdir");
    std::fs::write(pkg_dir.join("plugin.toml"), PLUGIN_TOML).expect("write plugin.toml");
    let manifest_raw =
        std::fs::read_to_string(pkg_dir.join("plugin.toml")).expect("read store_http plugin.toml");
    let (discovered, _) =
        parse_plugin_manifest_str("store_http", &pkg_dir, &manifest_raw, None)
            .expect("parse on-disk store_http plugin.toml");
    assert_eq!(discovered.name, "store_http");
    assert_eq!(discovered.root_dir, pkg_dir);
    assert!(discovered.cmd.is_empty());
    assert!(discovered.contracts.is_empty());

    let props = manifest["config_schema"]["properties"]
        .as_table()
        .expect("config_schema.properties");
    let rust_def = serde_json::to_value(StoreHttpConfig::default()).expect("default json");
    let serde_def: StoreHttpConfig = serde_json::from_str("{}").expect("serde empty");
    assert_eq!(rust_def, serde_json::to_value(serde_def).unwrap());
    let obj = rust_def.as_object().expect("object");

    let prop_keys: BTreeSet<&str> = props.keys().map(String::as_str).collect();
    let rust_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    assert_eq!(prop_keys, rust_keys);
    for (k, v) in obj {
        let schema_default =
            serde_json::to_value(props[k].get("default").expect("default")).expect("to json");
        assert_eq!(&schema_default, v, "default drift for '{k}'");
    }
    assert!(StoreHttpConfig::default().validated().is_ok());
}

#[test]
fn principal_parsing_separates_human_and_agent_and_rejects_reserved() {
    let h = Principal::parse("human:alice").expect("human");
    let a = Principal::parse("agent:alice").expect("agent");
    assert_ne!(h, a);
    assert!(h.is_human() && !h.is_agent());
    assert!(a.is_agent() && !a.is_human());
    assert_eq!(h.kind(), PrincipalKind::Human);
    assert_eq!(a.kind(), PrincipalKind::Agent);

    for bad in [
        "",
        "   ",
        "store",
        "alice",
        "role:lead",
        "node:n1",
        "human:",
        "agent:",
        OMITTED_ACTOR,
    ] {
        assert!(Principal::parse(bad).is_err(), "should reject '{bad}'");
    }
}

#[tokio::test]
async fn default_deny_and_public_probes_and_hello_v2() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store_uid = Store::from_backend_unhooked(Arc::clone(&backend))
        .sync_meta()
        .unwrap()
        .store_uid;
    let server = StoreHttpServer::builder(backend)
        .server_version("0.1.0-test")
        .build()
        .expect("build");
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // /readyz and /healthz return strictly minimal {ok, store_ok}.
    for path in ["/healthz", "/readyz"] {
        let resp = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body, json!({ "ok": true, "store_ok": true }));
    }

    // /api/hello and /.well-known/impromptu return HelloResponse v2 without leaks.
    for path in ["/api/hello", "/.well-known/impromptu"] {
        let resp = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers().get(PROTOCOL_VERSION_HEADER).unwrap(), "2");
        let raw = resp.text().await.unwrap();
        assert!(!raw.contains(&store_uid), "hello must not leak store_uid");
        assert!(!raw.contains("store_uid"));
        assert!(!raw.contains("mutable_tag_prefixes"));
        let hello: HelloResponse = serde_json::from_str(&raw).unwrap();
        assert_eq!(hello.service, "impromptu");
        assert_eq!(hello.role, ServerRole::store());
        assert_eq!(hello.role.as_str(), "store");
        assert_eq!(hello.protocol_version, DISCOVERY_PROTOCOL_VERSION);
        assert_eq!(hello.store_api_prefix, STORE_API_PREFIX);
        assert_eq!(hello.ui_version, HELLO_NONE_SENTINEL);
        assert_eq!(hello.asset_manifest_hash, HELLO_NONE_SENTINEL);
        assert_eq!(hello.server_version, "0.1.0-test");
        assert!(hello.instance_id.starts_with("inst_"));
        assert!(hello.capabilities.contains(&"store.http_v1".to_string()));
        assert!(!hello.capabilities.contains(&"projections.v1".to_string()));
    }

    // Every authenticated endpoint fails closed with 401 (both missing and bogus token).
    let dummy_sha = "a".repeat(64);
    let routes = vec![
        (Method::GET, "/api/auth/status".to_string()),
        (Method::POST, "/api/auth/pair/start".to_string()),
        (Method::POST, "/api/auth/session".to_string()),
        (Method::GET, "/api/auth/devices".to_string()),
        (Method::DELETE, "/api/auth/devices/dev_0".to_string()),
        (Method::GET, "/api/auth/remote-access".to_string()),
        (Method::POST, "/api/v1/commit".to_string()),
        (Method::POST, "/api/v1/read".to_string()),
        (Method::POST, "/api/v1/table_revs".to_string()),
        (Method::POST, "/api/v1/query".to_string()),
        (Method::GET, "/api/v1/ops/op-1".to_string()),
        (Method::POST, "/api/v1/ops/reserve".to_string()),
        (Method::POST, "/api/v1/ops/renew".to_string()),
        (Method::POST, "/api/v1/ops/complete".to_string()),
        (Method::POST, "/api/v1/ops/fail-unknown".to_string()),
        (Method::POST, "/api/v1/leases/acquire".to_string()),
        (Method::POST, "/api/v1/leases/renew".to_string()),
        (Method::POST, "/api/v1/leases/release".to_string()),
        (Method::POST, "/api/v1/tables/ensure".to_string()),
        (Method::POST, "/api/v1/scratch".to_string()),
        (Method::GET, "/api/v1/events".to_string()),
        (Method::POST, "/api/v1/blobs".to_string()),
        (Method::PUT, format!("/api/v1/blobs/{dummy_sha}")),
        (Method::GET, format!("/api/v1/blobs/{dummy_sha}")),
        (Method::HEAD, format!("/api/v1/blobs/{dummy_sha}")),
        (Method::POST, "/api/v1/admin/export".to_string()),
        (Method::GET, "/api/v1/audit/export".to_string()),
        (Method::POST, "/api/v1/admin/prune-events".to_string()),
    ];
    for (method, path) in &routes {
        let r1 = http
            .request(method.clone(), format!("{base}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r1.status(),
            StatusCode::UNAUTHORIZED,
            "unauth {method} {path}"
        );
        let r2 = http
            .request(method.clone(), format!("{base}{path}"))
            .bearer_auth("bogus-token")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r2.status(),
            StatusCode::UNAUTHORIZED,
            "deny-all {method} {path}"
        );
    }
    handle.shutdown().await.unwrap();

    // Configurable ServerRole + base_path.
    let custom = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .role(ServerRole::new("custom-hub").unwrap())
        .base_path("/sub/")
        .build()
        .unwrap();
    let h2 = spawn(custom).await;
    let hello: HelloResponse = http
        .get(format!("{}/api/hello", h2.base_url()))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hello.role.as_str(), "custom-hub");
    assert_eq!(hello.base_path, "/sub");
    assert!(ServerRole::new("Bad Role!").is_err());
    h2.shutdown().await.unwrap();
}

struct ToggleAuthorizer {
    fail: AtomicBool,
    deny_prefix: String,
    deny_table: String,
}

impl ReadAuthorizer for ToggleAuthorizer {
    fn name(&self) -> &str {
        "toggle"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if self.fail.load(Ordering::Acquire) {
            return Err("secret-internal-db-password-boom".into());
        }
        if node.id.starts_with(&self.deny_prefix) && !ctx.is_human {
            return Ok(false);
        }
        Ok(true)
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if self.fail.load(Ordering::Acquire) {
            return Err("secret-internal-table-boom".into());
        }
        if table == self.deny_table && !ctx.is_human {
            return Ok(false);
        }
        Ok(true)
    }
}

#[tokio::test]
async fn auth_scopes_spoofing_expiry_authorizer_fail_closed_and_cors_csrf() {
    let now = Arc::new(AtomicI64::new(1_700_000_000_000));
    let clock_now = Arc::clone(&now);
    let clock: impromptu_store::ClockFn = Arc::new(move || clock_now.load(Ordering::Acquire));

    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock)));
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_test_01").with_clock(clock));
    auth.insert(
        "tok-owner",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-agent",
        TokenGrant::bearer(Principal::parse("agent:w1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth.insert(
        "tok-agent-owner-scope",
        TokenGrant::bearer(Principal::parse("agent:w2").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-ro",
        TokenGrant::bearer(
            Principal::parse("human:viewer").unwrap(),
            AuthScope::ReadOnly,
        ),
    )
    .unwrap();
    let mut exp_grant = TokenGrant::bearer(Principal::parse("agent:tmp").unwrap(), AuthScope::Peer);
    exp_grant.expires_at_ms = Some(1_700_000_001_000);
    auth.insert("tok-exp", exp_grant).unwrap();
    auth.insert(
        "sess-cookie-1",
        TokenGrant::session_cookie(Principal::parse("human:owner").unwrap(), AuthScope::Peer),
    )
    .unwrap();

    let authz = Arc::new(ToggleAuthorizer {
        fail: AtomicBool::new(false),
        deny_prefix: "secret:".into(),
        deny_table: "vault_rows".into(),
    });
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(auth)
        .read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>)
        .cors_origin("https://app.example.com:443")
        .min_protocol_version(2)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Query-string token is rejected even when a valid Bearer header is sent.
    let r = http
        .get(format!("{base}/api/auth/status?token=tok-owner"))
        .bearer_auth("tok-owner")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // Malformed Authorization header & session-cookie replay as Bearer rejected.
    for hdr in ["Basic abc", "Bearer", "Bearer a b", "Bearer sess-cookie-1"] {
        let r = http
            .get(format!("{base}/api/auth/status"))
            .header("authorization", hdr)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "hdr={hdr}");
    }

    // Authenticated /api/auth/status exposes kind and mutable_tag_prefixes.
    let status: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-agent")
        .header(PRINCIPAL_HEADER, "agent:w1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["principal"], "agent:w1");
    assert_eq!(status["kind"], "agent");
    assert_eq!(status["scope"], "peer");
    assert!(status["mutable_tag_prefixes"].is_array());

    // Spoofed x-impromptu-principal (including 'store' and human:w1) -> 403.
    for spoof in ["human:owner", "human:w1", "store", "agent:other"] {
        let r = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth("tok-agent")
            .header(PRINCIPAL_HEADER, spoof)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "spoof={spoof}");
    }

    // Protocol version skew -> 426 Upgrade Required; malformed -> 400.
    for bad_ver in ["1", "3"] {
        let r = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth("tok-agent")
            .header(PROTOCOL_VERSION_HEADER, bad_ver)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UPGRADE_REQUIRED);
    }
    let r = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-agent")
        .header(PROTOCOL_VERSION_HEADER, "abc")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Expiry enforced.
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth("tok-exp")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    now.store(1_700_000_001_000, Ordering::Release);
    assert_eq!(
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth("tok-exp")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Owner writes secret node; ReadOnly cannot write; peer cannot supply delegated_tags.
    let commit_secret = CommitRequest {
        ops: vec![CommitOp::PutNode {
            id: Some("secret:alpha".into()),
            tags: vec!["note".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "msg": "top-secret" }),
        }],
        ..Default::default()
    };
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("tok-ro")
            .json(&commit_secret)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let mut with_delegated = commit_secret.clone();
    with_delegated.delegated_tags = vec!["role:admin".into()];
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("tok-agent")
            .json(&with_delegated)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/commit"))
            .bearer_auth("tok-owner")
            .json(&commit_secret)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Agent reading secret:alpha gets sanitized 403 (no node ID or body leaked).
    let read_secret = ReadRequest::Read {
        read: StoreRead::Node {
            id: "secret:alpha".into(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let r = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("tok-agent")
        .json(&read_secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let txt = r.text().await.unwrap();
    assert!(!txt.contains("secret:alpha") && !txt.contains("top-secret"));
    assert!(txt.contains("E_PERMISSION_DENIED"));

    // Restricted table returns identical sanitized 403 before and after creation.
    let before = http
        .post(format!("{base}/api/v1/table_revs"))
        .bearer_auth("tok-agent")
        .json(&json!({ "tables": ["vault_rows"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(before.status(), StatusCode::FORBIDDEN);
    let before_body = before.text().await.unwrap();
    assert!(!before_body.contains("vault_rows"));

    let spec = TableSpec {
        name: "vault_rows".into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: vec![],
        versioned: true,
    };
    assert_eq!(
        http.post(format!("{base}/api/v1/tables/ensure"))
            .bearer_auth("tok-owner")
            .json(&json!({ "tables": [&spec] }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let after = http
        .post(format!("{base}/api/v1/table_revs"))
        .bearer_auth("tok-agent")
        .json(&json!({ "tables": ["vault_rows"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), StatusCode::FORBIDDEN);
    assert_eq!(after.text().await.unwrap(), before_body);

    // Core table ensure is rejected with 403.
    let core_spec = TableSpec {
        name: "nodes".into(),
        ..spec
    };
    assert_eq!(
        http.post(format!("{base}/api/v1/tables/ensure"))
            .bearer_auth("tok-owner")
            .json(&json!({ "tables": [&core_spec] }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // ReadAuthorizer error fails closed with sanitized 500 (never leaks internals).
    authz.fail.store(true, Ordering::Release);
    let r = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("tok-owner")
        .json(&read_secret)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let err_txt = r.text().await.unwrap();
    assert!(!err_txt.contains("secret-internal-db-password-boom"));
    authz.fail.store(false, Ordering::Release);

    // Admin export requires human + Owner scope (peer and agent-with-Owner rejected).
    let export_req = StoreExportRequest::Manifest {
        include_blobs: false,
    };
    for tok in ["tok-ro", "tok-agent", "tok-agent-owner-scope"] {
        let r = http
            .post(format!("{base}/api/v1/admin/export"))
            .bearer_auth(tok)
            .json(&export_req)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "tok={tok}");
    }
    assert_eq!(
        http.post(format!("{base}/api/v1/admin/export"))
            .bearer_auth("tok-owner")
            .json(&export_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Strict Bearer-only CORS: preflight ok, credentials never emitted, cookie withholds ACAO.
    let pre = http
        .request(Method::OPTIONS, format!("{base}/api/v1/read"))
        .header("origin", "https://app.example.com")
        .header("access-control-request-method", "POST")
        .header(
            "access-control-request-headers",
            "authorization, if-none-match, x-imp-protocol-version",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(pre.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        pre.headers().get("access-control-allow-origin").unwrap(),
        "https://app.example.com"
    );
    assert!(pre
        .headers()
        .get("access-control-allow-credentials")
        .is_none());

    let bad_pre = http
        .request(Method::OPTIONS, format!("{base}/api/v1/read"))
        .header("origin", "https://evil.example.com")
        .header("access-control-request-method", "POST")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_pre.status(), StatusCode::FORBIDDEN);

    let bearer_cors = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-owner")
        .header("origin", "https://app.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(
        bearer_cors
            .headers()
            .get("access-control-allow-origin")
            .unwrap(),
        "https://app.example.com"
    );
    let expose = bearer_cors
        .headers()
        .get("access-control-expose-headers")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        expose.contains("etag")
            && expose.contains("x-imp-protocol-version")
            && expose.contains("x-imp-rev-epoch")
    );
    assert!(bearer_cors
        .headers()
        .get("access-control-allow-credentials")
        .is_none());

    let cookie_cors = http
        .get(format!("{base}/api/auth/status"))
        .header("cookie", format!("{SESSION_COOKIE_NAME}=sess-cookie-1"))
        .header("origin", "https://app.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(cookie_cors.status(), StatusCode::OK);
    assert!(cookie_cors
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    // Cookie-bearing POST requires matching same-origin Origin header (CSRF).
    let read_head = ReadRequest::Read {
        read: StoreRead::HeadSeq,
        opts: ReadProjectionOpts::default(),
    };
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .header("cookie", format!("{SESSION_COOKIE_NAME}=sess-cookie-1"))
            .header("origin", "https://evil.example.com")
            .json(&read_head)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .header("cookie", format!("{SESSION_COOKIE_NAME}=sess-cookie-1"))
            .json(&read_head)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/read"))
            .header("cookie", format!("{SESSION_COOKIE_NAME}=sess-cookie-1"))
            .header("origin", &base)
            .json(&read_head)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Scratch works for ReadOnly without mutating the store.
    let scratch_resp = http
        .post(format!("{base}/api/v1/scratch"))
        .bearer_auth("tok-ro")
        .json(&json!({ "req": ScratchCommitRequest::default() }))
        .send()
        .await
        .unwrap();
    assert_eq!(scratch_resp.status(), StatusCode::OK);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn hmac_auth_backend_is_scope_bound() {
    let secret = [7u8; 32];
    let tok_a = mint_store_auth_token(&secret, Some("scope-a"), "agent:peer-1").unwrap();
    let tok_b = mint_store_auth_token(&secret, Some("scope-b"), "agent:peer-1").unwrap();
    let auth = Arc::new(HmacTokenAuthBackend::new(
        "inst_hmac",
        secret,
        Some("scope-a".into()),
    ));
    let server = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .server_auth(StoreServerAuth::with_secret(secret, Some("scope-a".into())))
        .auth_backend(auth)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let http = client();

    assert_eq!(
        http.get(format!("{}/api/auth/status", handle.base_url()))
            .bearer_auth(&tok_a)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.get(format!("{}/api/auth/status", handle.base_url()))
            .bearer_auth(&tok_b)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    handle.shutdown().await.unwrap();
}

struct StampNormalizer;
impl CommitNormalizer for StampNormalizer {
    fn name(&self) -> &str {
        "stamp"
    }
    fn normalize<'a>(
        &'a self,
        ctx: &'a CommitNormalizeContext,
        _state: &'a StateFn,
        ops: &'a mut [CommitOp],
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(async move {
            for op in ops {
                if let CommitOp::PutNode { body, .. } = op {
                    if let Some(obj) = body.as_object_mut() {
                        obj.insert("stamped_by".into(), json!(ctx.caller.principal));
                    }
                }
            }
            Ok(())
        })
    }
}

struct RejectFlagValidator;
impl CommitValidator for RejectFlagValidator {
    fn name(&self) -> &str {
        "reject_flag"
    }
    fn validate<'a>(
        &'a self,
        _ctx: &'a CommitValidateContext,
        _pre: &'a [Precondition],
        ops: &'a [CommitOp],
        _state: &'a Option<StateFn>,
    ) -> PipelineFut<'a, Result<(), CommitError>> {
        Box::pin(async move {
            for op in ops {
                if let CommitOp::PutNode { body, .. } = op {
                    if body.get("blocked") == Some(&Value::Bool(true)) {
                        return Err(CommitError::Vetoed {
                            func: "reject_flag".into(),
                            reason: "blocked flag set".into(),
                        });
                    }
                }
            }
            Ok(())
        })
    }
}

struct ItemSchemas;
impl GraphSchemaProvider for ItemSchemas {
    fn register_graph_schemas(&self, registry: &mut GraphSchemaRegistry) -> Result<(), String> {
        registry.register_node(
            NodeSchema::new(NodeKind::parse("item")?).with_required_fields(["title"]),
        )
    }
}

#[tokio::test]
async fn injected_normalizer_validator_schema_and_omitted_owner_work() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_hooks"));
    auth.insert(
        "t1",
        TokenGrant::bearer(Principal::parse("agent:a1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth.insert(
        "t2",
        TokenGrant::bearer(Principal::parse("agent:a2").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(auth)
        .schema_provider(ItemSchemas)
        .commit_normalizer(Arc::new(StampNormalizer))
        .commit_validator(Arc::new(RejectFlagValidator))
        .store_initializer(Arc::new(|store, _| {
            store.set_enforce_registered_schemas(true)
        }))
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Missing required schema field -> 400.
    let bad_schema = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("t1")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("item:1".into()),
                tags: vec!["item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({}),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert!(matches!(
        bad_schema.status(),
        StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN
    ));

    // Vetoed by CommitValidator -> 403 E_VETOED.
    let veto = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("t1")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("item:1".into()),
                tags: vec!["item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "x", "blocked": true }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(veto.status(), StatusCode::FORBIDDEN);
    let veto_json: Value = veto.json().await.unwrap();
    assert_eq!(veto_json["code"], "E_VETOED");

    // Valid commit is normalized and preserves creator owner on peer PutNode update.
    let created: Value = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("t1")
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some("item:1".into()),
                tags: vec!["item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "v1" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(created["nodes"][0]["owner"], "agent:a1");
    assert_eq!(created["nodes"][0]["body"]["stamped_by"], "agent:a1");

    let updated = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("t2")
        .json(&CommitRequest {
            preconditions: vec![Precondition::NodeVersion {
                id: "item:1".into(),
                expected: 1,
            }],
            ops: vec![CommitOp::PutNode {
                id: Some("item:1".into()),
                tags: vec!["item".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "v2" }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let upd_json: Value = updated.json().await.unwrap();
    assert_eq!(upd_json["nodes"][0]["owner"], "agent:a1");
    assert_eq!(upd_json["nodes"][0]["body"]["stamped_by"], "agent:a2");

    handle.shutdown().await.unwrap();
}

struct StubRenew;
#[async_trait]
impl OpRenewHandler for StubRenew {
    async fn renew_op(
        &self,
        _caller: &str,
        client_op_id: &str,
        _boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        Ok(OpStatusRecord {
            client_op_id: client_op_id.to_string(),
            status: OpStatusKind::Pending,
            seq: None,
            outcome: None,
            error: None,
            created_at: 1,
            updated_at: 2,
        })
    }
}

#[tokio::test]
async fn fenced_leases_blobs_and_two_phase_ops() {
    let now = Arc::new(AtomicI64::new(1_700_000_000_000));
    let cn = Arc::clone(&now);
    let clock: impromptu_store::ClockFn = Arc::new(move || cn.load(Ordering::Acquire));
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new().with_clock(clock));
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_lb"));
    auth.insert(
        "owner",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "a1",
        TokenGrant::bearer(Principal::parse("agent:a1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth.insert(
        "a2",
        TokenGrant::bearer(Principal::parse("agent:a2").unwrap(), AuthScope::Peer),
    )
    .unwrap();

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(Arc::clone(&auth) as Arc<dyn impromptu_store_http::AuthBackend>)
        .max_blob_bytes(64)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Reserved lease:store:* is forbidden.
    assert_eq!(
        http.post(format!("{base}/api/v1/leases/acquire"))
            .bearer_auth("a1")
            .json(&json!({ "namespace": "store", "key": "after_loop", "holder_boot_id": "b1" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Acquire clamps TTL to MIN_LEASE_TTL_MS and assigns fencing_token = 1.
    let l1: LeaseResponse = http
        .post(format!("{base}/api/v1/leases/acquire"))
        .bearer_auth("a1")
        .json(&json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b1", "ttl_ms": 100 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l1.lease.fencing_token, 1);
    assert_eq!(l1.lease.ttl_ms, MIN_LEASE_TTL_MS);
    assert_eq!(l1.lease.expires_at_ms, 1_700_000_000_000 + MIN_LEASE_TTL_MS);

    // Competing peer cannot steal active lease.
    assert_eq!(
        http.post(format!("{base}/api/v1/leases/acquire"))
            .bearer_auth("a2")
            .json(&json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b2" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );

    // Renew preserves fencing_token and acquired_at_ms, clamps to MAX_LEASE_TTL_MS.
    now.fetch_add(2_000, Ordering::AcqRel);
    let l1r: LeaseResponse = http
        .post(format!("{base}/api/v1/leases/renew"))
        .bearer_auth("a1")
        .json(&json!({
            "namespace": "job",
            "key": "k1",
            "holder_boot_id": "b1",
            "fencing_token": 1,
            "ttl_ms": 999_999_999
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l1r.lease.fencing_token, 1);
    assert_eq!(l1r.lease.acquired_at_ms, l1.lease.acquired_at_ms);
    assert_eq!(l1r.lease.ttl_ms, MAX_LEASE_TTL_MS);

    // After expiry, a2 steals with fencing_token = 2; stale a1 renew fails 409.
    now.store(l1r.lease.expires_at_ms, Ordering::Release);
    let l2: LeaseResponse = http
        .post(format!("{base}/api/v1/leases/acquire"))
        .bearer_auth("a2")
        .json(&json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b2" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l2.lease.fencing_token, 2);
    assert_eq!(l2.lease.holder_principal, "agent:a2");
    assert_eq!(
        http.post(format!("{base}/api/v1/leases/renew"))
            .bearer_auth("a1")
            .json(&json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b1", "fencing_token": 1 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );

    // In-place release keeps node alive and preserves fencing_token; next acquire gets 3.
    let rel: LeaseResponse = http
        .post(format!("{base}/api/v1/leases/release"))
        .bearer_auth("a2")
        .json(
            &json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b2", "fencing_token": 2 }),
        )
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rel.lease.expires_at_ms, 0);
    assert_eq!(rel.lease.holder_boot_id, "");
    assert_eq!(rel.lease.fencing_token, 2);
    assert!(!rel.completed);

    let l3: LeaseResponse = http
        .post(format!("{base}/api/v1/leases/acquire"))
        .bearer_auth("a1")
        .json(&json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b3" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(l3.lease.fencing_token, 3);

    // Terminal one-shot completion rejects future re-acquire.
    let done: LeaseResponse = http
        .post(format!("{base}/api/v1/leases/release"))
        .bearer_auth("a1")
        .json(&json!({
            "namespace": "job",
            "key": "k1",
            "holder_boot_id": "b3",
            "fencing_token": 3,
            "complete": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(done.completed);
    assert!(done.lease.completed_at_ms.is_some());
    assert_eq!(
        http.post(format!("{base}/api/v1/leases/acquire"))
            .bearer_auth("a2")
            .json(&json!({ "namespace": "job", "key": "k1", "holder_boot_id": "b4" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );

    // Blobs: PUT/POST/GET/HEAD, size cap, digest mismatch, orphan fail-closed, owner_only ACL.
    let payload = b"hello blob world";
    let digest = sha256_hex(payload);
    assert_eq!(
        http.put(format!("{base}/api/v1/blobs/{}", "0".repeat(64)))
            .bearer_auth("owner")
            .body(payload.to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/blobs"))
            .bearer_auth("owner")
            .body(vec![b'x'; 65])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let put = http
        .put(format!("{base}/api/v1/blobs/{digest}"))
        .bearer_auth("owner")
        .header("content-type", "text/plain")
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), StatusCode::CREATED);

    let post_dup = http
        .post(format!("{base}/api/v1/blobs"))
        .bearer_auth("owner")
        .body(payload.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(post_dup.status(), StatusCode::OK);
    let dup_json: Value = post_dup.json().await.unwrap();
    assert_eq!(dup_json["created"], false);

    let head = http
        .head(format!("{base}/api/v1/blobs/{digest}"))
        .bearer_auth("a1")
        .send()
        .await
        .unwrap();
    assert_eq!(head.status(), StatusCode::OK);
    assert_eq!(
        head.headers().get("x-content-type-options").unwrap(),
        "nosniff"
    );
    assert_eq!(
        head.headers().get("content-security-policy").unwrap(),
        "sandbox"
    );
    let etag = head
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let get = http
        .get(format!("{base}/api/v1/blobs/{digest}"))
        .bearer_auth("a1")
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), StatusCode::OK);
    assert_eq!(get.bytes().await.unwrap().as_ref(), payload);

    assert_eq!(
        http.get(format!("{base}/api/v1/blobs/{digest}"))
            .bearer_auth("a1")
            .header("if-none-match", &etag)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_MODIFIED
    );

    // Tagging blob_ref as visibility:owner_only blocks agent GET/HEAD/PUT (even with ETag).
    let store = Store::from_backend_unhooked(Arc::clone(&backend));
    store
        .commit_as(
            &Caller::human("owner").unwrap(),
            &[],
            &[CommitOp::AddTags {
                id: format!("blob:{digest}"),
                tags: vec!["visibility:owner_only".into()],
                actor: OMITTED_ACTOR.into(),
            }],
        )
        .unwrap();
    assert_eq!(
        http.get(format!("{base}/api/v1/blobs/{digest}"))
            .bearer_auth("a1")
            .header("if-none-match", &etag)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.get(format!("{base}/api/v1/blobs/{digest}"))
            .bearer_auth("owner")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Orphan file without blob_ref node fails closed (404).
    let orphan = b"orphan";
    let orphan_sha = sha256_hex(orphan);
    backend
        .file_action(
            &format!("blobs/{orphan_sha}"),
            StoreFileAction::Write {
                data: orphan.to_vec(),
                overwrite: false,
            },
        )
        .unwrap();
    assert_eq!(
        http.get(format!("{base}/api/v1/blobs/{orphan_sha}"))
            .bearer_auth("owner")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // 2-phase ops: reserve -> 202 pending -> caller isolation -> renew 202 -> complete -> fail-unknown.
    let req_hash = sha256_hex(b"op-payload");
    assert_eq!(
        http.post(format!("{base}/api/v1/ops/reserve"))
            .bearer_auth("a1")
            .json(&json!({ "client_op_id": "op-1", "boot_id": "b1", "request_hash": req_hash }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http.get(format!("{base}/api/v1/ops/op-1?boot_id=b1"))
            .bearer_auth("a1")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        http.get(format!("{base}/api/v1/ops/op-1?boot_id=b1"))
            .bearer_auth("a2")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/ops/renew"))
            .bearer_auth("a1")
            .json(&json!({ "client_op_id": "op-1", "boot_id": "b1" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/ops/complete"))
            .bearer_auth("a1")
            .json(&json!({
                "client_op_id": "op-1",
                "boot_id": "b1",
                "completion": OpCompletion::Committed { seq: Some(1), outcome: json!({"ok": true}) }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    http.post(format!("{base}/api/v1/ops/reserve"))
        .bearer_auth("a1")
        .json(&json!({ "client_op_id": "op-2", "boot_id": "b1", "request_hash": req_hash }))
        .send()
        .await
        .unwrap();
    http.post(format!("{base}/api/v1/ops/fail-unknown"))
        .bearer_auth("a1")
        .json(&json!({ "client_op_id": "op-2", "boot_id": "b1" }))
        .send()
        .await
        .unwrap();
    let unk = http
        .get(format!("{base}/api/v1/ops/op-2?boot_id=b1"))
        .bearer_auth("a1")
        .send()
        .await
        .unwrap();
    assert_eq!(unk.status(), StatusCode::CONFLICT);
    let unk_json: Value = unk.json().await.unwrap();
    assert_eq!(unk_json["code"], "E_OP_UNKNOWN");
    handle.shutdown().await.unwrap();

    // Optional OpRenewHandler seam.
    let s2 = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .auth_backend(auth)
        .op_renew_handler(Arc::new(StubRenew))
        .build()
        .unwrap();
    let h2 = spawn(s2).await;
    assert_eq!(
        http.post(format!("{}/api/v1/ops/renew", h2.base_url()))
            .bearer_auth("a1")
            .json(&json!({ "client_op_id": "op-9", "boot_id": "b1" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    h2.shutdown().await.unwrap();
}

#[derive(Clone, Copy)]
enum TargetAuthMode {
    Allow,
    DenyPrefix(&'static str),
    Fail(&'static str),
}

struct TargetOnlyAuthorizer {
    name: &'static str,
    mode: TargetAuthMode,
}

impl ReadAuthorizer for TargetOnlyAuthorizer {
    fn name(&self) -> &str {
        self.name
    }

    fn can_read_target(
        &self,
        _ctx: &ReadAuthContext,
        req: &StoreRead,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        match self.mode {
            TargetAuthMode::Allow => Ok(true),
            TargetAuthMode::DenyPrefix(prefix) => match req {
                StoreRead::Node { id } => Ok(!id.starts_with(prefix)),
                _ => Ok(true),
            },
            TargetAuthMode::Fail(msg) => Err(msg.to_string()),
        }
    }
}

#[tokio::test]
async fn composite_read_authorizer_enforces_can_read_target_and_fails_closed() {
    let mk = |name: &'static str, mode: TargetAuthMode| -> Arc<dyn ReadAuthorizer> {
        Arc::new(TargetOnlyAuthorizer { name, mode })
    };
    let boom = "target-internal-boom-secret";
    let cases = [
        ("deny+allow", TargetAuthMode::DenyPrefix("hidden:"), TargetAuthMode::Allow, StatusCode::FORBIDDEN, StatusCode::OK),
        ("allow+deny", TargetAuthMode::Allow, TargetAuthMode::DenyPrefix("hidden:"), StatusCode::FORBIDDEN, StatusCode::OK),
        ("err+allow", TargetAuthMode::Fail(boom), TargetAuthMode::Allow, StatusCode::INTERNAL_SERVER_ERROR, StatusCode::INTERNAL_SERVER_ERROR),
        ("allow+err", TargetAuthMode::Allow, TargetAuthMode::Fail(boom), StatusCode::INTERNAL_SERVER_ERROR, StatusCode::INTERNAL_SERVER_ERROR),
        ("deny+err", TargetAuthMode::DenyPrefix("hidden:"), TargetAuthMode::Fail(boom), StatusCode::FORBIDDEN, StatusCode::INTERNAL_SERVER_ERROR),
        ("allow+allow", TargetAuthMode::Allow, TargetAuthMode::Allow, StatusCode::OK, StatusCode::OK),
    ];
    let http = client();
    let read_req = |id: &str| ReadRequest::Read {
        read: StoreRead::Node { id: id.to_string() },
        opts: ReadProjectionOpts::default(),
    };

    for per_identity in [false, true] {
        for (label, first_mode, second_mode, want_hidden, want_pub) in cases {
            let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
            let store = Store::from_backend_unhooked(Arc::clone(&backend));
            let owner = Caller::human("alice").unwrap();
            store
                .commit_as(
                    &owner,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some("hidden:present".into()),
                            tags: vec!["note".into()],
                            owner: owner.principal.clone(),
                            body: json!({ "text": "hidden-payload-canary" }),
                        },
                        CommitOp::PutNode {
                            id: Some("pub:ok".into()),
                            tags: vec!["note".into()],
                            owner: owner.principal.clone(),
                            body: json!({ "text": "public" }),
                        },
                    ],
                )
                .unwrap();

            let first = mk("first", first_mode);
            let second = mk("second", second_mode);
            let auth = Arc::new(DigestTokenAuthBackend::new("inst_target_compose"));
            let mut grant =
                TokenGrant::bearer(Principal::parse("human:bob").unwrap(), AuthScope::Peer);
            let mut builder = StoreHttpServer::builder(backend).read_authorizer(first);
            if per_identity {
                grant.read_authorizer = Some(second);
            } else {
                builder = builder.read_authorizer(second);
            }
            auth.insert("tok-bob", grant).unwrap();
            let handle = spawn(builder.auth_backend(auth).build().unwrap()).await;
            let base = handle.base_url();

            let mut hidden_bodies = Vec::new();
            for id in ["hidden:present", "hidden:absent"] {
                let resp = http
                    .post(format!("{base}/api/v1/read"))
                    .bearer_auth("tok-bob")
                    .json(&read_req(id))
                    .send()
                    .await
                    .unwrap();
                let status = resp.status();
                let body = resp.text().await.unwrap();
                assert_eq!(
                    status, want_hidden,
                    "per_identity={per_identity} {label} {id}: body={body}"
                );
                if want_hidden == StatusCode::FORBIDDEN {
                    assert!(body.contains("E_PERMISSION_DENIED"), "{label}: {body}");
                    assert!(!body.contains("hidden:") && !body.contains("hidden-payload-canary"));
                    hidden_bodies.push(body);
                } else if want_hidden == StatusCode::INTERNAL_SERVER_ERROR {
                    assert!(!body.contains(boom), "{label}: leaked internal error: {body}");
                }
            }
            if hidden_bodies.len() == 2 {
                assert_eq!(
                    hidden_bodies[0], hidden_bodies[1],
                    "per_identity={per_identity} {label}: present/absent 403 must match"
                );
            }

            let pub_resp = http
                .post(format!("{base}/api/v1/read"))
                .bearer_auth("tok-bob")
                .json(&read_req("pub:ok"))
                .send()
                .await
                .unwrap();
            let pub_status = pub_resp.status();
            let pub_body = pub_resp.text().await.unwrap();
            assert_eq!(
                pub_status, want_pub,
                "per_identity={per_identity} {label} pub:ok: body={pub_body}"
            );
            if want_pub == StatusCode::INTERNAL_SERVER_ERROR {
                assert!(!pub_body.contains(boom), "{label}: leaked internal error: {pub_body}");
            }
            handle.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn human_profile_commit_http_self_only_403_and_validation_400() {
    use impromptu_store::backend::canonical_store_members_table_spec;
    use impromptu_store::{SqlVal, StoreBackendExt};
    use std::collections::BTreeMap;

    let http = client();
    let sha = "c".repeat(64);
    let post_commit = |base: String, tok: &'static str, body: Value| {
        let http = http.clone();
        async move {
            http.post(format!("{base}/api/v1/commit"))
                .bearer_auth(tok)
                .json(&body)
                .send()
                .await
                .unwrap()
        }
    };

    // (1) Solo S=1: `human:owner` can create and patch their own profile, invalid values return 400.
    let solo_backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let solo_store = Store::from_backend(Arc::clone(&solo_backend));
    solo_store.seed_owner("human:owner").unwrap();
    let solo_auth = Arc::new(DigestTokenAuthBackend::new("inst-prof-solo"));
    solo_auth
        .insert(
            "tok-owner",
            TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
        )
        .unwrap();
    let solo_handle = spawn(
        StoreHttpServer::builder(solo_backend)
            .auth_backend(solo_auth)
            .build()
            .unwrap(),
    )
    .await;
    let solo_base = solo_handle.base_url();

    let ok_solo = post_commit(
        solo_base.clone(),
        "tok-owner",
        json!({
            "preconditions": [{ "NodeVersion": { "id": "human:owner", "expected": 0 } }],
            "ops": [{
                "PutNode": {
                    "id": "human:owner",
                    "tags": ["actor", "human"],
                    "owner": "human:owner",
                    "body": {
                        "display_name": "Alex Rivera",
                        "handle": "alex",
                        "title": "Engineer",
                        "bio": "Hello\nworld",
                        "avatar": format!("/stores/default/api/v1/blobs/{sha}"),
                    }
                }
            }]
        }),
    )
    .await;
    assert_eq!(ok_solo.status(), StatusCode::OK, "{}", ok_solo.text().await.unwrap());

    for bad_patch in [
        json!({ "display_name": "" }),
        json!({ "display_name": "   " }),
        json!({ "display_name": "x".repeat(129) }),
        json!({ "handle": "BAD" }),
        json!({ "handle": "a--b" }),
        json!({ "title": "x".repeat(129) }),
        json!({ "bio": "x".repeat(501) }),
        json!({ "avatar": "javascript:alert(1)" }),
        json!({ "avatar": format!("https://example.test/api/v1/blobs/{sha}") }),
    ] {
        let resp = post_commit(
            solo_base.clone(),
            "tok-owner",
            json!({
                "ops": [{
                    "PatchNode": {
                        "id": "human:owner",
                        "patch": bad_patch,
                        "actor": "human:owner",
                    }
                }]
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "expected 400 for {bad_patch}");
    }
    solo_handle.shutdown().await.unwrap();

    // (2) Shared S>=2: Alice (owner), Carol (admin), Bob (member), Dave (guest), worker (agent).
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    backend.ensure_table_spec(&canonical_store_members_table_spec()).unwrap();
    for (p, role) in [
        ("human:alice", "owner"),
        ("human:carol", "admin"),
        ("human:bob", "member"),
        ("human:dave", "guest"),
    ] {
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p.into())),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .unwrap();
    }
    let auth = Arc::new(DigestTokenAuthBackend::new("inst-prof-shared"));
    for (tok, principal, scope) in [
        ("tok-alice", "human:alice", AuthScope::Owner),
        ("tok-carol", "human:carol", AuthScope::Peer),
        ("tok-bob", "human:bob", AuthScope::Peer),
        ("tok-dave", "human:dave", AuthScope::ReadOnly),
        ("tok-worker", "agent:w1", AuthScope::Peer),
    ] {
        auth.insert(tok, TokenGrant::bearer(Principal::parse(principal).unwrap(), scope))
            .unwrap();
    }
    let handle = spawn(
        StoreHttpServer::builder(Arc::clone(&backend))
            .auth_backend(auth)
            .build()
            .unwrap(),
    )
    .await;
    let base = handle.base_url();

    // Alice and Bob can each create/update their own profile.
    for (tok, who, name) in [
        ("tok-alice", "human:alice", "Alice Chen"),
        ("tok-bob", "human:bob", "Bob Patel"),
    ] {
        let resp = post_commit(
            base.clone(),
            tok,
            json!({
                "preconditions": [{ "NodeVersion": { "id": who, "expected": 0 } }],
                "ops": [{
                    "PutNode": {
                        "id": who,
                        "tags": ["actor", "human"],
                        "owner": who,
                        "body": { "display_name": name }
                    }
                }]
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "{who}: {}", resp.text().await.unwrap());
    }

    // Every non-self caller (Member, Admin, Owner, Guest, agent) gets 403 trying to mutate
    // another user's profile; Guest also gets 403 on self.
    for (tok, actor, target) in [
        ("tok-bob", "human:bob", "human:alice"),
        ("tok-carol", "human:carol", "human:alice"),
        ("tok-alice", "human:alice", "human:bob"),
        ("tok-dave", "human:dave", "human:alice"),
        ("tok-dave", "human:dave", "human:dave"),
        ("tok-worker", "agent:w1", "human:alice"),
    ] {
        let resp = post_commit(
            base.clone(),
            tok,
            json!({
                "ops": [{
                    "PatchNode": {
                        "id": target,
                        "patch": { "display_name": "Overwritten" },
                        "actor": actor,
                    }
                }]
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{actor} -> {target}");
    }

    // Owner Alice also cannot wipe Bob's profile via PutNode, while Bob's & Alice's names remain intact.
    let wipe = post_commit(
        base.clone(),
        "tok-alice",
        json!({
            "ops": [{
                "PutNode": {
                    "id": "human:bob",
                    "tags": ["actor", "human"],
                    "owner": "human:bob",
                    "body": {}
                }
            }]
        }),
    )
    .await;
    assert_eq!(wipe.status(), StatusCode::FORBIDDEN);
    assert_eq!(backend.node_get("human:alice").unwrap().unwrap().body["display_name"], "Alice Chen");
    assert_eq!(backend.node_get("human:bob").unwrap().unwrap().body["display_name"], "Bob Patel");

    handle.shutdown().await.unwrap();
}

//! Integration tests for Multi-User M6.2b Owner-only `/api/v1/audit/export`
//! (`state/http/src/audit_export.rs`).

use async_trait::async_trait;
use impromptu_core::redact::{register_secret_literal, unregister_secret_literal};
use impromptu_store::orm::{
    ColSpec, ColType, FilterOp, RowData, SqlVal, TableSchema, TableSpec,
};
use impromptu_store::{
    epoch_now_ms, Caller, CommitError, CommitMeta, CommitOp, CommitResult, EventsPageQuery,
    EventsPageResult, Handle, MemoryBackend, Node, Precondition, Store, StoreBackend, StoreEvent,
    StoreRead, StoreReadResult, StoreServerAuth, StoreSubscription, TableQuery,
};
use impromptu_store_http::{
    AuditExportBundle, AuthBackend, AuthCredential, AuthError, AuthScope, AuthTransport,
    AuthenticatedIdentity, DeviceAuthStore, DeviceScope, DigestTokenAuthBackend,
    PairExchangeInput, PairStartInput, Principal, StoreHttpHandle, StoreHttpServer, TokenGrant,
    DEVICES_DB_FILENAME, INVITES_DB_FILENAME, SCOPED_TOKENS_DB_FILENAME, STORE_UID_HEADER,
};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .expect("reqwest client")
}

fn store_members_spec() -> TableSpec {
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec {
                name: "external_iss".into(),
                ty: ColType::Text,
                nullable: true,
            },
            ColSpec {
                name: "external_sub".into(),
                ty: ColType::Text,
                nullable: true,
            },
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec {
                name: "invited_by".into(),
                ty: ColType::Text,
                nullable: true,
            },
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    }
}

fn channel_acls_spec() -> TableSpec {
    TableSpec {
        name: "channel_acls".into(),
        primary_key: "channel".into(),
        columns: vec![
            ColSpec::new("channel", ColType::Text),
            ColSpec::new("read_roles", ColType::Json),
            ColSpec::new("write_roles", ColType::Json),
            ColSpec::new("allow_principals", ColType::Json),
            ColSpec::new("deny_principals", ColType::Json),
            ColSpec::new("owner_only_write", ColType::Bool),
            ColSpec::new("updated_by", ColType::Text),
        ],
        indexes: vec![],
        versioned: true,
    }
}

fn task_leases_spec() -> TableSpec {
    TableSpec {
        name: "task_leases".into(),
        primary_key: "task_id".into(),
        columns: vec![
            ColSpec::new("task_id", ColType::Text),
            ColSpec::new("runner_id", ColType::Text),
            ColSpec::new("worker_principal", ColType::Text),
            ColSpec::new("fencing_token", ColType::Int),
            ColSpec::new("lease_expires_at_ms", ColType::Int),
            ColSpec::new("status", ColType::Text),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    }
}

fn seed_member(store: &Store, principal: &str, role: &str, status: &str, invited_by: Option<&str>) {
    let now = epoch_now_ms();
    let mut vals = BTreeMap::new();
    vals.insert("principal".into(), SqlVal::Text(principal.into()));
    vals.insert("external_iss".into(), SqlVal::Null);
    vals.insert("external_sub".into(), SqlVal::Null);
    vals.insert("role".into(), SqlVal::Text(role.into()));
    vals.insert("status".into(), SqlVal::Text(status.into()));
    vals.insert(
        "invited_by".into(),
        invited_by.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
    );
    vals.insert("joined_at_ms".into(), SqlVal::Int(now));
    vals.insert("updated_at_ms".into(), SqlVal::Int(now));
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values: vals,
                actor: "human:owner1".into(),
                silent: false,
            }],
        )
        .expect("seed member");
}

async fn spawn_audit_server(
    auth_dir: &Path,
) -> (
    StoreHttpHandle,
    Store,
    String,
    Arc<DeviceAuthStore>,
    String,
    String,
    String,
    String,
) {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(backend);
    store.set_multi_user(true).expect("set multi_user");
    store
        .ensure_table_spec(&store_members_spec())
        .expect("store_members");
    store
        .ensure_table_spec(&channel_acls_spec())
        .expect("channel_acls");
    store
        .ensure_table_spec(&task_leases_spec())
        .expect("task_leases");

    seed_member(&store, "human:owner1", "owner", "active", None);
    seed_member(&store, "human:admin1", "admin", "active", Some("human:owner1"));
    seed_member(&store, "human:member1", "member", "active", Some("human:owner1"));
    seed_member(&store, "human:guest1", "guest", "active", Some("human:admin1"));

    let mut acl_vals = BTreeMap::new();
    acl_vals.insert("channel".into(), SqlVal::Text("sec-ops".into()));
    acl_vals.insert("read_roles".into(), SqlVal::Json(json!(["owner", "admin"])));
    acl_vals.insert("write_roles".into(), SqlVal::Json(json!(["owner"])));
    acl_vals.insert("allow_principals".into(), SqlVal::Json(json!([])));
    acl_vals.insert("deny_principals".into(), SqlVal::Json(json!(["human:guest1"])));
    acl_vals.insert("owner_only_write".into(), SqlVal::Bool(true));
    acl_vals.insert("updated_by".into(), SqlVal::Text("human:owner1".into()));

    let mut lease_vals = BTreeMap::new();
    lease_vals.insert("task_id".into(), SqlVal::Text("task-9001".into()));
    lease_vals.insert("runner_id".into(), SqlVal::Text("runner-alpha".into()));
    lease_vals.insert(
        "worker_principal".into(),
        SqlVal::Text("agent:worker-1".into()),
    );
    lease_vals.insert("fencing_token".into(), SqlVal::Int(7));
    lease_vals.insert("lease_expires_at_ms".into(), SqlVal::Int(9_999_999_999_000));
    lease_vals.insert("status".into(), SqlVal::Text("active".into()));
    lease_vals.insert("updated_at_ms".into(), SqlVal::Int(epoch_now_ms()));

    store
        .commit_as(
            &Caller::store(),
            &[],
            &[
                CommitOp::TablePut {
                    table: "channel_acls".into(),
                    pk: SqlVal::Text("sec-ops".into()),
                    values: acl_vals,
                    actor: "human:owner1".into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: "task_leases".into(),
                    pk: SqlVal::Text("task-9001".into()),
                    values: lease_vals,
                    actor: "human:owner1".into(),
                    silent: false,
                },
            ],
        )
        .expect("seed acl & lease");

    let owner_tok = "owner-bootstrap-secret-audit-0001".to_string();
    let admin_tok = "admin-bootstrap-secret-audit-0002".to_string();
    let member_tok = "member-bootstrap-secret-audit-0003".to_string();
    let guest_tok = "guest-bootstrap-secret-audit-0004".to_string();

    let auth = DigestTokenAuthBackend::new("inst_audit000000000000000000000001");
    auth.insert(
        &owner_tok,
        TokenGrant::bearer(
            Principal::parse("human:owner1").expect("owner"),
            AuthScope::Owner,
        ),
    )
    .expect("insert owner");
    auth.insert(
        &admin_tok,
        TokenGrant::bearer(
            Principal::parse("human:admin1").expect("admin"),
            AuthScope::Peer,
        ),
    )
    .expect("insert admin");
    auth.insert(
        &member_tok,
        TokenGrant::bearer(
            Principal::parse("human:member1").expect("member"),
            AuthScope::Peer,
        ),
    )
    .expect("insert member");
    auth.insert(
        &guest_tok,
        TokenGrant::bearer(
            Principal::parse("human:guest1").expect("guest"),
            AuthScope::ReadOnly,
        ),
    )
    .expect("insert guest");

    let device_auth = DeviceAuthStore::open(auth_dir).expect("device_auth");
    let server = StoreHttpServer::from_store(store.clone())
        .server_auth(StoreServerAuth::with_secret([0x55u8; 32], None).with_multi_user(true))
        .auth_backend(Arc::new(auth))
        .device_auth(device_auth.clone())
        .build()
        .expect("build server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    (
        handle,
        store,
        owner_tok,
        Arc::new(device_auth),
        admin_tok,
        member_tok,
        guest_tok,
        "unused".into(),
    )
}

fn collect_auth_db_hashes(path: &Path, hashes: &mut Vec<String>) {
    if let Ok(raw) = std::fs::read_to_string(path) {
        if let Ok(val) = serde_json::from_str::<Value>(&raw) {
            extract_hash_strings(&val, hashes);
        }
    }
}

fn extract_hash_strings(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if kl.contains("hash") || kl == "digest" {
                    if let Some(s) = v.as_str() {
                        if s.len() >= 16 {
                            out.push(s.to_string());
                        }
                    } else if let Some(arr) = v.as_array() {
                        for item in arr {
                            if let Some(s) = item.as_str() {
                                if s.len() >= 16 {
                                    out.push(s.to_string());
                                }
                            }
                        }
                    }
                }
                extract_hash_strings(v, out);
            }
        }
        Value::Array(arr) => {
            for item in arr {
                extract_hash_strings(item, out);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn audit_export_owner_json_ndjson_pagination_and_secret_hygiene() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&auth_dir).expect("mkdir");
    let (handle, store, owner_tok, device_auth, _admin, _member, _guest, _) =
        spawn_audit_server(&auth_dir).await;
    let uid = store.sync_meta().expect("sync_meta").store_uid;
    let client = http_client();

    // Pair a ReadOnly device for owner1 (also validates secret hygiene on DeviceSummary).
    let pair = device_auth
        .start_pairing(PairStartInput {
            principal: "human:owner1".into(),
            scope: impromptu_store_http::DeviceScope::ReadOnly,
            label: Some("readonly-tablet".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: device_auth.instance_id().to_string(),
        })
        .expect("start pairing");
    let ro_dev = device_auth
        .exchange_pairing(
            PairExchangeInput {
                code: pair.code.clone(),
                device_label: Some("readonly-tablet".into()),
                platform: Some("ios".into()),
                app_version: None,
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            device_auth.instance_id(),
        )
        .expect("exchange pairing");

    // Mint an owner RW scoped token + an invite + emit an event containing secret-like strings.
    let minted_owner: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "principal": "human:owner1", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner_scoped_acc = minted_owner["access_token"].as_str().unwrap().to_string();
    let owner_scoped_ref = minted_owner["refresh_token"].as_str().unwrap().to_string();

    let inv_resp: Value = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member", "ttl_secs": 600, "label": "onboarding" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw_invite_tok = inv_resp["invite_token"].as_str().unwrap().to_string();
    let invite_id = inv_resp["invite_id"].as_str().unwrap().to_string();

    // Commit two Store events, one containing a URI password, a `token` key, and an embedded `imps1.` token.
    let fake_inline_scoped = "imps1.0123456789abcdef0123456789abcdef.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    store
        .commit_as(
            &Caller::human("owner1").expect("caller"),
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("audit:note:1".into()),
                    tags: vec!["audit".into()],
                    owner: "human:owner1".into(),
                    body: json!({
                        "url": "postgres://alice:supersecretpgpass@db.example.internal:5432/imp",
                        "token": "raw-secret-token-value",
                        "password": "raw-password-value",
                        "note": format!("leak-check {fake_inline_scoped}")
                    }),
                },
                CommitOp::PutNode {
                    id: Some("audit:note:2".into()),
                    tags: vec!["audit".into()],
                    owner: "human:owner1".into(),
                    body: json!({ "msg": "second clean audit event" }),
                },
            ],
        )
        .expect("commit audit test nodes");

    // 1. Export JSON using pinned owner scoped token + X-Imp-Store-Uid header.
    let json_resp = client
        .get(format!("{}/api/v1/audit/export?format=json", handle.base_url()))
        .bearer_auth(&owner_scoped_acc)
        .header(STORE_UID_HEADER, &uid)
        .send()
        .await
        .unwrap();
    assert_eq!(json_resp.status(), StatusCode::OK);
    let json_text = json_resp.text().await.unwrap();
    let bundle: AuditExportBundle = serde_json::from_str(&json_text).expect("parse AuditExportBundle");
    assert!(bundle.ok);
    assert_eq!(bundle.format, "json");
    assert_eq!(bundle.store_uid, uid);
    assert_eq!(bundle.exported_by, "human:owner1");
    assert!(bundle.exported_at_ms > 0);
    assert_eq!(bundle.store_members.len(), 4);
    assert_eq!(bundle.store_members[0].principal, "human:admin1");
    assert_eq!(bundle.channel_acls.len(), 1);
    assert_eq!(bundle.channel_acls[0].channel, "sec-ops");
    assert_eq!(bundle.task_leases.len(), 1);
    assert_eq!(bundle.task_leases[0].task_id, "task-9001");
    assert_eq!(bundle.task_leases[0].fencing_token, 7);
    assert_eq!(bundle.invites.len(), 1);
    assert_eq!(bundle.invites[0].invite_id, invite_id);
    assert!(!bundle.tokens.is_empty());
    assert_eq!(bundle.devices.len(), 1);
    assert!(!bundle.events.is_empty());

    // 2. Verify secret-free guarantee across BOTH JSON and NDJSON exports.
    let ndjson_resp = client
        .get(format!("{}/api/v1/audit/export?format=ndjson", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(ndjson_resp.status(), StatusCode::OK);
    let ct = ndjson_resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(ct.starts_with("application/x-ndjson"), "content-type={ct}");
    let ndjson_text = ndjson_resp.text().await.unwrap();
    let lines: Vec<Value> = ndjson_text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("valid ndjson line"))
        .collect();
    assert_eq!(lines[0]["record_type"], "metadata");
    assert_eq!(lines[0]["store_uid"], uid);
    assert_eq!(
        lines.iter().filter(|l| l["record_type"] == "store_member").count(),
        4
    );
    assert_eq!(
        lines.iter().filter(|l| l["record_type"] == "channel_acl").count(),
        1
    );
    assert_eq!(
        lines.iter().filter(|l| l["record_type"] == "task_lease").count(),
        1
    );
    assert_eq!(
        lines.iter().filter(|l| l["record_type"] == "invite").count(),
        1
    );
    assert_eq!(
        lines.iter().filter(|l| l["record_type"] == "event").count(),
        bundle.events.len()
    );

    let mut forbidden_secrets = vec![
        owner_tok.clone(),
        owner_scoped_acc.clone(),
        owner_scoped_ref.clone(),
        raw_invite_tok.clone(),
        ro_dev.access_token.clone(),
        ro_dev.refresh_token.clone(),
        pair.code.clone(),
        "supersecretpgpass".to_string(),
        "raw-secret-token-value".to_string(),
        "raw-password-value".to_string(),
        fake_inline_scoped.to_string(),
        "token_hash".to_string(),
        "refresh_token_hash".to_string(),
        "retired_refresh_hashes".to_string(),
    ];
    collect_auth_db_hashes(&auth_dir.join(SCOPED_TOKENS_DB_FILENAME), &mut forbidden_secrets);
    collect_auth_db_hashes(&auth_dir.join(INVITES_DB_FILENAME), &mut forbidden_secrets);
    collect_auth_db_hashes(&auth_dir.join(DEVICES_DB_FILENAME), &mut forbidden_secrets);
    assert!(forbidden_secrets.len() > 14, "expected auth DB hashes to be collected");

    for secret in &forbidden_secrets {
        assert!(
            !json_text.contains(secret),
            "JSON audit export leaked forbidden secret/hash '{secret}'"
        );
        assert!(
            !ndjson_text.contains(secret),
            "NDJSON audit export leaked forbidden secret/hash '{secret}'"
        );
    }

    // 3. Verify since_seq & limit pagination across all events.
    let total_events = bundle.events.len();
    assert!(total_events >= 3);
    let mut cursor = 0u64;
    let mut paged_seqs = Vec::new();
    loop {
        let page: AuditExportBundle = client
            .get(format!(
                "{}/api/v1/audit/export?since_seq={cursor}&limit=2",
                handle.base_url()
            ))
            .bearer_auth(&owner_tok)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(page.events.len() <= 2);
        for ev in &page.events {
            assert!(ev.seq > cursor);
            paged_seqs.push(ev.seq);
        }
        if !page.has_more_events {
            break;
        }
        assert!(page.next_since_seq > cursor);
        cursor = page.next_since_seq;
    }
    let expected_seqs: Vec<u64> = bundle.events.iter().map(|e| e.seq).collect();
    assert_eq!(paged_seqs, expected_seqs);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn audit_export_fails_closed_for_non_owners_child_ro_revoked_and_uid_mismatch() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&auth_dir).expect("mkdir");
    let (handle, store, owner_tok, device_auth, admin_tok, member_tok, guest_tok, _) =
        spawn_audit_server(&auth_dir).await;
    let uid = store.sync_meta().expect("sync_meta").store_uid;
    let client = http_client();

    // Unauthenticated -> 401.
    let unauth = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Admin, Member, Guest -> 403 Forbidden.
    for (label, tok) in [("admin", &admin_tok), ("member", &member_tok), ("guest", &guest_tok)] {
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "{label} must fail 403");
    }

    // Attenuated agent:owner1--lead child token -> 403 Forbidden.
    let child_resp: Value = client
        .post(format!("{}/api/v1/tokens/child", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "agent_principal": "agent:owner1--lead", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let child_tok = child_resp["access_token"].as_str().unwrap();
    let child_res = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(child_tok)
        .header(STORE_UID_HEADER, &uid)
        .send()
        .await
        .unwrap();
    assert_eq!(child_res.status(), StatusCode::FORBIDDEN);

    // Owner RO scoped token -> 403 Forbidden.
    let ro_resp: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "principal": "human:owner1", "mode": "ro" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ro_tok = ro_resp["access_token"].as_str().unwrap();
    let ro_res = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(ro_tok)
        .header(STORE_UID_HEADER, &uid)
        .send()
        .await
        .unwrap();
    assert_eq!(ro_res.status(), StatusCode::FORBIDDEN);

    // Owner ReadOnly paired device token -> 403 Forbidden.
    let pair = device_auth
        .start_pairing(PairStartInput {
            principal: "human:owner1".into(),
            scope: impromptu_store_http::DeviceScope::ReadOnly,
            label: Some("ro-device".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: device_auth.instance_id().to_string(),
        })
        .unwrap();
    let dev_ro = device_auth
        .exchange_pairing(
            PairExchangeInput {
                code: pair.code,
                device_label: Some("ro-device".into()),
                platform: None,
                app_version: None,
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            device_auth.instance_id(),
        )
        .unwrap();
    let dev_ro_res = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(&dev_ro.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(dev_ro_res.status(), StatusCode::FORBIDDEN);

    // Mint RW scoped owner token: missing X-Imp-Store-Uid -> 403, wrong X-Imp-Store-Uid -> 403.
    let rw_resp: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "principal": "human:owner1", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rw_tok = rw_resp["access_token"].as_str().unwrap();
    let rw_id = rw_resp["token_id"].as_str().unwrap();

    let missing_uid = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(rw_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_uid.status(), StatusCode::FORBIDDEN);

    let wrong_uid = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(rw_tok)
        .header(STORE_UID_HEADER, "ffffffffffffffffffffffffffffffff")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_uid.status(), StatusCode::FORBIDDEN);

    // Wrong X-Imp-Store-Uid with unpinned static owner token -> 403.
    let static_wrong_uid = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(&owner_tok)
        .header(STORE_UID_HEADER, "00000000000000000000000000000000")
        .send()
        .await
        .unwrap();
    assert_eq!(static_wrong_uid.status(), StatusCode::FORBIDDEN);

    // Invalid query parameters -> 400 Bad Request.
    for qs in ["format=xml", "limit=0", "since_seq=abc", "bogus=1"] {
        let bad = client
            .get(format!("{}/api/v1/audit/export?{qs}", handle.base_url()))
            .bearer_auth(&owner_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::BAD_REQUEST, "qs={qs}");
    }

    // Revoke the Owner scoped token -> 403 Forbidden.
    let rev = client
        .delete(format!("{}/api/v1/tokens/{rw_id}", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), StatusCode::OK);

    let after_rev = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(rw_tok)
        .header(STORE_UID_HEADER, &uid)
        .send()
        .await
        .unwrap();
    assert_eq!(after_rev.status(), StatusCode::FORBIDDEN);

    // Mark owner1 revoked in store_members -> static owner token also fails closed with 403.
    seed_member(&store, "human:owner1", "owner", "revoked", None);
    let after_member_rev = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(after_member_rev.status(), StatusCode::FORBIDDEN);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn audit_export_handles_absent_optional_tables_cleanly() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(backend);
    let owner_tok = "solo-owner-tok-0001".to_string();
    let auth = DigestTokenAuthBackend::new("inst_empty_audit_000000000000001");
    auth.insert(
        &owner_tok,
        TokenGrant::bearer(
            Principal::parse("human:owner").expect("owner"),
            AuthScope::Owner,
        ),
    )
    .unwrap();
    let server = StoreHttpServer::from_store(store.clone())
        .auth_backend(Arc::new(auth))
        .build()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let handle = server.spawn(listener).unwrap();

    let bundle: AuditExportBundle = http_client()
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(bundle.ok);
    assert!(bundle.store_members.is_empty());
    assert!(bundle.channel_acls.is_empty());
    assert!(bundle.task_leases.is_empty());
    assert!(bundle.invites.is_empty());

    handle.shutdown().await.unwrap();
}

struct SecretSlotGuard(&'static str);

impl Drop for SecretSlotGuard {
    fn drop(&mut self) {
        unregister_secret_literal(self.0);
    }
}

type TableQueryHook = Box<
    dyn FnMut(
            &TableSpec,
            &TableQuery,
            &MemoryBackend,
        ) -> Option<Result<Option<StoreReadResult>, String>>
        + Send,
>;
type EventsPageHook =
    Box<dyn FnMut(&EventsPageQuery, &MemoryBackend) -> Result<EventsPageResult, String> + Send>;
type IsActiveHook = Box<dyn FnMut(&AuthenticatedIdentity) -> Result<bool, AuthError> + Send>;

#[derive(Default)]
struct AuditFaultState {
    recorded_table_queries: Vec<(String, TableQuery)>,
    recorded_event_queries: Vec<EventsPageQuery>,
    table_query_hook: Option<TableQueryHook>,
    events_page_hook: Option<EventsPageHook>,
    fail_node_reads: BTreeMap<String, String>,
    node_overrides: BTreeMap<String, Option<Node>>,
    unexpected_node_read: Option<String>,
}

#[derive(Clone)]
struct AuditFaultBackend {
    inner: MemoryBackend,
    state: Arc<Mutex<AuditFaultState>>,
}

impl AuditFaultBackend {
    fn new() -> Self {
        Self {
            inner: MemoryBackend::new(),
            state: Arc::new(Mutex::new(AuditFaultState::default())),
        }
    }
}

impl StoreBackend for AuditFaultBackend {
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

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            let st = self.state.lock().unwrap();
            if let Some(msg) = st.fail_node_reads.get(id) {
                return Err(msg.clone());
            }
            if st.unexpected_node_read.as_deref() == Some(id.as_str()) {
                return Ok(StoreReadResult::HeadSeq(0));
            }
            if let Some(node) = st.node_overrides.get(id) {
                return Ok(StoreReadResult::Node(node.clone()));
            }
        }
        self.inner.read(req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if let StoreRead::TableQuery {
            ref table,
            ref query,
        } = req
        {
            let mut st = self.state.lock().unwrap();
            st.recorded_table_queries
                .push((table.clone(), query.clone()));
            if let Some(ref mut hook) = st.table_query_hook {
                if let Some(res) = hook(spec, query, &self.inner) {
                    return res;
                }
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }

    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        let mut st = self.state.lock().unwrap();
        st.recorded_event_queries.push(req.clone());
        if let Some(ref mut hook) = st.events_page_hook {
            return hook(req, &self.inner);
        }
        drop(st);
        self.inner.query_events_page(req)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        self.inner.subscribe_all()
    }
}

struct HookedAuthBackend {
    tokens: BTreeMap<String, (Principal, AuthScope)>,
    on_is_active: Mutex<Option<IsActiveHook>>,
}

impl HookedAuthBackend {
    fn new(entries: &[(&str, &str, AuthScope)]) -> Self {
        let tokens = entries
            .iter()
            .map(|(tok, principal, scope)| {
                (
                    (*tok).to_string(),
                    (Principal::parse(principal).expect("principal"), *scope),
                )
            })
            .collect();
        Self {
            tokens,
            on_is_active: Mutex::new(None),
        }
    }

    fn set_is_active(&self, hook: Option<IsActiveHook>) {
        *self.on_is_active.lock().unwrap() = hook;
    }
}

#[async_trait]
impl AuthBackend for HookedAuthBackend {
    fn instance_id(&self) -> &str {
        "inst_audit_hook_0000000000000001"
    }

    async fn authenticate(
        &self,
        credential: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        let Some((principal, scope)) = self.tokens.get(credential.secret()) else {
            return Err(AuthError::InvalidCredential);
        };
        Ok(AuthenticatedIdentity::new(
            principal.clone(),
            *scope,
            AuthTransport::Bearer,
        ))
    }

    async fn is_active(&self, identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        let mut guard = self.on_is_active.lock().unwrap();
        match guard.as_mut() {
            Some(hook) => hook(identity),
            None => Ok(true),
        }
    }
}

async fn spawn_fault_server(
    fault: &AuditFaultBackend,
    auth: Arc<dyn AuthBackend>,
    server_multi_user: bool,
) -> (StoreHttpHandle, Store) {
    let store = Store::from_backend(Arc::new(fault.clone()));
    let server = StoreHttpServer::from_store(store.clone())
        .server_auth(
            StoreServerAuth::with_secret([0x66u8; 32], None).with_multi_user(server_multi_user),
        )
        .auth_backend(auth)
        .build()
        .expect("build fault server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    (handle, store)
}

fn make_member_row(principal: &str, role: &str, status: &str) -> RowData {
    RowData {
        columns: BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Null),
            ("joined_at_ms".into(), SqlVal::Int(1_000)),
            ("updated_at_ms".into(), SqlVal::Int(2_000)),
        ]),
        version: Some(1),
        updated_at: Some(2_000),
    }
}

fn make_acl_row(channel: &str) -> RowData {
    RowData {
        columns: BTreeMap::from([
            ("channel".into(), SqlVal::Text(channel.into())),
            ("read_roles".into(), SqlVal::Json(json!(["owner"]))),
            ("write_roles".into(), SqlVal::Json(json!(["owner"]))),
            ("allow_principals".into(), SqlVal::Json(json!([]))),
            ("deny_principals".into(), SqlVal::Json(json!([]))),
            ("owner_only_write".into(), SqlVal::Bool(true)),
            ("updated_by".into(), SqlVal::Text("human:owner1".into())),
        ]),
        version: Some(1),
        updated_at: Some(1_000),
    }
}

fn make_lease_row(task_id: &str) -> RowData {
    RowData {
        columns: BTreeMap::from([
            ("task_id".into(), SqlVal::Text(task_id.into())),
            ("runner_id".into(), SqlVal::Text("runner-1".into())),
            ("worker_principal".into(), SqlVal::Text("agent:w1".into())),
            ("fencing_token".into(), SqlVal::Int(3)),
            ("lease_expires_at_ms".into(), SqlVal::Int(9_000)),
            ("status".into(), SqlVal::Text("active".into())),
            ("updated_at_ms".into(), SqlVal::Int(1_000)),
        ]),
        version: Some(1),
        updated_at: Some(1_000),
    }
}

fn gt_cursor<'a>(query: &'a TableQuery, pk: &str) -> Option<&'a str> {
    query.filters.iter().find_map(|f| match &f.op {
        FilterOp::Gt(SqlVal::Text(s)) if f.column == pk => Some(s.as_str()),
        _ => None,
    })
}

fn slice_synthetic_rows(
    total: usize,
    prefix: &str,
    pk_col: &str,
    query: &TableQuery,
    build: impl Fn(&str) -> RowData,
) -> Vec<RowData> {
    let lim = query.limit.unwrap_or(500).clamp(1, 5_000);
    let cursor = gt_cursor(query, pk_col);
    let start = match cursor {
        None => 0,
        Some(c) => {
            let mut lo = 0usize;
            let mut hi = total;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let key = format!("{prefix}{mid:05}");
                if key.as_str() <= c {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            lo
        }
    };
    (start..total)
        .take(lim)
        .map(|i| build(&format!("{prefix}{i:05}")))
        .collect()
}

fn is_populated_probe(table: &str, query: &TableQuery) -> bool {
    table == "store_members"
        && query.limit == Some(1)
        && query.filters.is_empty()
        && query.order_by.is_empty()
}

fn put_node_as_store(store: &Store, id: &str, tags: &[&str], body: Value) {
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: "store".into(),
                body,
            }],
        )
        .expect("put node");
}

#[tokio::test]
async fn audit_export_redacts_secrets_uris_normalized_keys_collisions_and_summaries() {
    const REG_SLOT: &str = "audit_export_test_registered_uri_secret";
    let reg_uri_secret = "postgres://reguser77:regpass99@regdb.example.test:5432/imp";
    assert!(register_secret_literal(REG_SLOT, reg_uri_secret));
    let _guard = SecretSlotGuard(REG_SLOT);

    let tmp = tempfile::tempdir().expect("tempdir");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&auth_dir).expect("mkdir");
    let (handle, store, owner_tok, device_auth, _admin, _member, _guest, _) =
        spawn_audit_server(&auth_dir).await;
    let client = http_client();

    let impx_short_ok = "impx1.short77";
    let impx_exact_8 = "impx1.abcdefgh";
    let impx_long = "impx1.0123456789abcdef.macpart99";
    let pem_body = "c3ludGhldGljLWF1ZGl0LXBlbS1ib2R5LTAxMjM=";
    let pem_block = format!(
        "-----BEGIN {}-----\n{pem_body}\n-----END {}-----",
        "PRIVATE KEY", "PRIVATE KEY"
    );
    let api_key = format!("{}{}", "sk-proj-", "auditfake0123456789");
    let bearer_tok = "audit-bearer-tok-987654";

    let inv_label_secret = "impx1.invlbl123456";
    let dev_label_secret = "impx1.devlbl123456";
    let dev_plat_secret = "impx1.plat123456";
    let dev_ver_secret = "impx1.appv123456";
    let dev_rev_secret = "impx1.revr12345678";
    let mem_iss_secret = "impx1.memiss123456";
    let mem_sub_secret = "impx1.memsub123456";
    let mem_inv_secret = "impx1.meminv123456";

    // Seed a member carrying secrets in external_iss, external_sub, and invited_by.
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text("human:sso1".into()),
                values: BTreeMap::from([
                    ("principal".into(), SqlVal::Text("human:sso1".into())),
                    (
                        "external_iss".into(),
                        SqlVal::Text(format!("https://idp.example.test/{mem_iss_secret}")),
                    ),
                    (
                        "external_sub".into(),
                        SqlVal::Text(format!("sub-{mem_sub_secret}")),
                    ),
                    ("role".into(), SqlVal::Text("member".into())),
                    ("status".into(), SqlVal::Text("active".into())),
                    (
                        "invited_by".into(),
                        SqlVal::Text(format!("note {mem_inv_secret}")),
                    ),
                    ("joined_at_ms".into(), SqlVal::Int(1_000)),
                    ("updated_at_ms".into(), SqlVal::Int(2_000)),
                ]),
                actor: "human:owner1".into(),
                silent: false,
            }],
        )
        .expect("seed sso member");

    // Create an invite carrying a secret in label.
    let inv_resp = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({
            "role": "member",
            "ttl_secs": 600,
            "label": format!("team {inv_label_secret}"),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(inv_resp.status(), StatusCode::OK);

    // Pair and revoke a device carrying secrets in label, platform, app_version, and revoke_reason.
    let pair = device_auth
        .start_pairing(PairStartInput {
            principal: "human:owner1".into(),
            scope: DeviceScope::ReadOnly,
            label: Some(format!("dev {dev_label_secret}")),
            ttl_secs: 300,
            base_url: None,
            instance_id: device_auth.instance_id().to_string(),
        })
        .expect("start pairing");
    let dev = device_auth
        .exchange_pairing(
            PairExchangeInput {
                code: pair.code,
                device_label: Some(format!("dev {dev_label_secret}")),
                platform: Some(format!("os-{dev_plat_secret}")),
                app_version: Some(format!("1.0-{dev_ver_secret}")),
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            device_auth.instance_id(),
        )
        .expect("exchange pairing");
    device_auth.revoke_device(&dev.device_id).expect("revoke");
    let dev_db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let mut dev_db: Value =
        serde_json::from_str(&std::fs::read_to_string(&dev_db_path).unwrap()).unwrap();
    dev_db["devices"][0]["revoke_reason"] = json!(format!("rotated {dev_rev_secret}"));
    std::fs::write(&dev_db_path, serde_json::to_vec(&dev_db).unwrap()).unwrap();

    // Commit an event whose inline body exercises every redaction path.
    let sensitive_vals = [
        "val-access-tok-1",
        "val-set-cookie-2",
        "val-token-hash-3",
        "val-pairing-code-4",
        "val-code-verifier-5",
        "val-ui-sess-snake-6",
        "val-ui-dev-snake-7",
        "val-ui-sess-camel-8",
        "val-ui-dev-camel-9",
        "val-ui-sess-kebab-10",
        "val-custom-secret-hash-11",
        "val-my-digest-12",
        "val-directive-hdr-13",
        "hidden-prescrub-key-val-14",
    ];
    store
        .commit_as(
            &Caller::human("owner1").expect("caller"),
            &[],
            &[CommitOp::PutNode {
                id: Some("audit:redact:1".into()),
                tags: vec!["audit".into()],
                owner: "human:owner1".into(),
                body: json!({
                    "impx_short": impx_short_ok,
                    "impx_text": format!("a={impx_exact_8} b={impx_long}"),
                    "pem": pem_block,
                    "api": format!("key is {api_key}"),
                    "bearer_line": format!("Bearer {bearer_tok}"),
                    "reg_uri": format!("dsn={reg_uri_secret}"),
                    "multi_at_1": "postgres://alice:firstpw11@tailpw22@db.example.test:5432/imp",
                    "multi_at_2": "postgres://bob@realm:realmpw33@db2.example.test:5432/imp",
                    "query_pw": "postgres://db3.example.test:5432/imp?password=querypw44&sslmode=require",
                    "query_pw_enc": "postgres://db4.example.test:5432/imp?p%61ssword=encquerypw55",
                    "query_pw_dollar": "postgres://db5.example.test:5432/imp?password=$dollarpw66",
                    "accessToken": sensitive_vals[0],
                    "set-cookie": sensitive_vals[1],
                    "tokenHash": sensitive_vals[2],
                    "pairingCode": sensitive_vals[3],
                    "codeVerifier": sensitive_vals[4],
                    "imp_ui_session": sensitive_vals[5],
                    "imp_ui_device": sensitive_vals[6],
                    "impUiSession": sensitive_vals[7],
                    "impUiDevice": sensitive_vals[8],
                    "imp-ui-session": sensitive_vals[9],
                    "customSecretHash": sensitive_vals[10],
                    "my-digest": sensitive_vals[11],
                    "x-imp-directive-token": sensitive_vals[12],
                    "fencing_token": 42,
                    "fencingToken": 43,
                    "fencing-token": 44,
                    "pair_collisions": {
                        "impx1.pair22222222": "v2",
                        "impx1.pair11111111": "v1",
                    },
                    "key_collisions": {
                        "impx1.keybbbb2222": "keep-second-val",
                        "impx1.keyaaaa1111_token": sensitive_vals[13],
                        "[REDACTED]": "keep-literal-1",
                        "[REDACTED]#2": "keep-literal-2",
                    },
                }),
            }],
        )
        .expect("commit redaction node");

    let json_text = client
        .get(format!("{}/api/v1/audit/export?format=json", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let ndjson_text = client
        .get(format!("{}/api/v1/audit/export?format=ndjson", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let mut forbidden = vec![
        impx_exact_8,
        impx_long,
        pem_body,
        api_key.as_str(),
        bearer_tok,
        "reguser77",
        "regpass99",
        "regdb.example.test",
        "firstpw11",
        "tailpw22",
        "realmpw33",
        "querypw44",
        "encquerypw55",
        "dollarpw66",
        "pair11111111",
        "pair22222222",
        "keyaaaa1111",
        "keybbbb2222",
        inv_label_secret,
        dev_label_secret,
        dev_plat_secret,
        dev_ver_secret,
        dev_rev_secret,
        mem_iss_secret,
        mem_sub_secret,
        mem_inv_secret,
    ];
    forbidden.extend(sensitive_vals);
    for secret in forbidden {
        assert!(!json_text.contains(secret), "JSON leaked '{secret}'");
        assert!(!ndjson_text.contains(secret), "NDJSON leaked '{secret}'");
    }

    let bundle: AuditExportBundle = serde_json::from_str(&json_text).expect("parse bundle");
    let sso = bundle
        .store_members
        .iter()
        .find(|m| m.principal == "human:sso1")
        .expect("sso1 member");
    assert_eq!(
        sso.external_iss.as_deref(),
        Some("https://idp.example.test/[REDACTED]")
    );
    assert_eq!(sso.external_sub.as_deref(), Some("sub-[REDACTED]"));
    assert_eq!(sso.invited_by.as_deref(), Some("note [REDACTED]"));
    assert_eq!(bundle.invites[0].label.as_deref(), Some("team [REDACTED]"));
    assert_eq!(bundle.devices[0].label, "dev [REDACTED]");
    assert_eq!(bundle.devices[0].platform.as_deref(), Some("os-[REDACTED]"));
    assert_eq!(
        bundle.devices[0].app_version.as_deref(),
        Some("1.0-[REDACTED]")
    );
    assert_eq!(
        bundle.devices[0].revoke_reason.as_deref(),
        Some("rotated [REDACTED]")
    );

    let ev = bundle
        .events
        .iter()
        .find(|e| e.payload.get("id").and_then(Value::as_str) == Some("audit:redact:1"))
        .expect("redaction event present");
    let body = &ev.payload["body"];
    assert_eq!(body["impx_short"], impx_short_ok);
    assert_eq!(body["fencing_token"], 42);
    assert_eq!(body["fencingToken"], 43);
    assert_eq!(body["fencing-token"], 44);
    assert_eq!(body["accessToken"], "[REDACTED]");
    assert_eq!(body["set-cookie"], "[REDACTED]");
    assert_eq!(body["tokenHash"], "[REDACTED]");
    assert_eq!(body["pairingCode"], "[REDACTED]");
    assert_eq!(body["codeVerifier"], "[REDACTED]");
    assert_eq!(body["impUiSession"], "[REDACTED]");
    assert_eq!(body["impUiDevice"], "[REDACTED]");
    assert_eq!(
        body["multi_at_1"],
        "postgres://[REDACTED]@db.example.test:5432/imp"
    );
    assert_eq!(
        body["multi_at_2"],
        "postgres://[REDACTED]@db2.example.test:5432/imp"
    );
    assert_eq!(body["reg_uri"], "dsn=[REDACTED]");
    assert_eq!(
        body["pair_collisions"],
        json!({ "[REDACTED]": "v1", "[REDACTED]#2": "v2" })
    );
    assert_eq!(
        body["key_collisions"],
        json!({
            "[REDACTED]": "keep-literal-1",
            "[REDACTED]#2": "keep-literal-2",
            "[REDACTED]#3": "[REDACTED]",
            "[REDACTED]#4": "keep-second-val",
        })
    );

    let ndjson_ev = ndjson_text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|l| {
            l["record_type"] == "event"
                && l["event"]["payload"].get("id").and_then(Value::as_str)
                    == Some("audit:redact:1")
        })
        .expect("ndjson redaction event");
    assert_eq!(&ndjson_ev["event"]["payload"]["body"], body);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn audit_export_paginates_tables_signals_truncation_and_rejects_anomalies() {
    let fault = AuditFaultBackend::new();
    let auth = Arc::new(HookedAuthBackend::new(&[(
        "owner-tok",
        "human:owner1",
        AuthScope::Owner,
    )]));
    let (handle, store) = spawn_fault_server(&fault, auth, false).await;
    store
        .ensure_table_spec(&task_leases_spec())
        .expect("task_leases");
    let client = http_client();

    // 1. Seed 520 real rows in MemoryBackend with leading/trailing whitespace PKs,
    // including a whitespace-padded PK right at the 500th row boundary (index 499).
    let mut ops = Vec::with_capacity(520);
    for i in 0..520 {
        let pk = if i == 499 {
            "  item-0499  ".to_string()
        } else if i < 505 {
            format!("  item-{i:04}")
        } else {
            format!("item-{i:04} ")
        };
        ops.push(CommitOp::TablePut {
            table: "task_leases".into(),
            pk: SqlVal::Text(pk.clone()),
            values: make_lease_row(&pk).columns,
            actor: "human:owner1".into(),
            silent: true,
        });
    }
    for chunk in ops.chunks(100) {
        store
            .commit_as(&Caller::store(), &[], chunk)
            .expect("seed lease chunk");
    }

    fault.state.lock().unwrap().recorded_table_queries.clear();
    let resp = client
        .get(format!("{}/api/v1/audit/export?format=json", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let val: Value = resp.json().await.unwrap();
    assert_eq!(val["task_leases"].as_array().unwrap().len(), 520);
    assert!(
        val.get("truncated_tables").is_none(),
        "truncated_tables must be omitted when <= 10,000"
    );

    let lease_queries: Vec<TableQuery> = fault
        .state
        .lock()
        .unwrap()
        .recorded_table_queries
        .iter()
        .filter(|(t, _)| t == "task_leases")
        .map(|(_, q)| q.clone())
        .collect();
    assert_eq!(lease_queries.len(), 2, "expected 2 500-row pages");
    assert_eq!(lease_queries[0].limit, Some(500));
    assert_eq!(lease_queries[0].order_by.len(), 1);
    assert_eq!(lease_queries[0].order_by[0].column, "task_id");
    assert!(!lease_queries[0].order_by[0].desc);
    assert!(lease_queries[0].filters.is_empty());
    assert_eq!(lease_queries[1].limit, Some(500));
    assert_eq!(
        gt_cursor(&lease_queries[1], "task_id"),
        Some("  item-0499  "),
        "cursor must preserve raw untrimmed PK"
    );

    // 2. Exact 10,000 rows: all returned, 1-row overflow probe empty, truncated_tables omitted.
    {
        let mut st = fault.state.lock().unwrap();
        st.recorded_table_queries.clear();
        st.table_query_hook = Some(Box::new(|spec, query, _| {
            if spec.name == "task_leases" {
                let rows =
                    slice_synthetic_rows(10_000, "lease-", "task_id", query, make_lease_row);
                return Some(Ok(Some(StoreReadResult::TableRows(rows))));
            }
            None
        }));
    }
    let exact_val: Value = client
        .get(format!("{}/api/v1/audit/export?format=json", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(exact_val["task_leases"].as_array().unwrap().len(), 10_000);
    assert!(exact_val.get("truncated_tables").is_none());
    let exact_bundle: AuditExportBundle =
        serde_json::from_value(exact_val).expect("parse exact bundle");
    assert!(exact_bundle.truncated_tables.is_empty());
    let probe_limits: Vec<Option<usize>> = fault
        .state
        .lock()
        .unwrap()
        .recorded_table_queries
        .iter()
        .filter(|(t, _)| t == "task_leases")
        .map(|(_, q)| q.limit)
        .collect();
    assert_eq!(probe_limits.len(), 21);
    assert!(probe_limits[..20].iter().all(|&l| l == Some(500)));
    assert_eq!(probe_limits[20], Some(1));

    let exact_ndjson = client
        .get(format!("{}/api/v1/audit/export?format=ndjson", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let exact_meta: Value = serde_json::from_str(exact_ndjson.lines().next().unwrap()).unwrap();
    assert!(exact_meta.get("truncated_tables").is_none());

    // 3. 10,001 rows in both store_members and channel_acls (read order is store_members then
    // channel_acls): exactly 10,000 rows each and sorted truncated_tables in JSON & NDJSON.
    store
        .ensure_table_spec(&store_members_spec())
        .expect("store_members");
    seed_member(&store, "human:owner1", "owner", "active", None);
    {
        let mut st = fault.state.lock().unwrap();
        st.table_query_hook = Some(Box::new(|spec, query, _| {
            if is_populated_probe(&spec.name, query) {
                return None;
            }
            match spec.name.as_str() {
                "store_members" => {
                    let rows = slice_synthetic_rows(10_001, "human:u", "principal", query, |pk| {
                        make_member_row(pk, "member", "active")
                    });
                    Some(Ok(Some(StoreReadResult::TableRows(rows))))
                }
                "channel_acls" => {
                    let rows = slice_synthetic_rows(10_001, "ch-", "channel", query, make_acl_row);
                    Some(Ok(Some(StoreReadResult::TableRows(rows))))
                }
                "task_leases" => Some(Ok(Some(StoreReadResult::TableRows(Vec::new())))),
                _ => None,
            }
        }));
    }
    let trunc_val: Value = client
        .get(format!("{}/api/v1/audit/export?format=json", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trunc_val["store_members"].as_array().unwrap().len(), 10_000);
    assert_eq!(trunc_val["channel_acls"].as_array().unwrap().len(), 10_000);
    assert_eq!(
        trunc_val["truncated_tables"],
        json!(["channel_acls", "store_members"])
    );
    let trunc_bundle: AuditExportBundle =
        serde_json::from_value(trunc_val).expect("parse truncated bundle");
    assert_eq!(
        trunc_bundle.truncated_tables,
        vec!["channel_acls", "store_members"]
    );

    let trunc_ndjson = client
        .get(format!("{}/api/v1/audit/export?format=ndjson", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let trunc_meta: Value = serde_json::from_str(trunc_ndjson.lines().next().unwrap()).unwrap();
    assert_eq!(
        trunc_meta["truncated_tables"],
        json!(["channel_acls", "store_members"])
    );
    assert_eq!(trunc_meta["counts"]["store_members"], 10_000);
    assert_eq!(trunc_meta["counts"]["channel_acls"], 10_000);

    // 4. Backend anomalies: non-advancing cursor, mid-scan Ok(None), unexpected StoreReadResult.
    for mode in ["stall_full", "stall_short", "mid_none", "unexpected"] {
        fault.state.lock().unwrap().table_query_hook = Some(Box::new(move |spec, query, _| {
            if spec.name != "task_leases" {
                return None;
            }
            let first_page = gt_cursor(query, "task_id").is_none();
            if first_page {
                let rows = (0..500)
                    .map(|i| make_lease_row(&format!("lease-{i:05}")))
                    .collect();
                return Some(Ok(Some(StoreReadResult::TableRows(rows))));
            }
            match mode {
                "stall_full" => {
                    let rows = (0..500)
                        .map(|i| make_lease_row(&format!("lease-{i:05}")))
                        .collect();
                    Some(Ok(Some(StoreReadResult::TableRows(rows))))
                }
                "stall_short" => Some(Ok(Some(StoreReadResult::TableRows(vec![
                    make_lease_row("lease-00499"),
                ])))),
                "mid_none" => Some(Ok(None)),
                _ => Some(Ok(Some(StoreReadResult::HeadSeq(42)))),
            }
        }));
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "anomaly mode {mode} must return 500"
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn audit_export_strict_row_decoding_allows_valid_nulls_and_rejects_malformed() {
    let fault = AuditFaultBackend::new();
    let auth = Arc::new(HookedAuthBackend::new(&[(
        "owner-tok",
        "human:owner1",
        AuthScope::Owner,
    )]));
    let (handle, store) = spawn_fault_server(&fault, auth, false).await;
    store
        .ensure_table_spec(&store_members_spec())
        .expect("store_members");
    seed_member(&store, "human:owner1", "owner", "active", None);
    let client = http_client();

    // Valid nullable/omitted store_members columns and empty updated_by / released lease fields.
    let mut minimal_member = make_member_row("human:minimal", "member", "active");
    for col in [
        "external_iss",
        "external_sub",
        "invited_by",
        "joined_at_ms",
        "updated_at_ms",
    ] {
        minimal_member.columns.remove(col);
    }
    let mut null_member = make_member_row("human:nulled", "member", "active");
    null_member
        .columns
        .insert("joined_at_ms".into(), SqlVal::Null);
    null_member
        .columns
        .insert("updated_at_ms".into(), SqlVal::Null);
    let mut empty_acl = make_acl_row("general");
    empty_acl
        .columns
        .insert("updated_by".into(), SqlVal::Text(String::new()));
    let mut released_lease = make_lease_row("lease-released");
    released_lease
        .columns
        .insert("runner_id".into(), SqlVal::Text(String::new()));
    released_lease
        .columns
        .insert("worker_principal".into(), SqlVal::Text(String::new()));
    released_lease
        .columns
        .insert("status".into(), SqlVal::Text("released".into()));

    fault.state.lock().unwrap().table_query_hook = Some(Box::new(move |spec, query, _| {
        if is_populated_probe(&spec.name, query) {
            return None;
        }
        match spec.name.as_str() {
            "store_members" => Some(Ok(Some(StoreReadResult::TableRows(vec![
                minimal_member.clone(),
                null_member.clone(),
            ])))),
            "channel_acls" => Some(Ok(Some(StoreReadResult::TableRows(vec![empty_acl.clone()])))),
            "task_leases" => Some(Ok(Some(StoreReadResult::TableRows(vec![
                released_lease.clone(),
            ])))),
            _ => None,
        }
    }));
    let ok_resp = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let ok_bundle: AuditExportBundle = ok_resp.json().await.unwrap();
    assert_eq!(ok_bundle.store_members.len(), 2);
    assert_eq!(ok_bundle.store_members[0].joined_at_ms, None);
    assert_eq!(ok_bundle.store_members[1].updated_at_ms, None);
    assert_eq!(ok_bundle.channel_acls[0].updated_by, "");
    assert_eq!(ok_bundle.task_leases[0].runner_id, "");
    assert_eq!(ok_bundle.task_leases[0].worker_principal, "");

    // Malformed rows across all three tables must return 500.
    let bad_cases: Vec<(&str, &str, &str, Option<SqlVal>)> = vec![
        ("member missing pk", "store_members", "principal", None),
        (
            "member empty pk",
            "store_members",
            "principal",
            Some(SqlVal::Text("   ".into())),
        ),
        ("member int pk", "store_members", "principal", Some(SqlVal::Int(1))),
        ("member missing role", "store_members", "role", None),
        (
            "member empty role",
            "store_members",
            "role",
            Some(SqlVal::Text(String::new())),
        ),
        ("member int role", "store_members", "role", Some(SqlVal::Int(1))),
        ("member missing status", "store_members", "status", None),
        (
            "member empty status",
            "store_members",
            "status",
            Some(SqlVal::Text(" ".into())),
        ),
        ("member bool status", "store_members", "status", Some(SqlVal::Bool(true))),
        (
            "member int external_iss",
            "store_members",
            "external_iss",
            Some(SqlVal::Int(9)),
        ),
        (
            "member bool external_sub",
            "store_members",
            "external_sub",
            Some(SqlVal::Bool(false)),
        ),
        ("member int invited_by", "store_members", "invited_by", Some(SqlVal::Int(7))),
        (
            "member text joined_at_ms",
            "store_members",
            "joined_at_ms",
            Some(SqlVal::Text("1".into())),
        ),
        (
            "member real updated_at_ms",
            "store_members",
            "updated_at_ms",
            Some(SqlVal::Real(1.5)),
        ),
        ("acl missing pk", "channel_acls", "channel", None),
        (
            "acl empty pk",
            "channel_acls",
            "channel",
            Some(SqlVal::Text(String::new())),
        ),
        ("acl int pk", "channel_acls", "channel", Some(SqlVal::Int(2))),
        ("acl missing owner_only_write", "channel_acls", "owner_only_write", None),
        (
            "acl int owner_only_write",
            "channel_acls",
            "owner_only_write",
            Some(SqlVal::Int(1)),
        ),
        (
            "acl text owner_only_write",
            "channel_acls",
            "owner_only_write",
            Some(SqlVal::Text("true".into())),
        ),
        ("acl missing read_roles", "channel_acls", "read_roles", None),
        ("acl null write_roles", "channel_acls", "write_roles", Some(SqlVal::Null)),
        (
            "acl text allow_principals",
            "channel_acls",
            "allow_principals",
            Some(SqlVal::Text("[]".into())),
        ),
        ("acl int deny_principals", "channel_acls", "deny_principals", Some(SqlVal::Int(0))),
        ("acl missing updated_by", "channel_acls", "updated_by", None),
        ("acl int updated_by", "channel_acls", "updated_by", Some(SqlVal::Int(3))),
        ("lease missing pk", "task_leases", "task_id", None),
        (
            "lease empty pk",
            "task_leases",
            "task_id",
            Some(SqlVal::Text(" ".into())),
        ),
        ("lease int pk", "task_leases", "task_id", Some(SqlVal::Int(4))),
        ("lease missing runner_id", "task_leases", "runner_id", None),
        (
            "lease null worker_principal",
            "task_leases",
            "worker_principal",
            Some(SqlVal::Null),
        ),
        ("lease missing status", "task_leases", "status", None),
        (
            "lease empty status",
            "task_leases",
            "status",
            Some(SqlVal::Text(String::new())),
        ),
        ("lease int status", "task_leases", "status", Some(SqlVal::Int(1))),
        ("lease missing fencing_token", "task_leases", "fencing_token", None),
        (
            "lease text fencing_token",
            "task_leases",
            "fencing_token",
            Some(SqlVal::Text("7".into())),
        ),
        ("lease missing expires", "task_leases", "lease_expires_at_ms", None),
        (
            "lease null expires",
            "task_leases",
            "lease_expires_at_ms",
            Some(SqlVal::Null),
        ),
        ("lease missing updated_at_ms", "task_leases", "updated_at_ms", None),
        (
            "lease bool updated_at_ms",
            "task_leases",
            "updated_at_ms",
            Some(SqlVal::Bool(false)),
        ),
    ];

    for (label, target_table, col, replacement) in bad_cases {
        let mut row = match target_table {
            "store_members" => make_member_row("human:bad", "member", "active"),
            "channel_acls" => make_acl_row("bad-ch"),
            _ => make_lease_row("bad-lease"),
        };
        match replacement {
            Some(v) => {
                row.columns.insert(col.into(), v);
            }
            None => {
                row.columns.remove(col);
            }
        }
        fault.state.lock().unwrap().table_query_hook = Some(Box::new(move |spec, query, _| {
            if is_populated_probe(&spec.name, query) {
                return None;
            }
            if spec.name == target_table {
                return Some(Ok(Some(StoreReadResult::TableRows(vec![row.clone()]))));
            }
            None
        }));
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "{label} must return 500"
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn audit_export_enforces_peer_scope_is_active_live_revocation_and_multi_user_owner() {
    let client = http_client();

    // 1. Paired DeviceScope::Peer device for an active Owner -> 403.
    {
        let tmp = tempfile::tempdir().expect("tempdir");
        let auth_dir = tmp.path().join("auth");
        std::fs::create_dir_all(&auth_dir).expect("mkdir");
        let (handle, _store, _owner_tok, device_auth, _admin, _member, _guest, _) =
            spawn_audit_server(&auth_dir).await;
        let pair = device_auth
            .start_pairing(PairStartInput {
                principal: "human:owner1".into(),
                scope: DeviceScope::Peer,
                label: Some("peer-device".into()),
                ttl_secs: 300,
                base_url: None,
                instance_id: device_auth.instance_id().to_string(),
            })
            .expect("start peer pairing");
        let dev_peer = device_auth
            .exchange_pairing(
                PairExchangeInput {
                    code: pair.code,
                    device_label: Some("peer-device".into()),
                    platform: None,
                    app_version: None,
                },
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                device_auth.instance_id(),
            )
            .expect("exchange peer pairing");
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(&dev_peer.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        handle.shutdown().await.unwrap();
    }

    // 2. is_active error fidelity, live 4-tag revocation (including lowercase counterpart and
    // flip after middleware before run_blocking), deleted tombstone, Admin demotion, and probe 500.
    let fault = AuditFaultBackend::new();
    let auth = Arc::new(HookedAuthBackend::new(&[
        ("owner-tok", "human:owner1", AuthScope::Owner),
        ("mixed-tok", "human:Alice", AuthScope::Owner),
        ("admin-tok", "human:admin1", AuthScope::Owner),
        ("default-tok", "human:owner", AuthScope::Owner),
        ("upper-tok", "human:OWNER", AuthScope::Owner),
    ]));
    let (handle, store) =
        spawn_fault_server(&fault, Arc::clone(&auth) as Arc<dyn AuthBackend>, false).await;

    // SingleUser human:owner -> 200.
    let r = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("default-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // is_active -> Err(Internal) gives sanitized 500; Ok(false) and other Errs give 403.
    auth.set_is_active(Some(Box::new(|_| {
        Err(AuthError::Internal("sensitive-db-dsn-detail".into()))
    })));
    let r = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let err_body = r.text().await.unwrap();
    assert!(!err_body.contains("sensitive-db-dsn-detail"));

    for (label, outcome) in [
        ("ok_false", Ok(false)),
        ("revoked", Err(AuthError::Revoked)),
        ("expired", Err(AuthError::Expired)),
        ("forbidden", Err(AuthError::Forbidden)),
        ("invalid", Err(AuthError::InvalidCredential)),
    ] {
        auth.set_is_active(Some(Box::new(move |_| outcome.clone())));
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "is_active {label}");
    }
    auth.set_is_active(None);

    // store:meta-only MultiUser flipped after middleware (and static): human:owner & human:OWNER
    // -> 403, while named non-revoked Owner on unseeded MultiUser -> 200.
    for tok in ["default-tok", "upper-tok"] {
        let store_for_hook = store.clone();
        auth.set_is_active(Some(Box::new(move |_| {
            put_node_as_store(
                &store_for_hook,
                "store:meta",
                &[],
                json!({ "tenancy": "multi_user" }),
            );
            Ok(true)
        })));
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::FORBIDDEN,
            "{tok} must fail 403 on store:meta-only MultiUser flipped after middleware"
        );
        auth.set_is_active(None);
        let static_r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(static_r.status(), StatusCode::FORBIDDEN);
        let named_r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(named_r.status(), StatusCode::OK);
        store.set_multi_user(false).expect("reset single user");
    }

    // Populated store_members flipped after middleware (SingleUser store:meta): exact
    // rostered active `human:owner` succeeds (200, ADR 0001), while `human:OWNER` -> 403
    // even if seeded as active owner in store_members.
    store
        .ensure_table_spec(&store_members_spec())
        .expect("store_members");
    for (tok, principal, want) in [
        ("default-tok", "human:owner", StatusCode::OK),
        ("upper-tok", "human:OWNER", StatusCode::FORBIDDEN),
    ] {
        let store_for_hook = store.clone();
        auth.set_is_active(Some(Box::new(move |_| {
            seed_member(&store_for_hook, principal, "owner", "active", None);
            Ok(true)
        })));
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), want, "{tok} on populated store_members");
        auth.set_is_active(None);
        let static_r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(static_r.status(), want);
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .expect("clear member");
    }

    // Seed active owners and admin; test Admin (static + demoted after middleware) -> 403.
    seed_member(&store, "human:owner1", "owner", "active", None);
    seed_member(&store, "human:Alice", "owner", "active", None);
    seed_member(&store, "human:admin1", "admin", "active", None);
    let admin_r = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("admin-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(admin_r.status(), StatusCode::FORBIDDEN);

    seed_member(&store, "human:admin1", "owner", "active", None);
    let store_for_demote = store.clone();
    auth.set_is_active(Some(Box::new(move |_| {
        seed_member(&store_for_demote, "human:admin1", "admin", "active", None);
        Ok(true)
    })));
    let demoted_r = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("admin-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(demoted_r.status(), StatusCode::FORBIDDEN);
    auth.set_is_active(None);

    // All 4 revocation tags on node:<caller_human> and lowercase counterpart, flipped after
    // middleware before run_blocking -> 403; deleted tombstone with revocation tag -> 200.
    for tag in ["disabled", "status:suspended", "role:revoked", "rbac:denied"] {
        for (tok, node_id) in [("owner-tok", "human:owner1"), ("mixed-tok", "human:alice")] {
            let st_ref = Arc::clone(&fault.state);
            auth.set_is_active(Some(Box::new(move |_| {
                st_ref.lock().unwrap().node_overrides.insert(
                    node_id.to_string(),
                    Some(Node {
                        id: node_id.to_string(),
                        tags: vec![tag.to_string()],
                        owner: "store".into(),
                        body: json!({}),
                        version: 2,
                        updated_at: 1_000,
                        deleted: false,
                    }),
                );
                Ok(true)
            })));
            let r = client
                .get(format!("{}/api/v1/audit/export", handle.base_url()))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                StatusCode::FORBIDDEN,
                "{tok} with {tag} on {node_id} must return 403"
            );
            auth.set_is_active(None);
            fault.state.lock().unwrap().node_overrides.remove(node_id);
        }
    }

    // Deleted human:* tombstone carrying role:revoked is treated as absent -> 200.
    fault.state.lock().unwrap().node_overrides.insert(
        "human:owner1".into(),
        Some(Node {
            id: "human:owner1".into(),
            tags: vec!["role:revoked".into()],
            owner: "store".into(),
            body: json!({}),
            version: 3,
            updated_at: 2_000,
            deleted: true,
        }),
    );
    let tomb_r = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(tomb_r.status(), StatusCode::OK);
    fault.state.lock().unwrap().node_overrides.clear();

    // Backend probe errors (injected after middleware before run_blocking) -> sanitized 500.
    for (tok, node_id) in [
        ("owner-tok", "store:meta"),
        ("owner-tok", "human:owner1"),
        ("mixed-tok", "human:alice"),
    ] {
        let st_ref = Arc::clone(&fault.state);
        auth.set_is_active(Some(Box::new(move |_| {
            st_ref
                .lock()
                .unwrap()
                .fail_node_reads
                .insert(node_id.to_string(), "secret-probe-failure".into());
            Ok(true)
        })));
        let r = client
            .get(format!("{}/api/v1/audit/export", handle.base_url()))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "probe error on {node_id} must return 500"
        );
        assert!(!r.text().await.unwrap().contains("secret-probe-failure"));
        auth.set_is_active(None);
        fault.state.lock().unwrap().fail_node_reads.clear();
    }

    // Unexpected StoreReadResult on live caller node probe -> 500.
    let st_ref = Arc::clone(&fault.state);
    auth.set_is_active(Some(Box::new(move |_| {
        st_ref.lock().unwrap().unexpected_node_read = Some("human:owner1".into());
        Ok(true)
    })));
    let unexp_r = client
        .get(format!("{}/api/v1/audit/export", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(unexp_r.status(), StatusCode::INTERNAL_SERVER_ERROR);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn audit_export_pins_event_page_to_head_seq_and_honors_next_seq() {
    let fault = AuditFaultBackend::new();
    let auth = Arc::new(HookedAuthBackend::new(&[(
        "owner-tok",
        "human:owner1",
        AuthScope::Owner,
    )]));
    let (handle, store) = spawn_fault_server(&fault, auth, false).await;
    let client = http_client();

    put_node_as_store(&store, "ev:1", &["audit"], json!({ "n": 1 }));
    put_node_as_store(&store, "ev:2", &["audit"], json!({ "n": 2 }));
    let head_before = store.sync_meta().unwrap().head_seq;
    assert!(head_before >= 2);

    // 1. Event committed after fetch_sync_meta (seq > meta.head_seq) is excluded via max_seq.
    let mut injected = false;
    fault.state.lock().unwrap().events_page_hook = Some(Box::new(move |req, inner| {
        if !injected {
            injected = true;
            inner
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("ev:after-meta".into()),
                        tags: vec!["audit".into()],
                        owner: "store".into(),
                        body: json!({ "n": 3 }),
                    }],
                )
                .expect("commit late event");
        }
        inner.query_events_page(req)
    }));
    let pinned: AuditExportBundle = client
        .get(format!("{}/api/v1/audit/export?since_seq=0", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pinned.head_seq, head_before);
    assert!(pinned.events.iter().all(|e| e.seq <= head_before));
    assert!(
        !pinned
            .events
            .iter()
            .any(|e| e.payload.get("id").and_then(Value::as_str) == Some("ev:after-meta")),
        "event committed after fetch_sync_meta must be excluded"
    );
    assert_eq!(
        fault
            .state
            .lock()
            .unwrap()
            .recorded_event_queries
            .last()
            .unwrap()
            .max_seq,
        Some(head_before)
    );
    let head_after = store.sync_meta().unwrap().head_seq;
    assert!(head_after > head_before);

    // 2. Empty page with has_more: true and next_seq: Some(k) (k > since_seq) advances cursor.
    fault.state.lock().unwrap().events_page_hook = Some(Box::new(|_, _| {
        Ok(EventsPageResult {
            events: Vec::new(),
            next_seq: Some(2),
            has_more: true,
        })
    }));
    let skipped: AuditExportBundle = client
        .get(format!("{}/api/v1/audit/export?since_seq=1", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(skipped.events.is_empty());
    assert!(skipped.has_more_events);
    assert_eq!(skipped.next_since_seq, 2);

    // 3. Non-empty page with next_seq: None falls back to last event seq when advancing.
    fault.state.lock().unwrap().events_page_hook = Some(Box::new(|_, _| {
        Ok(EventsPageResult {
            events: vec![StoreEvent {
                seq: 2,
                kind: "audit.ping".into(),
                actor: "human:owner1".into(),
                target: "node:ev:2".into(),
                payload: json!({}),
                created_at: 1_000,
                client_op_id: None,
            }],
            next_seq: None,
            has_more: true,
        })
    }));
    let fallback: AuditExportBundle = client
        .get(format!("{}/api/v1/audit/export?since_seq=1", handle.base_url()))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fallback.next_since_seq, 2);
    assert!(fallback.has_more_events);

    // 4. has_more: true with missing or <= since_seq cursor returns 500.
    for (label, next_seq, with_event_seq) in [
        ("missing_empty", None, None),
        ("equal_empty", Some(2), None),
        ("regressed_empty", Some(1), None),
        ("equal_overrides_event", Some(2), Some(3)),
        ("stalled_event_fallback", None, Some(2)),
    ] {
        fault.state.lock().unwrap().events_page_hook = Some(Box::new(move |_, _| {
            let events = with_event_seq
                .map(|seq| StoreEvent {
                    seq,
                    kind: "audit.ping".into(),
                    actor: "human:owner1".into(),
                    target: "node:ev:2".into(),
                    payload: json!({}),
                    created_at: 1_000,
                    client_op_id: None,
                })
                .into_iter()
                .collect();
            Ok(EventsPageResult {
                events,
                next_seq,
                has_more: true,
            })
        }));
        let r = client
            .get(format!("{}/api/v1/audit/export?since_seq=2", handle.base_url()))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::INTERNAL_SERVER_ERROR,
            "cursor case {label} must return 500"
        );
    }

    // 5. since_seq >= meta.head_seq returns empty events, has_more_events: false, same cursor.
    fault.state.lock().unwrap().events_page_hook = None;
    for since in [head_after, head_after + 50] {
        let empty: AuditExportBundle = client
            .get(format!(
                "{}/api/v1/audit/export?since_seq={since}",
                handle.base_url()
            ))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(empty.events.is_empty());
        assert!(!empty.has_more_events);
        assert_eq!(empty.next_since_seq, since);
    }

    handle.shutdown().await.unwrap();
}

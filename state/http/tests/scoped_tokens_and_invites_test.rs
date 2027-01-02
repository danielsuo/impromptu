//! Integration tests for M3.2 MultiUser scoped tokens, single-use `#invite=`,
//! `X-Imp-Store-Uid` pinning, `agent:<me>--*` child attenuation, `Directive`
//! tokens, and `<= 2 s` revocation (`specs/multi-user.md`).

use impromptu_store::backend::store_members_is_populated;
use impromptu_store::orm::{ColSpec, ColType, RowData, SqlVal, TableSpec};
use impromptu_store::policy::{EDGE_KIND_OWNED_BY, RESERVED_MEMBER_IDS};
use impromptu_store::{
    epoch_now_ms, mint_store_auth_token, Caller, CommitError, CommitMeta, CommitOp,
    CommitProvenance, CommitResult, Handle, MemoryBackend, Node, Precondition, Store, StoreBackend,
    StoreRead, StoreReadResult, StoreServerAuth, StoreSubscription, TableQuery, TableSchema,
};
use impromptu_store_http::{
    ensure_auth_dir_and_instance_id, parse_weak_etag, validate_auth_dir_outside_stores, AuthBackend,
    AuthConfig, AuthScope, BearerToken, DeviceAuthStore, DeviceScope, DigestTokenAuthBackend,
    HmacTokenAuthBackend, HttpStoreBackend, HttpStoreClientConfig, PairExchangeInput,
    PairStartInput, Principal, ProxyAuthConfig, PushConfig, ScopedTokenStore, StoreHttpConfig,
    StoreHttpHandle, StoreHttpServer, TokenGrant, DIRECTIVE_TOKEN_HEADER,
    EFFECTIVE_PROVENANCE_HEADER, INVITES_DB_FILENAME, PUSH_DB_FILENAME, SCOPED_TOKENS_DB_FILENAME,
    STORE_UID_HEADER,
};
use reqwest::redirect::Policy;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};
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

fn seed_owner(store: &Store, owner_principal: &str) {
    let spec = store_members_spec();
    store.ensure_table_spec(&spec).expect("store_members table");
    let now = epoch_now_ms();
    let mut vals = std::collections::BTreeMap::new();
    vals.insert("principal".into(), SqlVal::Text(owner_principal.into()));
    vals.insert("external_iss".into(), SqlVal::Null);
    vals.insert("external_sub".into(), SqlVal::Null);
    vals.insert("role".into(), SqlVal::Text("owner".into()));
    vals.insert("status".into(), SqlVal::Text("active".into()));
    vals.insert("invited_by".into(), SqlVal::Null);
    vals.insert("joined_at_ms".into(), SqlVal::Int(now));
    vals.insert("updated_at_ms".into(), SqlVal::Int(now));
    store
        .commit_as(
            &impromptu_store::Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(owner_principal.into()),
                values: vals,
                actor: owner_principal.into(),
                silent: false,
            }],
        )
        .expect("seed owner");
}

async fn spawn_server_with_clock(
    auth_dir: Option<&Path>,
    clock_ms: Arc<AtomicI64>,
) -> (StoreHttpHandle, Store, String, String) {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(backend);
    seed_owner(&store, "human:founder");

    let owner_tok = "owner-bootstrap-secret-1234567890".to_string();
    let auth = DigestTokenAuthBackend::new("inst_m32test0000000000000000000001");
    auth.insert(
        &owner_tok,
        TokenGrant::bearer(
            Principal::parse("human:founder").expect("owner principal"),
            AuthScope::Owner,
        ),
    )
    .expect("insert owner token");
    let clock: impromptu_store::ClockFn = Arc::new(move || clock_ms.load(Ordering::SeqCst));
    let mut builder = StoreHttpServer::from_store(store.clone())
        .server_auth(StoreServerAuth::with_secret([0x42u8; 32], None))
        .auth_backend(Arc::new(auth))
        .auth_clock(clock)
        .sse_revocation_poll_interval(Duration::from_millis(50));
    if let Some(dir) = auth_dir {
        builder = builder.auth_dir(dir);
    }
    let server = builder.build().expect("build server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    let uid = store.sync_meta().expect("sync_meta").store_uid;
    (handle, store, owner_tok, uid)
}

#[tokio::test]
async fn auth_dir_rejects_store_nesting_symlinks_and_persists_instance_id_and_hashed_dbs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_dir = tmp.path().join("store_data");
    std::fs::create_dir_all(&store_dir).expect("mkdir store");
    let store_db = store_dir.join("store.db");

    // Directly inside store_dir or via `..` fails.
    assert!(validate_auth_dir_outside_stores(
        &store_dir.join("auth"),
        [store_db.as_path()],
    )
    .is_err());
    let outside = tmp.path().join("outside_auth");
    let traversal = store_dir.join("..").join("store_data").join("auth");
    assert!(validate_auth_dir_outside_stores(&traversal, [store_db.as_path()]).is_err());

    // Symlink pointing inside store_dir fails.
    let symlink_auth = tmp.path().join("auth_link");
    std::os::unix::fs::symlink(&store_dir, &symlink_auth).expect("symlink");
    assert!(validate_auth_dir_outside_stores(&symlink_auth, [store_db.as_path()]).is_err());

    // Valid outside auth_dir creates 0700 dir + stable 0600 instance_id.
    let (canon_dir, id1) =
        ensure_auth_dir_and_instance_id(&outside, &[store_db.as_path()]).expect("auth_dir");
    assert!(id1.starts_with("inst_"));
    assert_eq!(id1.len(), 37);
    let dir_mode = std::fs::metadata(&canon_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    let id_mode = std::fs::metadata(canon_dir.join("instance_id"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(id_mode, 0o600);
    let (_, id2) =
        ensure_auth_dir_and_instance_id(&outside, &[store_db.as_path()]).expect("idempotent");
    assert_eq!(id1, id2);

    // Boot server with auth_dir, create invite & mint token, verify 0600 DBs contain zero raw secrets.
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, _store, owner_tok, _uid) =
        spawn_server_with_clock(Some(&canon_dir), Arc::clone(&clock)).await;
    let client = http_client();
    let inv_resp: Value = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member", "ttl_secs": 3600 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw_invite = inv_resp["invite_token"].as_str().unwrap().to_string();

    let tok_resp: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "principal": "human:founder", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let raw_access = tok_resp["access_token"].as_str().unwrap().to_string();
    let raw_refresh = tok_resp["refresh_token"].as_str().unwrap().to_string();

    let scoped_db = std::fs::read_to_string(canon_dir.join(SCOPED_TOKENS_DB_FILENAME)).unwrap();
    let inv_db = std::fs::read_to_string(canon_dir.join(INVITES_DB_FILENAME)).unwrap();
    assert!(!scoped_db.contains(&raw_access));
    assert!(!scoped_db.contains(&raw_refresh));
    assert!(!inv_db.contains(&raw_invite));
    assert_eq!(
        std::fs::metadata(canon_dir.join(SCOPED_TOKENS_DB_FILENAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(canon_dir.join(INVITES_DB_FILENAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn invite_redeem_persists_profile_atomically_validates_and_enforces_rbac() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, store, owner_tok, uid) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let client = http_client();
    let base = handle.base_url();
    let sha = "a".repeat(64);
    let avatar_path = format!("/stores/default/api/v1/blobs/{sha}");

    // Seed founder's own profile so we can verify cross-user writes never touch it.
    let founder_set = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(&owner_tok)
        .json(&json!({
            "client_op_id": "founder-prof-1",
            "preconditions": [],
            "ops": [{
                "PatchNode": {
                    "id": "human:founder",
                    "patch": { "display_name": "Founder One" },
                    "actor": "human:founder"
                }
            }]
        }))
        .send()
        .await
        .unwrap();
    if founder_set.status() != StatusCode::OK {
        // If `seed_owner` did not create a `human:founder` actor node yet, create it as self.
        let put = client
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth(&owner_tok)
            .json(&json!({
                "client_op_id": "founder-prof-put",
                "preconditions": [],
                "ops": [{
                    "PutNode": {
                        "id": "human:founder",
                        "tags": ["actor", "human", "role:owner"],
                        "owner": "human:founder",
                        "body": { "display_name": "Founder One" }
                    }
                }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::OK, "{}", put.text().await.unwrap());
    }

    // Create a single-use member invite bound to `human:bob`.
    let inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth(&owner_tok)
        .json(&json!({
            "role": "member",
            "ttl_secs": 600,
            "bound_principal": "human:bob"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_tok_inv = inv["invite_token"].as_str().unwrap().to_string();

    // Every invalid/oversized/malicious profile fails 400 WITHOUT consuming the invite.
    let bad_profiles = [
        json!("not-an-object"),
        json!(["array"]),
        json!({ "display_name": 42 }),
        json!({ "display_name": "" }),
        json!({ "display_name": "   " }),
        json!({ "display_name": "x".repeat(129) }),
        json!({ "display_name": "Bob\nLin" }),
        json!({ "display_name": "\nBob" }),
        json!({ "handle": "BobUpper" }),
        json!({ "handle": "@bob" }),
        json!({ "handle": "bob--lead" }),
        json!({ "handle": "b".repeat(33) }),
        json!({ "title": "t".repeat(129) }),
        json!({ "title": "Eng\tLead" }),
        json!({ "bio": "z".repeat(501) }),
        json!({ "bio": "line1\rline2" }),
        json!({ "avatar": "javascript:alert(1)" }),
        json!({ "avatar": "https://evil.example/avatar.png" }),
        json!({ "avatar": "/api/v1/blobs/not-hex" }),
        json!({ "avatar": format!("/stores/../api/v1/blobs/{sha}") }),
        json!({ "role": "owner" }),
        json!({ "principal": "human:founder" }),
        json!({ "target_principal": "human:founder" }),
    ];
    for bad in bad_profiles {
        let res = client
            .post(format!("{base}/api/v1/invites/redeem"))
            .json(&json!({
                "invite_token": bob_tok_inv,
                "principal": "human:bob",
                "profile": bad,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "expected 400 for {bad}");
    }

    // Bound-principal mismatch fails 403 without consuming the invite or touching founder.
    let mismatch = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({
            "invite_token": bob_tok_inv,
            "principal": "human:founder",
            "profile": { "display_name": "Spoofed" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::FORBIDDEN);

    // Valid redemption succeeds on the very same single-use invite and persists atomically.
    let ok = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({
            "invite_token": bob_tok_inv,
            "principal": "human:bob",
            "profile": {
                "display_name": "  Bob Patel  ",
                "handle": " bob.p ",
                "title": "  Systems Engineer ",
                "bio": "  Line one.\nLine two. ",
                "avatar": format!(" {avatar_path} "),
            },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let ok_body: Value = ok.json().await.unwrap();
    assert_eq!(ok_body["store_uid"], uid);
    assert_eq!(ok_body["principal"], "human:bob");
    assert_eq!(ok_body["role"], "member");
    assert_eq!(
        ok_body["profile"],
        json!({
            "display_name": "Bob Patel",
            "handle": "bob.p",
            "title": "Systems Engineer",
            "bio": "Line one.\nLine two.",
            "avatar": avatar_path,
        })
    );
    let bob_access = ok_body["access_token"].as_str().unwrap().to_string();

    let bob_node = match store
        .backend()
        .read(impromptu_store::StoreRead::Node { id: "human:bob".into() })
        .unwrap()
    {
        impromptu_store::StoreReadResult::Node(Some(n)) => n,
        other => panic!("expected human:bob node, got {other:?}"),
    };
    assert_eq!(bob_node.owner, "human:bob");
    assert!(bob_node.tags.contains(&"actor".to_string()));
    assert!(bob_node.tags.contains(&"human".to_string()));
    assert!(bob_node.tags.contains(&"role:member".to_string()));
    assert_eq!(
        bob_node.body,
        json!({
            "principal": "human:bob",
            "role": "member",
            "display_name": "Bob Patel",
            "handle": "bob.p",
            "title": "Systems Engineer",
            "bio": "Line one.\nLine two.",
            "avatar": avatar_path,
        })
    );

    // A second invite cannot overwrite existing `human:bob` (409), and redeeming as
    // `human:carol` without `profile` omits `profile` from response and node body.
    let inv2: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member", "ttl_secs": 600 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv2_tok = inv2["invite_token"].as_str().unwrap().to_string();
    let dup = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({
            "invite_token": inv2_tok,
            "principal": "human:bob",
            "profile": { "display_name": "Overwrite" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), StatusCode::CONFLICT);
    let carol: Value = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv2_tok, "principal": "human:carol" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(carol.get("profile").is_none());

    // Guest invite rejects non-empty profile (403) without burning the invite,
    // then accepts null-only/empty profile (200).
    let guest_inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "guest", "ttl_secs": 600 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let guest_tok = guest_inv["invite_token"].as_str().unwrap().to_string();
    let guest_bad = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({
            "invite_token": guest_tok,
            "principal": "human:guest1",
            "profile": { "display_name": "Guest Name" },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_bad.status(), StatusCode::FORBIDDEN);
    let guest_ok = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({
            "invite_token": guest_tok,
            "principal": "human:guest1",
            "profile": { "display_name": null },
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_ok.status(), StatusCode::OK);

    // Cross-user profile writes are rejected 403 in both directions.
    let bob_to_founder = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(&bob_access)
        .json(&json!({
            "client_op_id": "bob-spoof-founder",
            "preconditions": [],
            "ops": [{
                "PatchNode": {
                    "id": "human:founder",
                    "patch": { "display_name": "Hacked" },
                    "actor": "human:bob"
                }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_to_founder.status(), StatusCode::FORBIDDEN);
    let founder_to_bob = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(&owner_tok)
        .json(&json!({
            "client_op_id": "founder-spoof-bob",
            "preconditions": [],
            "ops": [{
                "PatchNode": {
                    "id": "human:bob",
                    "patch": { "display_name": "Hacked" },
                    "actor": "human:founder"
                }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(founder_to_bob.status(), StatusCode::FORBIDDEN);

    let founder_node = match store
        .backend()
        .read(impromptu_store::StoreRead::Node { id: "human:founder".into() })
        .unwrap()
    {
        impromptu_store::StoreReadResult::Node(Some(n)) => n,
        other => panic!("expected human:founder node, got {other:?}"),
    };
    assert_eq!(founder_node.body["display_name"], "Founder One");

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn invites_lifecycle_concurrent_single_use_and_bare_id_collision() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, store, owner_tok, uid) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let client = http_client();

    // Seed an existing team agent `agent:eve` to test bare-ID collision rejection.
    store
        .commit_as(
            &impromptu_store::Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:eve".into()),
                tags: vec!["actor".into(), "agent".into()],
                owner: "human:founder".into(),
                body: json!({ "name": "eve" }),
            }],
        )
        .unwrap();

    // Create single-use invite as owner.
    let res = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member", "ttl_secs": 600, "label": "team-invite" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let inv: Value = res.json().await.unwrap();
    let invite_url = inv["invite_url"].as_str().unwrap();
    assert!(invite_url.contains("/#invite=impi1."));
    assert!(!invite_url.contains("?invite="));
    let raw_tok = inv["invite_token"].as_str().unwrap().to_string();

    // List invites hides hashes and raw tokens.
    let list_val: Value = client
        .get(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list_str = list_val.to_string();
    assert!(!list_str.contains(&raw_tok));
    assert!(!list_str.contains("token_hash"));

    // Bare-ID collision against `agent:eve` fails closed (409) without burning the invite.
    let col_res = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": raw_tok, "principal": "human:eve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(col_res.status(), StatusCode::CONFLICT);

    // Concurrent single-use redemptions: exactly 1 succeeds, 1 fails with 409 Conflict.
    let f1 = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": raw_tok, "principal": "human:bob" }))
        .send();
    let f2 = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": raw_tok, "principal": "human:carol" }))
        .send();
    let (r1, r2) = tokio::join!(f1, f2);
    let (r1, r2) = (r1.unwrap(), r2.unwrap());
    let mut statuses = vec![r1.status(), r2.status()];
    statuses.sort_by_key(|s| s.as_u16());
    assert_eq!(statuses, vec![StatusCode::OK, StatusCode::CONFLICT]);

    let winner_body: Value = if r1.status() == StatusCode::OK {
        r1.json().await.unwrap()
    } else {
        r2.json().await.unwrap()
    };
    let member_tok = winner_body["access_token"].as_str().unwrap().to_string();
    let member_principal = winner_body["principal"].as_str().unwrap().to_string();
    assert_eq!(winner_body["store_uid"], uid);

    // Non-admin member cannot mint invites (403).
    let unauth_inv = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&member_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_inv.status(), StatusCode::FORBIDDEN);

    // Revoked invite fails with 403.
    let inv2: Value = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let del = client
        .delete(format!(
            "{}/api/v1/invites/{}",
            handle.base_url(),
            inv2["invite_id"].as_str().unwrap()
        ))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    let rev_redeem = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({
            "invite_token": inv2["invite_token"],
            "principal": "human:dave"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev_redeem.status(), StatusCode::FORBIDDEN);

    // Expired invite fails with 403.
    let inv3: Value = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member", "ttl_secs": 60 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    clock.fetch_add(61_000, Ordering::SeqCst);
    let exp_redeem = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({
            "invite_token": inv3["invite_token"],
            "principal": "human:dave"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(exp_redeem.status(), StatusCode::FORBIDDEN);

    // Verify winning member has `store_members` row + `node:human:<id>`.
    let row = store
        .backend()
        .read(StoreRead::TableGet {
            table: "store_members".into(),
            pk: SqlVal::Text(member_principal.clone()),
        })
        .unwrap();
    assert!(matches!(row, StoreReadResult::TableRow(Some(_))));
    let node = store
        .backend()
        .read(StoreRead::Node {
            id: member_principal,
        })
        .unwrap();
    assert!(matches!(node, StoreReadResult::Node(Some(_))));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn scoped_tokens_refresh_replay_revocation_and_cross_store_uid_pinning() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (h1, _s1, owner1, uid1) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let (h2, _s2, _owner2, uid2) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    assert_ne!(uid1, uid2);
    let client = http_client();

    // TTL == 0 is rejected (400), and TTL > 900s is clamped to 900s (15m max).
    let zero_ttl = client
        .post(format!("{}/api/v1/tokens", h1.base_url()))
        .bearer_auth(&owner1)
        .json(&json!({ "principal": "human:founder", "ttl_secs": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(zero_ttl.status(), StatusCode::BAD_REQUEST);

    let clamped_ttl: Value = client
        .post(format!("{}/api/v1/tokens", h1.base_url()))
        .bearer_auth(&owner1)
        .json(&json!({ "principal": "human:founder", "ttl_secs": 901 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clamped_ttl["access_expires_in"], 900);

    // Mint 15m RW token pinned to Store 1.
    let minted: Value = client
        .post(format!("{}/api/v1/tokens", h1.base_url()))
        .bearer_auth(&owner1)
        .json(&json!({ "principal": "human:founder", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(minted["access_expires_in"], 900);
    let acc1 = minted["access_token"].as_str().unwrap().to_string();
    let ref1 = minted["refresh_token"].as_str().unwrap().to_string();
    assert!(acc1.starts_with(&format!("imps1.{uid1}.")));

    // Presenting Store 1 token to Store 2 fails closed (403 Forbidden).
    let cross = client
        .get(format!("{}/api/auth/status", h2.base_url()))
        .bearer_auth(&acc1)
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);

    // Presenting mismatched X-Imp-Store-Uid header fails closed (403 Forbidden).
    let bad_hdr = client
        .get(format!("{}/api/auth/status", h1.base_url()))
        .bearer_auth(&acc1)
        .header(STORE_UID_HEADER, &uid2)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_hdr.status(), StatusCode::FORBIDDEN);

    // HttpStoreBackend configured with Store 1 token against Store 2 fails closed.
    let h2_url = h2.base_url();
    let acc1_for_client = acc1.clone();
    let wrong_client = tokio::task::spawn_blocking(move || {
        HttpStoreBackend::connect(HttpStoreClientConfig::new(
            h2_url,
            BearerToken::new(&acc1_for_client).unwrap(),
        ))
    })
    .await
    .unwrap();
    assert!(wrong_client.is_err());

    // Refresh rotation via `/api/auth/token` works and produces new `(acc2, ref2)`.
    let rotated: Value = client
        .post(format!("{}/api/auth/token", h1.base_url()))
        .header(STORE_UID_HEADER, &uid1)
        .json(&json!({ "grant_type": "refresh_token", "refresh_token": ref1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let acc2 = rotated["access_token"].as_str().unwrap().to_string();
    let ref2 = rotated["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(acc1, acc2);
    assert_ne!(ref1, ref2);

    // Replay of `ref1` fails AND revokes the entire family (so `acc2` and `ref2` now fail too!).
    let replay = client
        .post(format!("{}/api/v1/tokens/refresh", h1.base_url()))
        .bearer_auth(&acc2)
        .json(&json!({ "refresh_token": ref1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);

    let after_replay_acc = client
        .get(format!("{}/api/auth/status", h1.base_url()))
        .bearer_auth(&acc2)
        .send()
        .await
        .unwrap();
    assert_eq!(after_replay_acc.status(), StatusCode::FORBIDDEN);

    let after_replay_ref = client
        .post(format!("{}/api/auth/token", h1.base_url()))
        .json(&json!({ "grant_type": "refresh_token", "refresh_token": ref2 }))
        .send()
        .await
        .unwrap();
    assert_eq!(after_replay_ref.status(), StatusCode::FORBIDDEN);

    // Read-only mode blocks commits (403) while permitting auth/status.
    let ro_tok: Value = client
        .post(format!("{}/api/v1/tokens", h1.base_url()))
        .bearer_auth(&owner1)
        .json(&json!({ "principal": "human:founder", "mode": "ro" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ro_acc = ro_tok["access_token"].as_str().unwrap();
    assert_eq!(
        client
            .get(format!("{}/api/auth/status", h1.base_url()))
            .bearer_auth(ro_acc)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let ro_commit = client
        .post(format!("{}/api/v1/commit", h1.base_url()))
        .bearer_auth(ro_acc)
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("note:ro".into()),
                tags: vec!["note".into()],
                owner: "human:founder".into(),
                body: json!({}),
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_commit.status(), StatusCode::FORBIDDEN);

    h1.shutdown().await.unwrap();
    h2.shutdown().await.unwrap();
}

#[tokio::test]
async fn agent_child_token_clamped_to_request_and_single_use_directive_token() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, _store, owner_tok, uid) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let client = http_client();

    // Redeem an invite for `human:alice` (role: member).
    let inv: Value = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_redeem: Value = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": inv["invite_token"], "principal": "human:alice" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_tok = alice_redeem["access_token"].as_str().unwrap();

    // Alice cannot mint a child token for `agent:bob--lead`, `agent:founder--bot`, or `agent:shared` (403).
    for bad_agent in ["agent:bob--lead", "agent:founder--bot", "agent:shared"] {
        let bad = client
            .post(format!("{}/api/v1/tokens", handle.base_url()))
            .bearer_auth(alice_tok)
            .json(&json!({ "principal": bad_agent, "mode": "rw" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), StatusCode::FORBIDDEN);
    }

    // Alice mints `impc1.` child token for `agent:alice--bot`.
    let child: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(alice_tok)
        .json(&json!({ "principal": "agent:alice--bot", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_bot_tok = child["access_token"].as_str().unwrap();
    assert!(alice_bot_tok.starts_with(&format!("impc1.{uid}.")));

    // Remote `agent:alice--bot` claiming `provenance: "directive"` without Directive token is clamped <= Request.
    let clamped_res = client
        .post(format!("{}/api/v1/commit", handle.base_url()))
        .bearer_auth(alice_bot_tok)
        .json(&json!({
            "preconditions": [],
            "provenance": "directive",
            "ops": [
                CommitOp::PutNode {
                    id: Some("note:alice-bot-1".into()),
                    tags: vec!["note".into()],
                    owner: "agent:alice--bot".into(),
                    body: json!({ "msg": "hi" }),
                },
                CommitOp::EmitEvent {
                    kind: "note.posted".into(),
                    actor: "agent:alice--bot".into(),
                    target: "note:alice-bot-1".into(),
                    payload: json!({}),
                },
            ]
        }))
        .send()
        .await
        .unwrap();
    let clamped_status = clamped_res.status();
    let clamped_prov_hdr = clamped_res
        .headers()
        .get(EFFECTIVE_PROVENANCE_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let clamped_text = clamped_res.text().await.unwrap();
    assert_eq!(clamped_status, StatusCode::OK, "body: {clamped_text}");
    assert_eq!(clamped_prov_hdr.as_deref(), Some("request"));
    let clamped_body: Value = serde_json::from_str(&clamped_text).unwrap();
    assert_eq!(
        clamped_body["events"][1]["payload"]["provenance"]
            .as_str()
            .unwrap(),
        "request"
    );

    // Non-owner member Alice cannot mint Directive tokens (403).
    let alice_dir = client
        .post(format!("{}/api/v1/tokens/directives", handle.base_url()))
        .bearer_auth(alice_tok)
        .json(&json!({ "agent_principal": "agent:alice--bot" }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_dir.status(), StatusCode::FORBIDDEN);

    // Owner mints `impc1.` for `agent:founder--bot` + single-use `impd1.` Directive token.
    let owner_bot: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "principal": "agent:founder--bot", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner_bot_tok = owner_bot["access_token"].as_str().unwrap();

    let dir_mint: Value = client
        .post(format!("{}/api/v1/tokens/directives", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "agent_principal": "agent:founder--bot", "ttl_secs": 120 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dtok = dir_mint["directive_token"].as_str().unwrap();
    assert!(dtok.starts_with(&format!("impd1.{uid}.")));

    // Wrong agent (`agent:alice--bot`) presenting owner's Directive token fails (403).
    let wrong_agent = client
        .post(format!("{}/api/v1/commit", handle.base_url()))
        .bearer_auth(alice_bot_tok)
        .header(DIRECTIVE_TOKEN_HEADER, dtok)
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("note:steal-dir".into()),
                tags: vec!["note".into()],
                owner: "agent:alice--bot".into(),
                body: json!({}),
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_agent.status(), StatusCode::FORBIDDEN);

    // Authorized `agent:founder--bot` presents `X-Imp-Directive-Token` -> `Directive` provenance!
    let dir_ok = client
        .post(format!("{}/api/v1/commit", handle.base_url()))
        .bearer_auth(owner_bot_tok)
        .header(DIRECTIVE_TOKEN_HEADER, dtok)
        .json(&json!({
            "preconditions": [],
            "ops": [
                CommitOp::PutNode {
                    id: Some("note:owner-dir-1".into()),
                    tags: vec!["note".into()],
                    owner: "agent:founder--bot".into(),
                    body: json!({ "approved": true }),
                },
                CommitOp::EmitEvent {
                    kind: "note.posted".into(),
                    actor: "agent:founder--bot".into(),
                    target: "note:owner-dir-1".into(),
                    payload: json!({}),
                },
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dir_ok.status(), StatusCode::OK);
    assert_eq!(
        dir_ok
            .headers()
            .get(EFFECTIVE_PROVENANCE_HEADER)
            .unwrap()
            .to_str()
            .unwrap(),
        "directive"
    );
    let dir_body: Value = dir_ok.json().await.unwrap();
    assert_eq!(
        dir_body["events"][1]["payload"]["provenance"]
            .as_str()
            .unwrap(),
        "directive"
    );
    let _ = CommitProvenance::Directive; // compile-time tie to enum

    // Replaying the same single-use Directive token fails (403).
    let dir_replay = client
        .post(format!("{}/api/v1/commit", handle.base_url()))
        .bearer_auth(owner_bot_tok)
        .header(DIRECTIVE_TOKEN_HEADER, dtok)
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("note:owner-dir-2".into()),
                tags: vec!["note".into()],
                owner: "agent:founder--bot".into(),
                body: json!({}),
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dir_replay.status(), StatusCode::FORBIDDEN);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn member_revocation_cascades_to_child_tokens_and_drops_sse_within_two_seconds() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, _store, owner_tok, _uid) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let client = http_client();

    let inv: Value = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_redeem: Value = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": inv["invite_token"], "principal": "human:bob" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_acc = bob_redeem["access_token"].as_str().unwrap().to_string();
    let bob_ref = bob_redeem["refresh_token"].as_str().unwrap().to_string();

    let bob_child: Value = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&bob_acc)
        .json(&json!({ "principal": "agent:bob--worker", "mode": "rw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_child_acc = bob_child["access_token"].as_str().unwrap().to_string();

    // Open SSE stream for `human:bob`.
    let mut sse_resp = client
        .get(format!("{}/api/v1/events", handle.base_url()))
        .bearer_auth(&bob_acc)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    // Read initial hello chunk.
    let first_chunk = tokio::time::timeout(Duration::from_secs(2), sse_resp.chunk())
        .await
        .expect("hello timeout")
        .unwrap();
    assert!(first_chunk.is_some());

    // Revoke `human:bob` via `/api/v1/members/human:bob/revoke` and time SSE drop.
    let started = Instant::now();
    let rev = client
        .post(format!(
            "{}/api/v1/members/human:bob/revoke",
            handle.base_url()
        ))
        .bearer_auth(&owner_tok)
        .json(&json!({ "reason": "offboarded" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), StatusCode::OK);
    let rev_body: Value = rev.json().await.unwrap();
    assert!(rev_body["token_epoch"].as_u64().unwrap() >= 2);
    assert!(rev_body["revoked_tokens"].as_u64().unwrap() >= 2);

    // Wait for SSE stream to close; must finish well under 2 seconds!
    let closed_within_2s = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(_)) = sse_resp.chunk().await {}
    })
    .await
    .is_ok();
    assert!(
        closed_within_2s,
        "SSE stream did not close within 2s (elapsed {:?})",
        started.elapsed()
    );

    // Bob's human token, refresh token, and child agent token are all immediately rejected with 403 Forbidden.
    assert_eq!(
        client
            .get(format!("{}/api/auth/status", handle.base_url()))
            .bearer_auth(&bob_acc)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .get(format!("{}/api/auth/status", handle.base_url()))
            .bearer_auth(&bob_child_acc)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        client
            .post(format!("{}/api/auth/token", handle.base_url()))
            .json(&json!({ "grant_type": "refresh_token", "refresh_token": bob_ref }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn r1_security_regressions_invites_refresh_and_table_delete() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, _store, owner_tok, _uid) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let client = http_client();

    // P0-1a: Unauthenticated invite redemption CANNOT hijack an existing active member (`human:founder`).
    let guest_inv_resp = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "guest" }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_inv_resp.status(), StatusCode::OK);
    let guest_inv_json: Value = guest_inv_resp.json().await.unwrap();
    let guest_tok = guest_inv_json["invite_token"].as_str().unwrap().to_string();

    let hijack_resp = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": guest_tok, "principal": "human:founder" }))
        .send()
        .await
        .unwrap();
    assert_eq!(hijack_resp.status(), StatusCode::CONFLICT);

    // P0-1b: Spoofed client-supplied `email_domain` is rejected fail-closed (`400 Bad Request`).
    let dom_inv_resp = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member", "allowed_domain": "example.com" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dom_inv_resp.status(), StatusCode::OK);
    let dom_inv_json: Value = dom_inv_resp.json().await.unwrap();
    let dom_tok = dom_inv_json["invite_token"].as_str().unwrap().to_string();
    let spoof_resp = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({
            "invite_token": dom_tok,
            "principal": "human:mallory",
            "email_domain": "example.com"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spoof_resp.status(), StatusCode::BAD_REQUEST);
    let no_sso_resp = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": dom_tok, "principal": "human:mallory" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_sso_resp.status(), StatusCode::FORBIDDEN);

    // P0-1c: `admin` cannot revoke an `owner` or `admin` invite (`403 Forbidden`).
    let admin_inv_resp = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_inv_resp.status(), StatusCode::OK);
    let admin_inv_json: Value = admin_inv_resp.json().await.unwrap();
    let admin_tok = admin_inv_json["invite_token"].as_str().unwrap().to_string();
    let adm_redeem = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": admin_tok, "principal": "human:carol" }))
        .send()
        .await
        .unwrap();
    assert_eq!(adm_redeem.status(), StatusCode::OK);
    let adm_json: Value = adm_redeem.json().await.unwrap();
    let carol_acc = adm_json["access_token"].as_str().unwrap().to_string();

    let owner_inv_resp = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_inv_resp.status(), StatusCode::OK);
    let owner_inv_id = owner_inv_resp.json::<Value>().await.unwrap()["invite_id"]
        .as_str()
        .unwrap()
        .to_string();
    let carol_rev = client
        .delete(format!("{}/api/v1/invites/{owner_inv_id}", handle.base_url()))
        .bearer_auth(&carol_acc)
        .send()
        .await
        .unwrap();
    assert_eq!(carol_rev.status(), StatusCode::FORBIDDEN);

    // P1-1: Unauthenticated `POST /api/v1/tokens/refresh` works with only the `impr1.` refresh token!
    let member_inv_resp = client
        .post(format!("{}/api/v1/invites", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap();
    assert_eq!(member_inv_resp.status(), StatusCode::OK);
    let member_tok = member_inv_resp.json::<Value>().await.unwrap()["invite_token"]
        .as_str()
        .unwrap()
        .to_string();
    let bob_redeem = client
        .post(format!("{}/api/v1/invites/redeem", handle.base_url()))
        .json(&json!({ "invite_token": member_tok, "principal": "human:bob" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_redeem.status(), StatusCode::OK);
    let bob_json: Value = bob_redeem.json().await.unwrap();
    let bob_acc = bob_json["access_token"].as_str().unwrap().to_string();
    let bob_ref = bob_json["refresh_token"].as_str().unwrap().to_string();

    // Advance clock past the 15m access-token TTL: `bob_acc` expires (401),
    // yet unauthenticated `POST /api/v1/tokens/refresh` with `bob_ref` succeeds (200).
    clock.fetch_add(16 * 60 * 1000, Ordering::SeqCst);
    assert_eq!(
        client
            .get(format!("{}/api/auth/status", handle.base_url()))
            .bearer_auth(&bob_acc)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let refresh_resp = client
        .post(format!("{}/api/v1/tokens/refresh", handle.base_url()))
        .json(&json!({ "refresh_token": bob_ref }))
        .send()
        .await
        .unwrap();
    assert_eq!(refresh_resp.status(), StatusCode::OK);
    let ref_json: Value = refresh_resp.json().await.unwrap();
    let bob_acc2 = ref_json["access_token"].as_str().unwrap().to_string();
    assert_ne!(bob_acc2, bob_acc);

    // P1-3: Missing `event_seq` fails closed (`404 Not Found`) on directive mint, and `ro` cannot mint/revoke.
    let missing_ev_dir = client
        .post(format!("{}/api/v1/tokens/directives", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({ "agent_principal": "agent:founder--bot", "event_seq": 999_999 }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_ev_dir.status(), StatusCode::NOT_FOUND);

    let ro_bob_tok = client
        .post(format!("{}/api/v1/tokens", handle.base_url()))
        .bearer_auth(&bob_acc2)
        .json(&json!({ "principal": "agent:bob--ro", "mode": "ro" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let ro_revoke = client
        .delete(format!("{}/api/v1/tokens/tok_nonexistent", handle.base_url()))
        .bearer_auth(&ro_bob_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(ro_revoke.status(), StatusCode::FORBIDDEN);

    // P1-2: `TableDelete` on `store_members` via `/api/v1/commit` immediately revokes tokens and drops SSE (<= 2 s).
    let mut bob_sse = client
        .get(format!("{}/api/v1/events", handle.base_url()))
        .bearer_auth(&bob_acc2)
        .send()
        .await
        .unwrap();
    assert_eq!(bob_sse.status(), StatusCode::OK);

    let del_resp = client
        .post(format!("{}/api/v1/commit", handle.base_url()))
        .bearer_auth(&owner_tok)
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text("human:bob".into()),
                actor: "human:founder".into(),
                silent: false,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    let closed_within_2s = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(_)) = bob_sse.chunk().await {}
    })
    .await
    .is_ok();
    assert!(closed_within_2s, "SSE stream did not close within 2s after TableDelete");

    assert_eq!(
        client
            .get(format!("{}/api/auth/status", handle.base_url()))
            .bearer_auth(&bob_acc2)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    handle.shutdown().await.unwrap();
}

const REVOCATION_TAGS: [&str; 4] = ["disabled", "status:suspended", "role:revoked", "rbac:denied"];
const TEST_RELAY_URL: &str = "https://relay.example.com/push";

type BeforeCommitHook =
    Box<dyn FnMut(&MemoryBackend, &[Precondition], &[CommitOp]) -> Result<(), CommitError> + Send>;
type AfterCommitHook = Box<dyn FnMut(&mut CommitResult) + Send>;
type AfterReadHook = Box<dyn FnOnce(&MemoryBackend) + Send>;

#[derive(Clone, Default)]
struct RowPatch {
    role: Option<Option<SqlVal>>,
    status: Option<Option<SqlVal>>,
    clear_version: bool,
}

impl RowPatch {
    fn apply(&self, row: &mut RowData) {
        if let Some(ref role) = self.role {
            match role {
                Some(v) => {
                    row.columns.insert("role".into(), v.clone());
                }
                None => {
                    row.columns.remove("role");
                }
            }
        }
        if let Some(ref status) = self.status {
            match status {
                Some(v) => {
                    row.columns.insert("status".into(), v.clone());
                }
                None => {
                    row.columns.remove("status");
                }
            }
        }
        if self.clear_version {
            row.version = None;
        }
    }
}

#[derive(Default)]
struct FaultState {
    fail_node_reads: HashSet<String>,
    unexpected_node_reads: HashSet<String>,
    fail_node_tag_entries: bool,
    fail_nodes_read: bool,
    fail_edges_read: bool,
    fail_ensure_table_spec: Option<String>,
    tombstones: HashMap<String, Node>,
    member_row_patches: HashMap<String, RowPatch>,
    fail_member_query_on_page: Option<usize>,
    member_query_pages: usize,
    member_query_barrier: Option<(Arc<Barrier>, usize)>,
    before_commit: Option<BeforeCommitHook>,
    after_commit: Option<AfterCommitHook>,
    after_node_read_once: Option<(String, AfterReadHook)>,
    after_member_get_once: Option<(String, AfterReadHook)>,
    after_member_get_nth: Option<(String, usize, AfterReadHook)>,
    member_get_counts: HashMap<String, usize>,
    node_read_counts: HashMap<String, usize>,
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

    fn patch_member_row(patches: &HashMap<String, RowPatch>, row: &mut RowData) {
        let Some(SqlVal::Text(pk)) = row.columns.get("principal") else {
            return;
        };
        if let Some(patch) = patches.get(pk) {
            patch.apply(row);
        }
    }

    fn check_single_read(st: &FaultState, req: &StoreRead) -> Result<(), String> {
        match req {
            StoreRead::Node { id } if st.fail_node_reads.contains(id) => {
                Err(format!("injected node read failure for {id}"))
            }
            StoreRead::NodeTagEntries { .. } if st.fail_node_tag_entries => {
                Err("injected NodeTagEntries failure".into())
            }
            StoreRead::Nodes { .. } if st.fail_nodes_read => Err("injected Nodes failure".into()),
            StoreRead::Edges { .. } if st.fail_edges_read => Err("injected Edges failure".into()),
            _ => Ok(()),
        }
    }

    fn run_before(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<(), CommitError> {
        let mut st = self.faults.lock().unwrap();
        if let Some(ref mut hook) = st.before_commit {
            hook(&self.inner, pre, ops)?;
        }
        Ok(())
    }

    fn run_after(&self, res: &mut CommitResult) {
        let mut st = self.faults.lock().unwrap();
        if let Some(ref mut hook) = st.after_commit {
            hook(res);
        }
    }
}

impl StoreBackend for FaultBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        if let Some(ref msg) = self.faults.lock().unwrap().fail_ensure_table_spec {
            return Err(msg.clone());
        }
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.run_before(preconditions, ops)?;
        let mut res = self.inner.commit(preconditions, ops)?;
        self.run_after(&mut res);
        Ok(res)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.run_before(preconditions, ops)?;
        let mut res = self
            .inner
            .commit_with_meta(caller, preconditions, ops, meta)?;
        self.run_after(&mut res);
        Ok(res)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        {
            let st = self.faults.lock().unwrap();
            match &req {
                StoreRead::Snapshot { reads } => {
                    for sub in reads {
                        Self::check_single_read(&st, sub)?;
                    }
                }
                StoreRead::Node { id } if st.unexpected_node_reads.contains(id) => {
                    return Ok(StoreReadResult::Nodes(Vec::new()));
                }
                other => Self::check_single_read(&st, other)?,
            }
        }
        let mut res = self.inner.read(req.clone())?;
        let after_hook = {
            let mut st = self.faults.lock().unwrap();
            match (&req, &mut res) {
                (StoreRead::Node { id }, StoreReadResult::Node(slot @ None)) => {
                    if let Some(tomb) = st.tombstones.get(id) {
                        *slot = Some(tomb.clone());
                    }
                }
                (StoreRead::Snapshot { reads }, StoreReadResult::Snapshot(snap)) => {
                    for (sub, out) in reads.iter().zip(snap.results.iter_mut()) {
                        if let (StoreRead::Node { id }, StoreReadResult::Node(slot @ None)) =
                            (sub, out)
                        {
                            if let Some(tomb) = st.tombstones.get(id) {
                                *slot = Some(tomb.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
            if let StoreRead::Node { id } = &req {
                *st.node_read_counts.entry(id.clone()).or_insert(0) += 1;
                if st
                    .after_node_read_once
                    .as_ref()
                    .is_some_and(|(target, _)| target == id)
                {
                    st.after_node_read_once.take().map(|(_, h)| h)
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(hook) = after_hook {
            hook(&self.inner);
        }
        Ok(res)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let is_member_scan = matches!(
            &req,
            StoreRead::TableQuery { table, query }
                if table == "store_members" && query.limit != Some(1)
        );
        let member_get_pk = match &req {
            StoreRead::TableGet {
                table,
                pk: SqlVal::Text(pk),
            } if table == "store_members" => Some(pk.clone()),
            _ => None,
        };
        if is_member_scan {
            let mut st = self.faults.lock().unwrap();
            st.member_query_pages += 1;
            if st.fail_member_query_on_page == Some(st.member_query_pages) {
                return Err("injected store_members page failure".into());
            }
        }
        let mut res = self.inner.try_read_table_spec(spec, req)?;
        let mut wait_barrier = None;
        let mut after_get_hook = None;
        {
            let mut st = self.faults.lock().unwrap();
            if spec.name == "store_members" && !st.member_row_patches.is_empty() {
                match &mut res {
                    Some(StoreReadResult::TableRow(Some(row))) => {
                        Self::patch_member_row(&st.member_row_patches, row);
                    }
                    Some(StoreReadResult::TableRows(rows)) => {
                        for row in rows {
                            Self::patch_member_row(&st.member_row_patches, row);
                        }
                    }
                    _ => {}
                }
            }
            if is_member_scan {
                if let Some((ref barrier, ref mut seen)) = st.member_query_barrier {
                    if *seen < 2 {
                        *seen += 1;
                        wait_barrier = Some(Arc::clone(barrier));
                    }
                }
            }
            if let Some(ref pk) = member_get_pk {
                let count = {
                    let entry = st.member_get_counts.entry(pk.clone()).or_insert(0);
                    *entry += 1;
                    *entry
                };
                if st
                    .after_member_get_once
                    .as_ref()
                    .is_some_and(|(target, _)| target == pk)
                {
                    after_get_hook = st.after_member_get_once.take().map(|(_, h)| h);
                } else if st
                    .after_member_get_nth
                    .as_ref()
                    .is_some_and(|(target, nth, _)| target == pk && count == *nth)
                {
                    after_get_hook = st.after_member_get_nth.take().map(|(_, _, h)| h);
                }
            }
        }
        if let Some(hook) = after_get_hook {
            hook(&self.inner);
        }
        if let Some(barrier) = wait_barrier {
            barrier.wait();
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

fn member_put_op(principal: &str, role: &str, status: &str, now: i64) -> CommitOp {
    let mut vals = BTreeMap::new();
    vals.insert("principal".into(), SqlVal::Text(principal.into()));
    vals.insert("external_iss".into(), SqlVal::Null);
    vals.insert("external_sub".into(), SqlVal::Null);
    vals.insert("role".into(), SqlVal::Text(role.into()));
    vals.insert("status".into(), SqlVal::Text(status.into()));
    vals.insert("invited_by".into(), SqlVal::Null);
    vals.insert("joined_at_ms".into(), SqlVal::Int(now));
    vals.insert("updated_at_ms".into(), SqlVal::Int(now));
    CommitOp::TablePut {
        table: "store_members".into(),
        pk: SqlVal::Text(principal.into()),
        values: vals,
        actor: "store".into(),
        silent: false,
    }
}

fn seed_member_raw(backend: &dyn StoreBackend, principal: &str, role: &str, status: &str) {
    backend
        .ensure_table_spec(&store_members_spec())
        .expect("ensure store_members");
    backend
        .commit(&[], &[member_put_op(principal, role, status, epoch_now_ms())])
        .expect("seed member");
}

fn ops_put_member(ops: &[CommitOp], principal: &str) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            CommitOp::TablePut { table, pk: SqlVal::Text(p), .. }
                if table == "store_members" && p == principal
        )
    })
}

fn test_push_config() -> PushConfig {
    PushConfig {
        enabled: true,
        allowed_relays: vec![TEST_RELAY_URL.into()],
        vapid_subject: None,
    }
}

struct SpawnOpts<'a> {
    auth_dir: Option<&'a Path>,
    device_auth: Option<DeviceAuthStore>,
    push: bool,
    grants: &'a [(&'a str, &'a str, AuthScope)],
}

async fn spawn_custom_server(
    store: Store,
    clock_ms: Arc<AtomicI64>,
    opts: SpawnOpts<'_>,
) -> (StoreHttpHandle, ScopedTokenStore, String) {
    spawn_custom_server_with_mu(store, clock_ms, true, opts).await
}

async fn spawn_custom_server_with_mu(
    store: Store,
    clock_ms: Arc<AtomicI64>,
    _server_multi_user: bool,
    opts: SpawnOpts<'_>,
) -> (StoreHttpHandle, ScopedTokenStore, String) {
    let instance_id = opts
        .device_auth
        .as_ref()
        .map_or("inst_m32btest0000000000000000000001", |d| d.instance_id());
    let auth = DigestTokenAuthBackend::new(instance_id);
    for &(tok, principal, scope) in opts.grants {
        auth.insert(
            tok,
            TokenGrant::bearer(Principal::parse(principal).expect("principal"), scope),
        )
        .expect("insert grant");
    }
    let clock: impromptu_store::ClockFn = Arc::new(move || clock_ms.load(Ordering::SeqCst));
    let mut builder = StoreHttpServer::from_store(store.clone())
        .server_auth(
            StoreServerAuth::with_secret([0x42u8; 32], None),
        )
        .auth_backend(Arc::new(auth))
        .auth_clock(clock)
        .sse_revocation_poll_interval(Duration::from_millis(50));
    if let Some(dev) = opts.device_auth {
        builder = builder.device_auth(dev);
    }
    if let Some(dir) = opts.auth_dir {
        builder = builder.auth_dir(dir);
    }
    if opts.push {
        builder = builder.push_config(test_push_config());
    }
    let server = builder.build().expect("build server");
    let scoped = server.scoped_tokens().clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    let uid = store.sync_meta().expect("sync_meta").store_uid;
    (handle, scoped, uid)
}

async fn invite_usage(
    client: &Client,
    base: &str,
    owner_tok: &str,
    invite_id: &str,
) -> (u64, Option<i64>) {
    let list: Value = client
        .get(format!("{base}/api/v1/invites"))
        .bearer_auth(owner_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rec = list["invites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["invite_id"] == invite_id)
        .expect("invite in list");
    (
        rec["uses_count"].as_u64().unwrap(),
        rec.get("last_used_at_ms").and_then(Value::as_i64),
    )
}

async fn read_acl_epoch(client: &Client, base: &str, tok: &str) -> u64 {
    let resp = client
        .get(format!("{base}/api/push/delta?since=0&limit=1"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let etag = resp.headers().get("etag").unwrap().to_str().unwrap();
    parse_weak_etag(etag).expect("parse weak etag").viewer_rev
}

async fn mint_member_pair(client: &Client, base: &str, owner_tok: &str, principal: &str) -> Value {
    let resp = client
        .post(format!("{base}/api/v1/tokens"))
        .bearer_auth(owner_tok)
        .json(&json!({ "principal": principal, "mode": "rw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "mint {principal}");
    resp.json().await.unwrap()
}

fn read_json_file(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn token_revoked_in_db(db: &Value, store_uid: &str, token_id: &str) -> bool {
    db["access_tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["store_uid"] == store_uid && t["token_id"] == token_id)
        .expect("access token in db")["revoked_at_ms"]
        .is_number()
}

#[tokio::test]
async fn ec1_handle_grammar_legacy_revoke_and_child_agent_bounds() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, store, owner_tok, _uid) = spawn_server_with_clock(None, Arc::clone(&clock)).await;
    let base = handle.base_url();
    let client = http_client();

    // Pre-seed a legacy reserved member row to verify mint rejects 400 yet revoke succeeds.
    seed_member_raw(store.backend().as_ref(), "human:system", "member", "active");

    let inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth(&owner_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv_id = inv["invite_id"].as_str().unwrap();
    let inv_tok = inv["invite_token"].as_str().unwrap();

    assert_eq!(RESERVED_MEMBER_IDS.len(), 13);
    let mut bad_humans: Vec<String> = RESERVED_MEMBER_IDS
        .iter()
        .map(|id| format!("human:{id}"))
        .collect();
    bad_humans.push("human:alice--ops".into());
    bad_humans.push("human:Alice".into());
    bad_humans.push(format!("human:{}", "a".repeat(25)));

    for bad in &bad_humans {
        let create = client
            .post(format!("{base}/api/v1/invites"))
            .bearer_auth(&owner_tok)
            .json(&json!({ "role": "member", "bound_principal": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(create.status(), StatusCode::BAD_REQUEST, "create {bad}");

        let redeem = client
            .post(format!("{base}/api/v1/invites/redeem"))
            .json(&json!({ "invite_token": inv_tok, "principal": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(redeem.status(), StatusCode::BAD_REQUEST, "redeem {bad}");

        let mint = client
            .post(format!("{base}/api/v1/tokens"))
            .bearer_auth(&owner_tok)
            .json(&json!({ "principal": bad, "mode": "rw" }))
            .send()
            .await
            .unwrap();
        assert_eq!(mint.status(), StatusCode::BAD_REQUEST, "mint {bad}");
    }
    assert_eq!(invite_usage(&client, &base, &owner_tok, inv_id).await, (0, None));

    // Non-human `store` fails 403 before member lookup (never 404).
    let mint_store = client
        .post(format!("{base}/api/v1/tokens"))
        .bearer_auth(&owner_tok)
        .json(&json!({ "principal": "store", "mode": "rw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_store.status(), StatusCode::FORBIDDEN);

    // Pre-seeded legacy `human:system` remains revocable.
    let rev_legacy = client
        .post(format!("{base}/api/v1/members/human:system/revoke"))
        .bearer_auth(&owner_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(rev_legacy.status(), StatusCode::OK);
    let StoreReadResult::TableRow(Some(sys_row)) = store
        .backend()
        .read(StoreRead::TableGet {
            table: "store_members".into(),
            pk: SqlVal::Text("human:system".into()),
        })
        .unwrap()
    else {
        panic!("missing human:system row");
    };
    assert_eq!(sys_row.columns.get("status"), Some(&SqlVal::Text("revoked".into())));

    // Child mint: 24 + 2 + 24 = 50 B bare ID (56 B with `agent:`) succeeds.
    let owner24 = "a".repeat(24);
    let local24 = "b".repeat(24);
    let human24 = format!("human:{owner24}");
    let agent50 = format!("agent:{owner24}--{local24}");
    assert_eq!(agent50.len(), 56);
    seed_member_raw(store.backend().as_ref(), &human24, "member", "active");
    let pair24 = mint_member_pair(&client, &base, &owner_tok, &human24).await;
    let tok24 = pair24["access_token"].as_str().unwrap();
    for (path, body) in [
        ("/api/v1/tokens", json!({ "principal": agent50, "mode": "rw" })),
        ("/api/v1/tokens/child", json!({ "agent_principal": agent50 })),
    ] {
        let ok = client
            .post(format!("{base}{path}"))
            .bearer_auth(tok24)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK, "50 B bare child via {path}");
    }
    let agent51 = format!("agent:{owner24}--{}", "b".repeat(25));
    let too_long = client
        .post(format!("{base}/api/v1/tokens/child"))
        .bearer_auth(tok24)
        .json(&json!({ "agent_principal": agent51 }))
        .send()
        .await
        .unwrap();
    assert_eq!(too_long.status(), StatusCode::BAD_REQUEST);

    // Child mint namespace and grammar rejections for `human:alice`.
    seed_member_raw(store.backend().as_ref(), "human:alice", "member", "active");
    let alice_pair = mint_member_pair(&client, &base, &owner_tok, "human:alice").await;
    let alice_tok = alice_pair["access_token"].as_str().unwrap();
    for forbidden in ["agent:shared", "agent:bob--lead"] {
        let res = client
            .post(format!("{base}/api/v1/tokens/child"))
            .bearer_auth(alice_tok)
            .json(&json!({ "agent_principal": forbidden }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{forbidden}");
    }
    let local25 = format!("agent:alice--{}", "c".repeat(25));
    for malformed in [
        "agent:alice--",
        "agent:alice--a--b",
        "agent:ALICE--bot",
        local25.as_str(),
    ] {
        let res = client
            .post(format!("{base}/api/v1/tokens/child"))
            .bearer_auth(alice_tok)
            .json(&json!({ "agent_principal": malformed }))
            .send()
            .await
            .unwrap();
        assert!(
            matches!(res.status(), StatusCode::BAD_REQUEST | StatusCode::FORBIDDEN),
            "{malformed} returned {}",
            res.status()
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn ec2_invite_oracle_ttl_zero_node_states_rollback_and_set_multi_user() {
    let client = http_client();
    let owner_tok = "owner-ec2-secret-1234567890";
    let grants = [(owner_tok, "human:founder", AuthScope::Owner)];

    // `ttl_secs: 0` on an empty store leaves 0 `store_members` rows and an unburned invite.
    {
        let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
        let fb = FaultBackend::new();
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let (handle, _scoped, _uid) = spawn_custom_server(
            store,
            clock,
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &grants,
            },
        )
        .await;
        let base = handle.base_url();
        let inv: Value = client
            .post(format!("{base}/api/v1/invites"))
            .bearer_auth(owner_tok)
            .json(&json!({ "role": "owner" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let res = client
            .post(format!("{base}/api/v1/invites/redeem"))
            .json(&json!({
                "invite_token": inv["invite_token"],
                "principal": "human:zoe",
                "ttl_secs": 0,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(store_members_is_populated(&fb.inner), Ok(false));
        assert_eq!(
            invite_usage(&client, &base, owner_tok, inv["invite_id"].as_str().unwrap()).await,
            (0, None)
        );
        handle.shutdown().await.unwrap();
    }

    // Main store starts with `store.is_multi_user() == Ok(false)`.
    let clock = Arc::new(AtomicI64::new(1_700_000_000_000));
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    fb.inner
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("agent:eve".into()),
                tags: vec!["actor".into(), "agent".into()],
                owner: "human:founder".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let (handle, _scoped, uid) = spawn_custom_server(
        store.clone(),
        Arc::clone(&clock),
        SpawnOpts {
            auth_dir: None,
            device_auth: None,
            push: true,
            grants: &grants,
        },
    )
    .await;
    let base = handle.base_url();

    let inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth(owner_tok)
        .json(&json!({ "role": "member", "max_uses": 2 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv_id = inv["invite_id"].as_str().unwrap();
    let inv_tok = inv["invite_token"].as_str().unwrap();

    // Fake/unknown invite token targeting existing `agent:eve` returns 401 (never 409).
    let unknown_tok = format!("impi1.{uid}.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA");
    for fake in [unknown_tok.as_str(), "impi1.not-a-token"] {
        let res = client
            .post(format!("{base}/api/v1/invites/redeem"))
            .json(&json!({ "invite_token": fake, "principal": "human:eve" }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "fake={fake}");
    }

    // Valid invite targeting `agent:eve` returns 409 without burning or touching `last_used_at_ms`.
    let col = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:eve" }))
        .send()
        .await
        .unwrap();
    assert_eq!(col.status(), StatusCode::CONFLICT);
    assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (0, None));

    // Injected read errors on `agent:nina` and `human:nina` return 500 without burning.
    for failing_id in ["agent:nina", "human:nina"] {
        fb.with_faults(|st| {
            st.fail_node_reads.clear();
            st.fail_node_reads.insert(failing_id.into());
        });
        let res = client
            .post(format!("{base}/api/v1/invites/redeem"))
            .json(&json!({ "invite_token": inv_tok, "principal": "human:nina" }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR, "{failing_id}");
        assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (0, None));
    }
    fb.with_faults(|st| st.fail_node_reads.clear());

    // Injected `ensure_table_spec` error returns sanitized 500 and leaves usage unchanged.
    fb.with_faults(|st| st.fail_ensure_table_spec = Some("SECRET_SCHEMA_DETAIL".into()));
    let spec_err = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:nina" }))
        .send()
        .await
        .unwrap();
    assert_eq!(spec_err.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!spec_err.text().await.unwrap().contains("SECRET_SCHEMA_DETAIL"));
    assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (0, None));
    fb.with_faults(|st| st.fail_ensure_table_spec = None);

    // Live revoked `node:human:<id>` -> 403 `member_revoked`; live non-revoked -> 409.
    for (idx, tag) in REVOCATION_TAGS.iter().enumerate() {
        let pid = format!("human:rev{idx}");
        fb.inner
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(pid.clone()),
                    tags: vec!["actor".into(), "human".into(), (*tag).into()],
                    owner: pid.clone(),
                    body: json!({}),
                }],
            )
            .unwrap();
        let res = client
            .post(format!("{base}/api/v1/invites/redeem"))
            .json(&json!({ "invite_token": inv_tok, "principal": pid }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "tag={tag}");
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["error"], "member_revoked", "tag={tag}");
    }
    fb.inner
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("human:live1".into()),
                tags: vec!["actor".into(), "human".into()],
                owner: "human:live1".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    let live_res = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:live1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(live_res.status(), StatusCode::CONFLICT);
    assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (0, None));

    // Concurrent `agent:race1` creation fails `NodeVersion { expected: 0 }` and restores `(0, None)`.
    fb.with_faults(|st| {
        st.before_commit = Some(Box::new(|inner, _pre, ops| {
            if ops_put_member(ops, "human:race1") {
                inner.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("agent:race1".into()),
                        tags: vec!["actor".into(), "agent".into()],
                        owner: "human:founder".into(),
                        body: json!({}),
                    }],
                )?;
            }
            Ok(())
        }));
    });
    let race1 = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:race1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(race1.status(), StatusCode::CONFLICT);
    assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (0, None));
    fb.with_faults(|st| st.before_commit = None);

    // Deleted tombstone `node:human:tomb` (`version >= 1`, `deleted = true`) redeems cleanly
    // and transitions `store.is_multi_user()` to `Ok(true)`.
    fb.inner
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("human:tomb".into()),
                    tags: vec!["actor".into(), "human".into()],
                    owner: "human:tomb".into(),
                    body: json!({}),
                },
                CommitOp::DeleteNode {
                    id: "human:tomb".into(),
                    actor: "store".into(),
                },
            ],
        )
        .unwrap();
    fb.with_faults(|st| {
        st.tombstones.insert(
            "human:tomb".into(),
            Node {
                id: "human:tomb".into(),
                tags: vec!["actor".into(), "human".into()],
                owner: "human:tomb".into(),
                body: json!({}),
                version: 2,
                updated_at: 1_700_000_000_000,
                deleted: true,
            },
        );
    });
    let t1 = 1_700_000_010_000;
    clock.store(t1, Ordering::SeqCst);
    let tomb_res = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:tomb" }))
        .send()
        .await
        .unwrap();
    assert_eq!(tomb_res.status(), StatusCode::OK);
    assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (1, Some(t1)));

    // Second concurrent collision restores prior `last_used_at_ms == Some(t1)` and `uses_count == 1`.
    clock.store(t1 + 5_000, Ordering::SeqCst);
    fb.with_faults(|st| {
        st.before_commit = Some(Box::new(|inner, _pre, ops| {
            if ops_put_member(ops, "human:race2") {
                inner.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("agent:race2".into()),
                        tags: vec!["agent".into()],
                        owner: "human:founder".into(),
                        body: json!({}),
                    }],
                )?;
            }
            Ok(())
        }));
    });
    let race2 = client
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:race2" }))
        .send()
        .await
        .unwrap();
    assert_eq!(race2.status(), StatusCode::CONFLICT);
    assert_eq!(invite_usage(&client, &base, owner_tok, inv_id).await, (1, Some(t1)));
    handle.shutdown().await.unwrap();

    // Post-commit `set_multi_user(true)` failure still bumps `acl_epoch` and keeps use consumed.
    let clock2 = Arc::new(AtomicI64::new(1_700_000_000_000));
    let fb2 = FaultBackend::new();
    seed_member_raw(&fb2.inner, "human:founder", "owner", "active");
    let store2 = Store::from_backend(Arc::clone(&fb2) as Arc<dyn StoreBackend>);
    let (h2, _scoped2, _uid2) = spawn_custom_server(
        store2,
        clock2,
        SpawnOpts {
            auth_dir: None,
            device_auth: None,
            push: true,
            grants: &grants,
        },
    )
    .await;
    let base2 = h2.base_url();
    let inv2: Value = client
        .post(format!("{base2}/api/v1/invites"))
        .bearer_auth(owner_tok)
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let epoch_before = read_acl_epoch(&client, &base2, owner_tok).await;
    fb2.with_faults(|st| {
        st.before_commit = Some(Box::new(|_inner, _pre, ops| {
            let writes_meta = ops.iter().any(|op| {
                matches!(op, CommitOp::PutNode { id: Some(id), .. } if id == "store:meta")
            });
            if writes_meta {
                return Err(CommitError::Backend("SECRET_META_ERR".into()));
            }
            Ok(())
        }));
    });
    let meta_fail = client
        .post(format!("{base2}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv2["invite_token"], "principal": "human:post" }))
        .send()
        .await
        .unwrap();
    assert_eq!(meta_fail.status(), StatusCode::OK);
    assert!(!meta_fail.text().await.unwrap().contains("SECRET_META_ERR"));
    assert!(read_acl_epoch(&client, &base2, owner_tok).await > epoch_before);
    assert_eq!(
        invite_usage(&client, &base2, owner_tok, inv2["invite_id"].as_str().unwrap())
            .await
            .0,
        1
    );
    h2.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ec3_revocation_last_owner_toctou_malformed_rows_and_caller_revocation() {
    let client = http_client();

    // Concurrent mutual revocation of the last 2 active Owners on an Rbac-free Store:
    // exactly 1 succeeds (200) and 1 fails (409), leaving 1 active Owner.
    {
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:owner1", "owner", "active");
        seed_member_raw(&fb.inner, "human:owner2", "owner", "active");
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let grants = [
            ("tok-owner1", "human:owner1", AuthScope::Owner),
            ("tok-owner2", "human:owner2", AuthScope::Owner),
        ];
        let (handle, _scoped, _uid) = spawn_custom_server(
            store,
            clock,
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &grants,
            },
        )
        .await;
        fb.with_faults(|st| st.member_query_barrier = Some((Arc::new(Barrier::new(2)), 0)));
        let base = handle.base_url();
        let (r1, r2) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                client
                    .post(format!("{base}/api/v1/members/human:owner2/revoke"))
                    .bearer_auth("tok-owner1")
                    .send(),
                client
                    .post(format!("{base}/api/v1/members/human:owner1/revoke"))
                    .bearer_auth("tok-owner2")
                    .send(),
            )
        })
        .await
        .expect("concurrent owner revoke did not finish");
        let mut statuses = vec![r1.unwrap().status(), r2.unwrap().status()];
        statuses.sort_by_key(StatusCode::as_u16);
        assert_eq!(statuses, vec![StatusCode::OK, StatusCode::CONFLICT]);

        let StoreReadResult::TableRows(rows) = fb
            .inner
            .read(StoreRead::TableQuery {
                table: "store_members".into(),
                query: TableQuery::new(),
            })
            .unwrap()
        else {
            panic!("expected TableRows");
        };
        let active_owners = rows
            .iter()
            .filter(|r| {
                r.columns.get("role") == Some(&SqlVal::Text("owner".into()))
                    && r.columns.get("status") == Some(&SqlVal::Text("active".into()))
            })
            .count();
        assert_eq!(active_owners, 1);
        handle.shutdown().await.unwrap();
    }

    // Trimmed `" Owner "` / `" active "` is honored; non-canonical `human:OWNER` never counts as surviving.
    {
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:OWNER", "owner", "active");
        seed_member_raw(&fb.inner, "human:owner1", "owner", "active");
        seed_member_raw(&fb.inner, "human:owner2", " Owner ", " active ");
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let grants = [
            ("tok-owner1", "human:owner1", AuthScope::Owner),
            ("tok-owner2", "human:owner2", AuthScope::Owner),
        ];
        let (handle, _scoped, _uid) = spawn_custom_server(
            store,
            clock,
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &grants,
            },
        )
        .await;
        let base = handle.base_url();
        let rev1 = client
            .post(format!("{base}/api/v1/members/human:owner1/revoke"))
            .bearer_auth("tok-owner2")
            .send()
            .await
            .unwrap();
        assert_eq!(rev1.status(), StatusCode::OK);
        let rev2 = client
            .post(format!("{base}/api/v1/members/human:owner2/revoke"))
            .bearer_auth("tok-owner2")
            .send()
            .await
            .unwrap();
        assert_eq!(rev2.status(), StatusCode::CONFLICT);
        handle.shutdown().await.unwrap();
    }

    // Malformed target rows return 500 (never letting Admin revoke a corrupt row),
    // and caller nodes carrying any of the 4 revocation tags get 403 on all admin actions.
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    seed_member_raw(&fb.inner, "human:owner2", "owner", "active");
    seed_member_raw(&fb.inner, "human:adm", "admin", "active");
    seed_member_raw(&fb.inner, "human:victim", "member", "active");
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let grants = [
        ("tok-founder", "human:founder", AuthScope::Owner),
        ("tok-owner2", "human:owner2", AuthScope::Owner),
        ("tok-adm", "human:adm", AuthScope::Peer),
    ];
    let (handle, _scoped, _uid) = spawn_custom_server(
        store,
        clock,
        SpawnOpts {
            auth_dir: None,
            device_auth: None,
            push: false,
            grants: &grants,
        },
    )
    .await;
    let base = handle.base_url();

    let corrupt_cases = [
        ("missing role", RowPatch { role: Some(None), ..Default::default() }),
        ("non-text role", RowPatch { role: Some(Some(SqlVal::Int(7))), ..Default::default() }),
        ("unknown role", RowPatch { role: Some(Some(SqlVal::Text("superuser".into()))), ..Default::default() }),
        ("missing status", RowPatch { status: Some(None), ..Default::default() }),
        ("non-text status", RowPatch { status: Some(Some(SqlVal::Bool(true))), ..Default::default() }),
        ("unknown status", RowPatch { status: Some(Some(SqlVal::Text("paused".into()))), ..Default::default() }),
        ("missing version", RowPatch { clear_version: true, ..Default::default() }),
    ];
    for (label, patch) in corrupt_cases {
        fb.with_faults(|st| {
            st.member_row_patches.insert("human:victim".into(), patch);
        });
        for caller_tok in ["tok-adm", "tok-founder"] {
            let res = client
                .post(format!("{base}/api/v1/members/human:victim/revoke"))
                .bearer_auth(caller_tok)
                .send()
                .await
                .unwrap();
            assert_eq!(
                res.status(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "{label} as {caller_tok}"
            );
        }
    }
    fb.with_faults(|st| st.member_row_patches.clear());
    let StoreReadResult::TableRow(Some(victim_row)) = fb
        .inner
        .read(StoreRead::TableGet {
            table: "store_members".into(),
            pk: SqlVal::Text("human:victim".into()),
        })
        .unwrap()
    else {
        panic!("missing victim");
    };
    assert_eq!(victim_row.columns.get("status"), Some(&SqlVal::Text("active".into())));

    let inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth("tok-founder")
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let inv_id = inv["invite_id"].as_str().unwrap();

    for (caller_id, caller_tok) in [("human:owner2", "tok-owner2"), ("human:adm", "tok-adm")] {
        for tag in REVOCATION_TAGS {
            fb.inner
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(caller_id.into()),
                        tags: vec!["actor".into(), "human".into(), tag.into()],
                        owner: caller_id.into(),
                        body: json!({}),
                    }],
                )
                .unwrap();
            let c_inv = client
                .post(format!("{base}/api/v1/invites"))
                .bearer_auth(caller_tok)
                .json(&json!({ "role": "member" }))
                .send()
                .await
                .unwrap();
            assert_eq!(c_inv.status(), StatusCode::FORBIDDEN, "create {caller_id} {tag}");
            let l_inv = client
                .get(format!("{base}/api/v1/invites"))
                .bearer_auth(caller_tok)
                .send()
                .await
                .unwrap();
            assert_eq!(l_inv.status(), StatusCode::FORBIDDEN, "list {caller_id} {tag}");
            let d_inv = client
                .delete(format!("{base}/api/v1/invites/{inv_id}"))
                .bearer_auth(caller_tok)
                .send()
                .await
                .unwrap();
            assert_eq!(d_inv.status(), StatusCode::FORBIDDEN, "delete {caller_id} {tag}");
            let mint = client
                .post(format!("{base}/api/v1/tokens"))
                .bearer_auth(caller_tok)
                .json(&json!({ "principal": "human:victim", "mode": "rw" }))
                .send()
                .await
                .unwrap();
            assert_eq!(mint.status(), StatusCode::FORBIDDEN, "mint {caller_id} {tag}");
            let rev = client
                .post(format!("{base}/api/v1/members/human:victim/revoke"))
                .bearer_auth(caller_tok)
                .send()
                .await
                .unwrap();
            assert_eq!(rev.status(), StatusCode::FORBIDDEN, "revoke {caller_id} {tag}");
        }
    }
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn ec4_owned_agent_pagination_owned_by_add_tags_cas_and_protected_writes() {
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    seed_member_raw(&fb.inner, "human:bob", "member", "active");
    seed_member_raw(&fb.inner, "human:dan", "member", "active");

    let mut seed_ops = vec![
        CommitOp::PutNode {
            id: Some("human:bob".into()),
            tags: vec!["actor".into(), "human".into(), "role:member".into()],
            owner: "human:bob".into(),
            body: json!({ "bio": "keep" }),
        },
        CommitOp::PutNode {
            id: Some("agent:bob--agentonly".into()),
            tags: vec!["agent".into()],
            owner: "human:bob".into(),
            body: json!({ "kind": "agentonly" }),
        },
        CommitOp::PutNode {
            id: Some("agent:bob--edge".into()),
            tags: Vec::new(),
            owner: "human:bob".into(),
            body: json!({ "kind": "untagged" }),
        },
        CommitOp::PutEdge {
            src: "agent:bob--edge".into(),
            dst: Handle::Human("bob".into()),
            kind: Some(EDGE_KIND_OWNED_BY.into()),
            actor: "store".into(),
        },
        CommitOp::PutNode {
            id: Some("agent:bob--already".into()),
            tags: vec!["agent".into(), "role:revoked".into(), "offline".into()],
            owner: "human:bob".into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("agent:bob--deleted".into()),
            tags: vec!["agent".into()],
            owner: "human:bob".into(),
            body: json!({}),
        },
        CommitOp::PutEdge {
            src: "agent:bob--deleted".into(),
            dst: Handle::Human("bob".into()),
            kind: Some(EDGE_KIND_OWNED_BY.into()),
            actor: "store".into(),
        },
        CommitOp::DeleteNode {
            id: "agent:bob--deleted".into(),
            actor: "store".into(),
        },
        CommitOp::PutNode {
            id: Some("agent:bob--w1".into()),
            tags: vec!["actor".into(), "agent".into()],
            owner: "human:bob".into(),
            body: json!({ "beat": 1 }),
        },
        CommitOp::PutNode {
            id: Some("agent:bob--w2".into()),
            tags: vec!["actor".into(), "agent".into()],
            owner: "human:bob".into(),
            body: json!({ "beat": 1 }),
        },
        CommitOp::PutNode {
            id: Some("agent:alice--keep".into()),
            tags: vec!["actor".into(), "agent".into()],
            owner: "human:alice".into(),
            body: json!({}),
        },
        CommitOp::PutNode {
            id: Some("agent:dan--w1".into()),
            tags: vec!["agent".into()],
            owner: "human:dan".into(),
            body: json!({ "beat": 0 }),
        },
    ];
    for i in 0..10 {
        seed_ops.push(CommitOp::PutNode {
            id: Some(format!("agent:bob--old{i}")),
            tags: vec!["actor".into(), "agent".into()],
            owner: "human:bob".into(),
            body: json!({ "i": i }),
        });
    }
    fb.inner.commit(&[], &seed_ops).unwrap();

    // Seed 1,020 newer `agent:decoy-*` nodes so `agent:bob--*` sit past the first 1,000 entries.
    for batch in 0..6 {
        let ops: Vec<CommitOp> = (0..170)
            .map(|j| CommitOp::PutNode {
                id: Some(format!("agent:decoy-{:04}", batch * 170 + j)),
                tags: vec!["actor".into(), "agent".into()],
                owner: "human:founder".into(),
                body: json!({}),
            })
            .collect();
        fb.inner.commit(&[], &ops).unwrap();
    }

    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    assert!(store.hooks().is_some(), "ProtectedWrites hooks must be attached");
    assert!(store
        .commit_as(
            &Caller::raw("agent:alice--keep"),
            &[],
            &[CommitOp::AddTags {
                id: "agent:bob--w1".into(),
                tags: vec!["role:revoked".into()],
                actor: "agent:alice--keep".into(),
            }],
        )
        .is_err());
    let already_ver = store.node_get("agent:bob--already").unwrap().unwrap().version;

    let grants = [("tok-founder", "human:founder", AuthScope::Owner)];
    let (handle, _scoped, _uid) = spawn_custom_server(
        store.clone(),
        clock,
        SpawnOpts {
            auth_dir: None,
            device_auth: None,
            push: false,
            grants: &grants,
        },
    )
    .await;
    let base = handle.base_url();
    let client = http_client();

    // Read errors on tag entries, owned_by edges, or candidate node reads fail closed with 500.
    for mode in 0..3 {
        fb.with_faults(|st| {
            st.fail_node_tag_entries = mode == 0;
            st.fail_nodes_read = mode == 0;
            st.fail_edges_read = mode == 1;
            st.fail_node_reads.clear();
            if mode == 2 {
                st.fail_node_reads.insert("agent:bob--w1".into());
            }
        });
        let res = client
            .post(format!("{base}/api/v1/members/human:bob/revoke"))
            .bearer_auth("tok-founder")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::INTERNAL_SERVER_ERROR, "mode={mode}");
    }
    fb.with_faults(|st| {
        st.fail_node_tag_entries = false;
        st.fail_nodes_read = false;
        st.fail_edges_read = false;
        st.fail_node_reads.clear();
    });

    // Attempt 1 races with a heartbeat PutNode on `agent:bob--w1`;
    // attempt 2 races with a DeleteNode on `agent:bob--w2`; attempt 3 commits cleanly.
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_c = Arc::clone(&attempts);
    fb.with_faults(|st| {
        st.before_commit = Some(Box::new(move |inner, _pre, ops| {
            if ops_put_member(ops, "human:bob") {
                match attempts_c.fetch_add(1, Ordering::SeqCst) {
                    0 => {
                        inner.commit(
                            &[],
                            &[CommitOp::PutNode {
                                id: Some("agent:bob--w1".into()),
                                tags: vec!["actor".into(), "agent".into()],
                                owner: "human:bob".into(),
                                body: json!({ "beat": 2 }),
                            }],
                        )?;
                    }
                    1 => {
                        inner.commit(
                            &[],
                            &[CommitOp::DeleteNode {
                                id: "agent:bob--w2".into(),
                                actor: "store".into(),
                            }],
                        )?;
                    }
                    _ => {}
                }
            }
            Ok(())
        }));
    });

    let rev = client
        .post(format!("{base}/api/v1/members/human:bob/revoke"))
        .bearer_auth("tok-founder")
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), StatusCode::OK);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    let mut expected_tagged = vec![
        "human:bob".to_string(),
        "agent:bob--agentonly".to_string(),
        "agent:bob--edge".to_string(),
        "agent:bob--w1".to_string(),
    ];
    expected_tagged.extend((0..10).map(|i| format!("agent:bob--old{i}")));
    for id in &expected_tagged {
        let node = store.node_get(id).unwrap().unwrap_or_else(|| panic!("missing {id}"));
        assert!(node.has_tag("role:revoked"), "{id} missing role:revoked");
        assert!(node.has_tag("offline"), "{id} missing offline");
    }
    assert_eq!(
        store.node_get("agent:bob--w1").unwrap().unwrap().body,
        json!({ "beat": 2 })
    );
    assert!(store.node_get("agent:bob--w2").unwrap().is_none());
    assert!(store.node_get("agent:bob--deleted").unwrap().is_none());
    assert_eq!(
        store.node_get("agent:bob--already").unwrap().unwrap().version,
        already_ver
    );
    let alice = store.node_get("agent:alice--keep").unwrap().unwrap();
    assert!(!alice.has_tag("role:revoked") && !alice.has_tag("offline"));

    // Persistent CAS contention stops after at most 4 attempts and returns 409.
    let dan_attempts = Arc::new(AtomicUsize::new(0));
    let dan_attempts_c = Arc::clone(&dan_attempts);
    fb.with_faults(|st| {
        st.before_commit = Some(Box::new(move |inner, _pre, ops| {
            if ops_put_member(ops, "human:dan") {
                let n = dan_attempts_c.fetch_add(1, Ordering::SeqCst) + 1;
                inner.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some("agent:dan--w1".into()),
                        tags: vec!["agent".into()],
                        owner: "human:dan".into(),
                        body: json!({ "beat": n }),
                    }],
                )?;
            }
            Ok(())
        }));
    });
    let dan_rev = client
        .post(format!("{base}/api/v1/members/human:dan/revoke"))
        .bearer_auth("tok-founder")
        .send()
        .await
        .unwrap();
    assert_eq!(dan_rev.status(), StatusCode::CONFLICT);
    assert_eq!(dan_attempts.load(Ordering::SeqCst), 4);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn ec5_paginated_store_members_sync_strict_events_and_invalid_roles() {
    let tmp = tempfile::tempdir().unwrap();
    let (auth_dir, _) = ensure_auth_dir_and_instance_id(&tmp.path().join("auth"), &[]).unwrap();
    let db_path = auth_dir.join(SCOPED_TOKENS_DB_FILENAME);
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let fb = FaultBackend::new();
    fb.inner.ensure_table_spec(&store_members_spec()).unwrap();
    let other_spec = TableSpec {
        name: "store_members_other".into(),
        primary_key: "principal".into(),
        columns: vec![ColSpec::new("principal", ColType::Text)],
        indexes: Vec::new(),
        versioned: true,
    };
    fb.inner.ensure_table_spec(&other_spec).unwrap();

    let now = epoch_now_ms();
    let mut ops = vec![
        member_put_op("human:founder", "owner", "active", now),
        member_put_op("human:bob", "member", "active", now),
        member_put_op("human:badrole", "member", "active", now),
        member_put_op("human:badrole2", "member", "active", now),
        member_put_op("human:badstat", "member", "active", now),
        member_put_op("human:badstat2", "member", "active", now),
        member_put_op("human:guest1", "guest", "active", now),
        member_put_op("human:zkeep", "member", "active", now),
        member_put_op("human:zoe", "member", "active", now),
        member_put_op("human:zowner", "owner", "active", now),
        member_put_op("human:zrev", "member", "active", now),
    ];
    ops.extend((0..520).map(|i| member_put_op(&format!("human:m{i:03}"), "member", "active", now)));
    fb.inner.commit(&[], &ops).unwrap();

    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let grants = [
        ("tok-founder", "human:founder", AuthScope::Owner),
        ("tok-zowner", "human:zowner", AuthScope::Owner),
    ];
    let (handle, scoped, uid) = spawn_custom_server(
        store,
        clock,
        SpawnOpts {
            auth_dir: Some(&auth_dir),
            device_auth: None,
            push: true,
            grants: &grants,
        },
    )
    .await;
    let base = handle.base_url();
    let client = http_client();

    let bob = mint_member_pair(&client, &base, "tok-founder", "human:bob").await;
    let zoe = mint_member_pair(&client, &base, "tok-founder", "human:zoe").await;
    let zkeep = mint_member_pair(&client, &base, "tok-founder", "human:zkeep").await;
    let zrev = mint_member_pair(&client, &base, "tok-founder", "human:zrev").await;
    let badrole = mint_member_pair(&client, &base, "tok-founder", "human:badrole").await;
    let badrole2 = mint_member_pair(&client, &base, "tok-founder", "human:badrole2").await;
    let badstat = mint_member_pair(&client, &base, "tok-founder", "human:badstat").await;
    let badstat2 = mint_member_pair(&client, &base, "tok-founder", "human:badstat2").await;

    // Partial-page error on page 2 must NOT revoke anyone (neither page-1 `bob` nor page-2 `zkeep`).
    seed_member_raw(&fb.inner, "human:bob", "member", "revoked");
    seed_member_raw(&fb.inner, "human:zrev", "member", "revoked");
    fb.with_faults(|st| {
        st.member_query_pages = 0;
        st.fail_member_query_on_page = Some(2);
    });
    scoped.sync_revoked_members_from_backend(fb.as_ref());
    let db = read_json_file(&db_path);
    assert!(!token_revoked_in_db(&db, &uid, bob["token_id"].as_str().unwrap()));
    assert!(!token_revoked_in_db(&db, &uid, zkeep["token_id"].as_str().unwrap()));

    fb.with_faults(|st| {
        st.member_query_pages = 0;
        st.fail_member_query_on_page = Some(2);
    });
    let mut m0_vals = BTreeMap::new();
    m0_vals.insert("updated_at_ms".into(), SqlVal::Int(now + 1));
    let touch = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::TablePatch {
                table: "store_members".into(),
                pk: SqlVal::Text("human:m000".into()),
                fields: m0_vals.clone(),
                actor: "human:founder".into(),
                silent: false,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(touch.status(), StatusCode::OK);
    let db = read_json_file(&db_path);
    assert!(!token_revoked_in_db(&db, &uid, bob["token_id"].as_str().unwrap()));
    assert!(!token_revoked_in_db(&db, &uid, zkeep["token_id"].as_str().unwrap()));

    // Full paginated `sync_revoked_members_from_backend` reads >= 2 pages and revokes both.
    fb.with_faults(|st| {
        st.member_query_pages = 0;
        st.fail_member_query_on_page = None;
    });
    scoped.sync_revoked_members_from_backend(fb.as_ref());
    assert!(fb.with_faults(|st| st.member_query_pages) >= 2);
    let db = read_json_file(&db_path);
    assert!(token_revoked_in_db(&db, &uid, bob["token_id"].as_str().unwrap()));
    assert!(token_revoked_in_db(&db, &uid, zrev["token_id"].as_str().unwrap()));
    assert!(!token_revoked_in_db(&db, &uid, zkeep["token_id"].as_str().unwrap()));

    // Non-`table.*` EmitEvent and `table:store_members_other` are ignored.
    let epoch_before = read_acl_epoch(&client, &base, "tok-founder").await;
    fb.with_faults(|st| {
        st.member_query_pages = 0;
        st.after_commit = Some(Box::new(|res| {
            for ev in &mut res.events {
                if ev.target.starts_with("store_members_other:") {
                    ev.target = "table:store_members_other".into();
                }
            }
        }));
    });
    let mut other_vals = BTreeMap::new();
    other_vals.insert("principal".into(), SqlVal::Text("human:unlisted".into()));
    let ignored = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [
                CommitOp::EmitEvent {
                    kind: "note.posted".into(),
                    actor: "human:founder".into(),
                    target: "store_members".into(),
                    payload: json!({ "table": "store_members", "pk": "human:unlisted" }),
                },
                CommitOp::TablePut {
                    table: "store_members_other".into(),
                    pk: SqlVal::Text("human:unlisted".into()),
                    values: other_vals,
                    actor: "human:founder".into(),
                    silent: false,
                },
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ignored.status(), StatusCode::OK);
    assert_eq!(read_acl_epoch(&client, &base, "tok-founder").await, epoch_before);
    assert_eq!(fb.with_faults(|st| st.member_query_pages), 0);
    let db = read_json_file(&db_path);
    assert!(db["member_epochs"].get(format!("{uid}|human:unlisted")).is_none());

    // Bare `store_members:human:zoe` `table.*` event (no `payload.table`) triggers revocation,
    // while a companion non-`store_members` event's `payload.pk` is ignored.
    fb.with_faults(|st| {
        st.member_query_pages = 0;
        st.after_commit = Some(Box::new(|res| {
            for ev in &mut res.events {
                if ev.target == "store_members:human:zoe" {
                    ev.payload = json!({});
                }
            }
        }));
    });
    let del_zoe = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [
                CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:zoe".into()),
                    actor: "human:founder".into(),
                    silent: false,
                },
                CommitOp::EmitEvent {
                    kind: "note.posted".into(),
                    actor: "human:founder".into(),
                    target: "note:1".into(),
                    payload: json!({ "pk": "human:bystander" }),
                },
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_zoe.status(), StatusCode::OK);
    assert!(fb.with_faults(|st| st.member_query_pages) >= 2);
    let db = read_json_file(&db_path);
    assert!(token_revoked_in_db(&db, &uid, zoe["token_id"].as_str().unwrap()));
    assert!(!token_revoked_in_db(&db, &uid, zkeep["token_id"].as_str().unwrap()));
    assert!(db["member_epochs"].get(format!("{uid}|human:bystander")).is_none());
    fb.with_faults(|st| st.after_commit = None);

    // Invalid role / guest / non-Text status fail `mint_directive_token` & `refresh_member_tokens`
    // and trigger revocation on commit sync.
    fb.with_faults(|st| {
        st.member_row_patches.insert(
            "human:badrole".into(),
            RowPatch { role: Some(Some(SqlVal::Text("wizard".into()))), ..Default::default() },
        );
        st.member_row_patches.insert(
            "human:badrole2".into(),
            RowPatch { role: Some(Some(SqlVal::Text("wizard".into()))), ..Default::default() },
        );
        st.member_row_patches.insert(
            "human:badstat".into(),
            RowPatch { status: Some(Some(SqlVal::Int(1))), ..Default::default() },
        );
        st.member_row_patches.insert(
            "human:badstat2".into(),
            RowPatch { status: Some(Some(SqlVal::Int(1))), ..Default::default() },
        );
    });
    for agent in ["agent:badrole--bot", "agent:guest1--bot", "agent:badstat--bot"] {
        let dir = client
            .post(format!("{base}/api/v1/tokens/directives"))
            .bearer_auth("tok-founder")
            .json(&json!({ "agent_principal": agent }))
            .send()
            .await
            .unwrap();
        assert_eq!(dir.status(), StatusCode::FORBIDDEN, "directive {agent}");
    }
    for pair in [&badrole, &badstat] {
        let refresh = client
            .post(format!("{base}/api/v1/tokens/refresh"))
            .json(&json!({ "refresh_token": pair["refresh_token"] }))
            .send()
            .await
            .unwrap();
        assert_eq!(refresh.status(), StatusCode::FORBIDDEN, "refresh {}", pair["principal"]);
    }
    let db = read_json_file(&db_path);
    assert!(token_revoked_in_db(&db, &uid, badrole["token_id"].as_str().unwrap()));
    assert!(token_revoked_in_db(&db, &uid, badstat["token_id"].as_str().unwrap()));

    m0_vals.insert("updated_at_ms".into(), SqlVal::Int(now + 2));
    let sync_commit = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::TablePatch {
                table: "store_members".into(),
                pk: SqlVal::Text("human:m000".into()),
                fields: m0_vals,
                actor: "human:founder".into(),
                silent: false,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sync_commit.status(), StatusCode::OK);
    let db = read_json_file(&db_path);
    assert!(token_revoked_in_db(&db, &uid, badrole2["token_id"].as_str().unwrap()));
    assert!(token_revoked_in_db(&db, &uid, badstat2["token_id"].as_str().unwrap()));

    // `handle_revoke_member` uses `TableGet` only for non-owners, and paginates to find `zowner`.
    fb.with_faults(|st| st.member_query_pages = 0);
    let rev_member = client
        .post(format!("{base}/api/v1/members/human:m001/revoke"))
        .bearer_auth("tok-founder")
        .send()
        .await
        .unwrap();
    assert_eq!(rev_member.status(), StatusCode::OK);
    assert_eq!(fb.with_faults(|st| st.member_query_pages), 0);

    let rev_founder = client
        .post(format!("{base}/api/v1/members/human:founder/revoke"))
        .bearer_auth("tok-zowner")
        .send()
        .await
        .unwrap();
    assert_eq!(rev_founder.status(), StatusCode::OK);
    assert!(fb.with_faults(|st| st.member_query_pages) >= 2);

    handle.shutdown().await.unwrap();
}

async fn put_wake_push_sub(client: &Client, base: &str, tok: &str, sub_id: &str) {
    let resp = client
        .put(format!("{base}/api/push/subscriptions/{sub_id}"))
        .bearer_auth(tok)
        .json(&json!({
            "transport": "relay",
            "relay_url": TEST_RELAY_URL,
            "relay_token": format!("relay-tok-{sub_id}"),
            "route_id": format!("route-{sub_id}"),
            "mode": "wake",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "put push sub {sub_id}");
}

fn pair_device_token(dev: &DeviceAuthStore, principal: &str, scope: DeviceScope) -> String {
    let offer = dev
        .start_pairing(PairStartInput {
            principal: principal.into(),
            scope,
            label: Some(format!("dev-{principal}")),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev.instance_id().to_string(),
        })
        .expect("start pairing");
    dev.exchange_pairing(
        PairExchangeInput {
            code: offer.code,
            device_label: Some(format!("dev-{principal}")),
            ..Default::default()
        },
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        dev.instance_id(),
    )
    .expect("exchange pairing")
    .access_token
}

fn push_sub_ids(path: &Path) -> Vec<String> {
    let db = read_json_file(path);
    let mut ids: Vec<String> = db["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn ec5_cross_store_uid_isolation_and_push_pruning() {
    let client = http_client();

    // Cross-`store_uid` records in a shared `scoped_tokens.db` stay untouched on revoke.
    {
        let tmp = tempfile::tempdir().unwrap();
        let (auth_dir, _) = ensure_auth_dir_and_instance_id(&tmp.path().join("auth"), &[]).unwrap();
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let (h1, s1, o1, uid1) = spawn_server_with_clock(Some(&auth_dir), Arc::clone(&clock)).await;
        let (h2, s2, o2, uid2) = spawn_server_with_clock(Some(&auth_dir), Arc::clone(&clock)).await;
        assert_ne!(uid1, uid2);
        seed_member_raw(s1.backend().as_ref(), "human:bob", "member", "active");
        seed_member_raw(s2.backend().as_ref(), "human:bob", "member", "active");

        let b1 = mint_member_pair(&client, &h1.base_url(), &o1, "human:bob").await;
        let b2 = mint_member_pair(&client, &h2.base_url(), &o2, "human:bob").await;
        let c1: Value = client
            .post(format!("{}/api/v1/tokens/child", h1.base_url()))
            .bearer_auth(b1["access_token"].as_str().unwrap())
            .json(&json!({ "agent_principal": "agent:bob--w1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let c2: Value = client
            .post(format!("{}/api/v1/tokens/child", h2.base_url()))
            .bearer_auth(b2["access_token"].as_str().unwrap())
            .json(&json!({ "agent_principal": "agent:bob--w1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let d1: Value = client
            .post(format!("{}/api/v1/tokens/directives", h1.base_url()))
            .bearer_auth(&o1)
            .json(&json!({ "agent_principal": "agent:bob--w1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let d2: Value = client
            .post(format!("{}/api/v1/tokens/directives", h2.base_url()))
            .bearer_auth(&o2)
            .json(&json!({ "agent_principal": "agent:bob--w1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // Store 1 cannot revoke Store 2's token by `token_id`.
        let cross_del = client
            .delete(format!(
                "{}/api/v1/tokens/{}",
                h1.base_url(),
                b2["token_id"].as_str().unwrap()
            ))
            .bearer_auth(&o1)
            .send()
            .await
            .unwrap();
        assert_eq!(cross_del.status(), StatusCode::NOT_FOUND);

        // Revoking `human:bob` on Store 1 leaves Store 2's family, access, child, and directive live.
        let rev1 = client
            .post(format!("{}/api/v1/members/human:bob/revoke", h1.base_url()))
            .bearer_auth(&o1)
            .send()
            .await
            .unwrap();
        assert_eq!(rev1.status(), StatusCode::OK);

        let db = read_json_file(&auth_dir.join(SCOPED_TOKENS_DB_FILENAME));
        assert!(token_revoked_in_db(&db, &uid1, b1["token_id"].as_str().unwrap()));
        assert!(token_revoked_in_db(&db, &uid1, c1["token_id"].as_str().unwrap()));
        assert!(!token_revoked_in_db(&db, &uid2, b2["token_id"].as_str().unwrap()));
        assert!(!token_revoked_in_db(&db, &uid2, c2["token_id"].as_str().unwrap()));
        let dir_revoked = |uid: &str, did: &str| {
            db["directive_tokens"]
                .as_array()
                .unwrap()
                .iter()
                .find(|d| d["store_uid"] == uid && d["directive_id"] == did)
                .expect("directive in db")["revoked_at_ms"]
                .is_number()
        };
        assert!(dir_revoked(&uid1, d1["directive_id"].as_str().unwrap()));
        assert!(!dir_revoked(&uid2, d2["directive_id"].as_str().unwrap()));
        assert_eq!(
            client
                .get(format!("{}/api/auth/status", h2.base_url()))
                .bearer_auth(b2["access_token"].as_str().unwrap())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .get(format!("{}/api/auth/status", h2.base_url()))
                .bearer_auth(c2["access_token"].as_str().unwrap())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        h1.shutdown().await.unwrap();
        h2.shutdown().await.unwrap();
    }

    // Both `handle_revoke_member` and raw `store_members` `TableDelete` prune both
    // `device_id: None` and device-bound push subscriptions, leaving `human:founder` intact.
    let tmp = tempfile::tempdir().unwrap();
    let dev = DeviceAuthStore::open(tmp.path()).expect("open device_auth");
    let push_db_path = tmp.path().join(PUSH_DB_FILENAME);
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    seed_member_raw(&fb.inner, "human:bob", "member", "active");
    seed_member_raw(&fb.inner, "human:carol", "member", "active");
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let grants = [
        ("tok-founder", "human:founder", AuthScope::Owner),
        ("tok-carol", "human:carol", AuthScope::Peer),
    ];
    let (handle, _scoped, _uid) = spawn_custom_server(
        store,
        clock,
        SpawnOpts {
            auth_dir: None,
            device_auth: Some(dev.clone()),
            push: true,
            grants: &grants,
        },
    )
    .await;
    let base = handle.base_url();

    let bob_scoped = mint_member_pair(&client, &base, "tok-founder", "human:bob").await;
    let founder_dev = pair_device_token(&dev, "human:founder", DeviceScope::Owner);
    let bob_dev = pair_device_token(&dev, "human:bob", DeviceScope::Peer);
    let carol_dev = pair_device_token(&dev, "human:carol", DeviceScope::Peer);

    put_wake_push_sub(&client, &base, "tok-founder", "founder-none").await;
    put_wake_push_sub(&client, &base, &founder_dev, "founder-dev").await;
    put_wake_push_sub(&client, &base, bob_scoped["access_token"].as_str().unwrap(), "bob-none").await;
    put_wake_push_sub(&client, &base, &bob_dev, "bob-dev").await;
    // `human:carol` has no scoped tokens, exercising `pk` extraction on `TableDelete`.
    put_wake_push_sub(&client, &base, "tok-carol", "carol-none").await;
    put_wake_push_sub(&client, &base, &carol_dev, "carol-dev").await;

    let rev_bob = client
        .post(format!("{base}/api/v1/members/human:bob/revoke"))
        .bearer_auth("tok-founder")
        .send()
        .await
        .unwrap();
    assert_eq!(rev_bob.status(), StatusCode::OK);
    assert_eq!(
        push_sub_ids(&push_db_path),
        vec!["carol-dev", "carol-none", "founder-dev", "founder-none"]
    );

    fb.with_faults(|st| {
        st.after_commit = Some(Box::new(|res| {
            for ev in &mut res.events {
                if ev.target == "store_members:human:carol" {
                    ev.payload = json!({});
                }
            }
        }));
    });
    let del_carol = client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text("human:carol".into()),
                actor: "human:founder".into(),
                silent: false,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_carol.status(), StatusCode::OK);
    assert_eq!(push_sub_ids(&push_db_path), vec!["founder-dev", "founder-none"]);

    let founder_list: Value = client
        .get(format!("{base}/api/push/subscriptions"))
        .bearer_auth("tok-founder")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(founder_list["subscriptions"].as_array().unwrap().len(), 2);

    handle.shutdown().await.unwrap();
}

fn family_record<'a>(db: &'a Value, store_uid: &str, family_id: &str) -> &'a Value {
    db["families"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["store_uid"] == store_uid && f["family_id"] == family_id)
        .expect("family in db")
}

fn raw_node(id: &str, tags: &[&str], deleted: bool) -> Node {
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

async fn post_scoped_refresh(
    client: &Client,
    base: &str,
    endpoint: &str,
    refresh_token: &str,
) -> reqwest::Response {
    let body = if endpoint == "/api/auth/token" {
        json!({ "grant_type": "refresh_token", "refresh_token": refresh_token })
    } else {
        json!({ "refresh_token": refresh_token })
    };
    client
        .post(format!("{base}{endpoint}"))
        .json(&body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn scoped_refresh_enforces_node_revocation_raw_tags_and_500_safety() {
    let client = http_client();
    let endpoints = ["/api/auth/token", "/api/v1/tokens/refresh"];
    let raw_tags = [
        " DISABLED ",
        "Role:Revoked",
        "STATUS:SUSPENDED",
        " rbac:denied ",
    ];

    for mode in ["populated"] {
        let fb = FaultBackend::new();
        match mode {
            "populated" => {
                seed_member_raw(&fb.inner, "human:founder", "owner", "active");
                seed_member_raw(&fb.inner, "human:alice", "member", "active");
            }
            "empty" => {
                fb.inner.ensure_table_spec(&store_members_spec()).unwrap();
            }
            _ => {}
        }
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let auth_dir = tempfile::TempDir::new().unwrap();
        let db_path = auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let (handle, _scoped, uid) = spawn_custom_server(
            store.clone(),
            Arc::clone(&clock),
            SpawnOpts {
                auth_dir: Some(auth_dir.path()),
                device_auth: None,
                push: false,
                grants: &[("tok-founder", "human:founder", AuthScope::Owner)],
            },
        )
        .await;
        let base = handle.base_url();

        for endpoint in endpoints {
            // Node-read Err and unexpected variant return sanitized 500 without rotating or revoking
            // (including when store_members is suspended on populated stores); retry succeeds.
            let mut pair = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
            for fault_kind in ["err", "unexpected", "suspended-plus-err"] {
                if fault_kind == "suspended-plus-err" && mode != "populated" {
                    continue;
                }
                let before_bytes = std::fs::read(&db_path).unwrap();
                fb.with_faults(|st| {
                    if fault_kind == "unexpected" {
                        st.unexpected_node_reads.insert("human:alice".into());
                    } else {
                        st.fail_node_reads.insert("human:alice".into());
                    }
                    if fault_kind == "suspended-plus-err" {
                        st.member_row_patches.insert(
                            "human:alice".into(),
                            RowPatch {
                                status: Some(Some(SqlVal::Text("suspended".into()))),
                                ..Default::default()
                            },
                        );
                    }
                });
                let ctx = format!("{mode} {endpoint} {fault_kind}");
                let ref_tok = pair["refresh_token"].as_str().unwrap().to_string();
                let bad = post_scoped_refresh(&client, &base, endpoint, &ref_tok).await;
                assert_eq!(bad.status(), StatusCode::INTERNAL_SERVER_ERROR, "{ctx}");
                let text = bad.text().await.unwrap();
                assert!(!text.contains("injected node read failure"), "{ctx}: {text}");
                let err_json: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(err_json["error"], "internal server error", "{ctx}");
                assert_eq!(
                    std::fs::read(&db_path).unwrap(),
                    before_bytes,
                    "{ctx}: scoped_tokens.db changed on 500"
                );

                fb.with_faults(|st| {
                    st.fail_node_reads.clear();
                    st.unexpected_node_reads.clear();
                    st.member_row_patches.clear();
                });
                let ok = post_scoped_refresh(&client, &base, endpoint, &ref_tok).await;
                assert_eq!(ok.status(), StatusCode::OK, "{ctx}: retry failed");
                let next: Value = ok.json().await.unwrap();
                assert_ne!(next["refresh_token"], pair["refresh_token"], "{ctx}");
                pair = next;
            }

            // Deleted human tombstone carrying raw revocation tags is ignored.
            fb.with_faults(|st| {
                st.tombstones
                    .insert("human:alice".into(), raw_node("human:alice", &raw_tags, true));
            });
            let tomb_ok = post_scoped_refresh(
                &client,
                &base,
                endpoint,
                pair["refresh_token"].as_str().unwrap(),
            )
            .await;
            assert_eq!(tomb_ok.status(), StatusCode::OK, "{mode} {endpoint} tombstone");
            fb.with_faults(|st| st.tombstones.clear());

            // All 4 canonical and raw unnormalized revocation tags revoke + persist the family
            // (and its child access tokens) without minting or rotating.
            for tag in REVOCATION_TAGS.iter().chain(raw_tags.iter()) {
                let p = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
                let fam_id = p["family_id"].as_str().unwrap().to_string();
                let tok_id = p["token_id"].as_str().unwrap().to_string();
                let acc_tok = p["access_token"].as_str().unwrap().to_string();
                let ref_tok = p["refresh_token"].as_str().unwrap().to_string();
                let child_id = if *tag == " DISABLED " {
                    let ch = client
                        .post(format!("{base}/api/v1/tokens/child"))
                        .bearer_auth(&acc_tok)
                        .json(&json!({ "agent_principal": "agent:alice--w1" }))
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(ch.status(), StatusCode::OK, "{mode} {endpoint} mint child");
                    let ch_json: Value = ch.json().await.unwrap();
                    Some(ch_json["token_id"].as_str().unwrap().to_string())
                } else {
                    None
                };

                let db_before = read_json_file(&db_path);
                let fam_before = family_record(&db_before, &uid, &fam_id).clone();
                let toks_before = db_before["access_tokens"].as_array().unwrap().len();

                fb.with_faults(|st| {
                    st.tombstones
                        .insert("human:alice".into(), raw_node("human:alice", &["actor", tag], false));
                });
                let ctx = format!("{mode} {endpoint} tag={tag:?}");
                if *tag == " DISABLED " {
                    let st_resp = client
                        .get(format!("{base}/api/auth/status"))
                        .bearer_auth(&acc_tok)
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(st_resp.status(), StatusCode::FORBIDDEN, "{ctx}: auth/status");
                }
                let resp = post_scoped_refresh(&client, &base, endpoint, &ref_tok).await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                let body: Value = resp.json().await.unwrap();
                assert_eq!(body["error"], "member_revoked", "{ctx}");

                let db_after = read_json_file(&db_path);
                let fam_after = family_record(&db_after, &uid, &fam_id);
                assert_eq!(fam_after["refresh_token_hash"], fam_before["refresh_token_hash"], "{ctx}");
                assert_eq!(
                    fam_after["retired_refresh_hashes"],
                    fam_before["retired_refresh_hashes"],
                    "{ctx}"
                );
                assert!(fam_after["revoked_at_ms"].is_number(), "{ctx}");
                assert_eq!(fam_after["revoke_reason"], "member_revoked", "{ctx}");
                assert_eq!(db_after["access_tokens"].as_array().unwrap().len(), toks_before, "{ctx}");
                assert!(token_revoked_in_db(&db_after, &uid, &tok_id), "{ctx}");
                if let Some(ref cid) = child_id {
                    assert!(token_revoked_in_db(&db_after, &uid, cid), "{ctx}: child");
                }

                fb.with_faults(|st| st.tombstones.clear());
                let replay = post_scoped_refresh(&client, &base, endpoint, &ref_tok).await;
                assert_eq!(replay.status(), StatusCode::FORBIDDEN, "{ctx}: stays revoked");
                let replay_body: Value = replay.json().await.unwrap();
                assert_eq!(replay_body["error"], "member_revoked", "{ctx}: stays revoked");
            }
        }

        // Disabling only a child agent node does not revoke the human member's own refresh family;
        // also verify a revoked family stays revoked across server reload.
        if mode == "populated" {
            let p = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
            let ch: Value = client
                .post(format!("{base}/api/v1/tokens/child"))
                .bearer_auth(p["access_token"].as_str().unwrap())
                .json(&json!({ "agent_principal": "agent:alice--w1" }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            fb.with_faults(|st| {
                st.tombstones.insert(
                    "agent:alice--w1".into(),
                    raw_node("agent:alice--w1", &["Role:Revoked"], false),
                );
            });
            let ch_status = client
                .get(format!("{base}/api/auth/status"))
                .bearer_auth(ch["access_token"].as_str().unwrap())
                .send()
                .await
                .unwrap();
            assert_eq!(ch_status.status(), StatusCode::FORBIDDEN);
            let p2_resp = post_scoped_refresh(
                &client,
                &base,
                "/api/v1/tokens/refresh",
                p["refresh_token"].as_str().unwrap(),
            )
            .await;
            assert_eq!(p2_resp.status(), StatusCode::OK);
            let p2: Value = p2_resp.json().await.unwrap();
            let p2_ref = p2["refresh_token"].as_str().unwrap().to_string();

            fb.with_faults(|st| {
                st.tombstones.clear();
                st.tombstones
                    .insert("human:alice".into(), raw_node("human:alice", &["STATUS:SUSPENDED"], false));
            });
            let rev = post_scoped_refresh(&client, &base, "/api/auth/token", &p2_ref).await;
            assert_eq!(rev.status(), StatusCode::FORBIDDEN);
            fb.with_faults(|st| st.tombstones.clear());
            handle.shutdown().await.unwrap();

            let (reloaded, _scoped2, _uid2) = spawn_custom_server(
                store,
                clock,
                SpawnOpts {
                    auth_dir: Some(auth_dir.path()),
                    device_auth: None,
                    push: false,
                    grants: &[("tok-founder", "human:founder", AuthScope::Owner)],
                },
            )
            .await;
            let after_reload =
                post_scoped_refresh(&client, &reloaded.base_url(), "/api/v1/tokens/refresh", &p2_ref)
                    .await;
            assert_eq!(after_reload.status(), StatusCode::FORBIDDEN);
            let body: Value = after_reload.json().await.unwrap();
            assert_eq!(body["error"], "member_revoked");
            reloaded.shutdown().await.unwrap();
        } else {
            handle.shutdown().await.unwrap();
        }
    }

    // SingleUser parity (server_multi_user = false, no store:meta, no store_members):
    // unrevoked scoped member refresh succeeds on both endpoints; revoked node fails 403.
    let su_fb = FaultBackend::new();
    let su_store = Store::from_backend(Arc::clone(&su_fb) as Arc<dyn StoreBackend>);
    let su_auth = DigestTokenAuthBackend::new("inst_m32d_su");
    su_auth
        .insert(
            "tok-owner",
            TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
        )
        .unwrap();
    let su_server = StoreHttpServer::from_store(su_store)
        .server_auth(StoreServerAuth::with_secret([0x43u8; 32], None))
        .auth_backend(Arc::new(su_auth))
        .build()
        .unwrap();
    let su_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let su_handle = su_server.spawn(su_listener).unwrap();
    let su_base = su_handle.base_url();
    seed_member_raw(&su_fb.inner, "human:owner", "owner", "active");
    seed_member_raw(&su_fb.inner, "human:alice", "member", "active");
    let mut su_pair = mint_member_pair(&client, &su_base, "tok-owner", "human:alice").await;
    for endpoint in endpoints {
        let ok = post_scoped_refresh(
            &client,
            &su_base,
            endpoint,
            su_pair["refresh_token"].as_str().unwrap(),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK, "SingleUser unrevoked {endpoint}");
        su_pair = ok.json().await.unwrap();
    }
    for endpoint in endpoints {
        let p = mint_member_pair(&client, &su_base, "tok-owner", "human:alice").await;
        su_fb.with_faults(|st| {
            st.tombstones
                .insert("human:alice".into(), raw_node("human:alice", &[" rbac:denied "], false));
        });
        let rev =
            post_scoped_refresh(&client, &su_base, endpoint, p["refresh_token"].as_str().unwrap())
                .await;
        assert_eq!(rev.status(), StatusCode::FORBIDDEN, "SingleUser revoked {endpoint}");
        let body: Value = rev.json().await.unwrap();
        assert_eq!(body["error"], "member_revoked", "SingleUser revoked {endpoint}");
        su_fb.with_faults(|st| st.tombstones.clear());
    }
    su_handle.shutdown().await.unwrap();
}

const RAW_REVOCATION_TAGS: [&str; 4] = [
    " DISABLED ",
    "Role:Revoked",
    " Status:Suspended\t",
    " rbac:denied ",
];

fn directive_record<'a>(db: &'a Value, store_uid: &str, directive_id: &str) -> &'a Value {
    db["directive_tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["store_uid"] == store_uid && d["directive_id"] == directive_id)
        .expect("directive token in db")
}

async fn mint_directive_req(
    client: &Client,
    base: &str,
    owner_tok: &str,
    body: Value,
) -> reqwest::Response {
    client
        .post(format!("{base}/api/v1/tokens/directives"))
        .bearer_auth(owner_tok)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn mint_directive_ok(
    client: &Client,
    base: &str,
    owner_tok: &str,
    agent_principal: &str,
) -> (String, String) {
    let resp = mint_directive_req(
        client,
        base,
        owner_tok,
        json!({ "agent_principal": agent_principal, "ttl_secs": 120 }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "mint directive for {agent_principal}");
    let body: Value = resp.json().await.unwrap();
    (
        body["directive_id"].as_str().unwrap().to_string(),
        body["directive_token"].as_str().unwrap().to_string(),
    )
}

async fn post_directive_commit(
    client: &Client,
    base: &str,
    bearer: &str,
    agent: &str,
    dtok: &str,
    note_id: &str,
) -> reqwest::Response {
    client
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(bearer)
        .header(DIRECTIVE_TOKEN_HEADER, dtok)
        .json(&json!({
            "preconditions": [],
            "ops": [
                CommitOp::PutNode {
                    id: Some(note_id.into()),
                    tags: vec!["note".into()],
                    owner: agent.into(),
                    body: json!({}),
                },
                CommitOp::EmitEvent {
                    kind: "note.posted".into(),
                    actor: agent.into(),
                    target: note_id.into(),
                    payload: json!({}),
                },
            ]
        }))
        .send()
        .await
        .unwrap()
}

async fn assert_sanitized_500(resp: reqwest::Response, ctx: &str) {
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "{ctx}");
    let text = resp.text().await.unwrap();
    assert!(!text.contains("injected node read failure"), "{ctx}: {text}");
    let err_json: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(err_json["error"], "internal server error", "{ctx}");
}

fn member_put_op_as(
    principal: &str,
    role: &str,
    status: &str,
    now: i64,
    actor: &str,
) -> CommitOp {
    let mut op = member_put_op(principal, role, status, now);
    if let CommitOp::TablePut { actor: ref mut a, .. } = op {
        *a = actor.to_string();
    }
    op
}

fn delete_member_raw(backend: &dyn StoreBackend, principal: &str) {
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
        .expect("delete member");
}

#[tokio::test]
async fn m3_2e_ec1_directive_consume_revocation_flip_controller_and_500() {
    let client = http_client();
    let mut note_idx = 0usize;
    let mut next_note = || {
        note_idx += 1;
        format!("note:m32e-ec1-{note_idx}")
    };

    for mode in ["populated", "meta_only", "server_mu_empty", "single_user"] {
        let fb = FaultBackend::new();
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let (server_mu, owner_principal) = match mode {
            "populated" => {
                seed_member_raw(&fb.inner, "human:founder", "owner", "active");
                seed_member_raw(&fb.inner, "human:bob", "member", "active");
                (true, "human:founder")
            }
            "meta_only" => {
                (false, "human:founder")
            }
            "server_mu_empty" => {
                fb.inner.ensure_table_spec(&store_members_spec()).unwrap();
                (true, "human:founder")
            }
            "single_user" => {
                seed_member_raw(&fb.inner, "human:owner", "owner", "active");
                seed_member_raw(&fb.inner, "human:alice", "member", "active");
                seed_member_raw(&fb.inner, "human:bob", "member", "active");
                (false, "human:owner")
            }
            _ => unreachable!(),
        };
        let auth_dir = tempfile::TempDir::new().unwrap();
        let db_path = auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let (handle, _scoped, uid) = spawn_custom_server_with_mu(
            store.clone(),
            clock,
            server_mu,
            SpawnOpts {
                auth_dir: Some(auth_dir.path()),
                device_auth: None,
                push: false,
                grants: &[
                    ("tok-owner", owner_principal, AuthScope::Owner),
                    ("tok-team", "agent:team", AuthScope::Peer),
                    ("tok-bob-bot", "agent:bob--bot", AuthScope::Peer),
                ],
            },
        )
        .await;
        let base = handle.base_url();

        for (agent_tok, agent) in [("tok-team", "agent:team"), ("tok-bob-bot", "agent:bob--bot")] {
            let (did, dtok) = mint_directive_ok(&client, &base, "tok-owner", agent).await;
            let mut seq_before = store.sync_meta().unwrap().head_seq;
            let assert_unconsumed = |expected_seq: u64, ctx: &str| {
                assert_eq!(store.sync_meta().unwrap().head_seq, expected_seq, "{ctx}: committed");
                let db = read_json_file(&db_path);
                assert!(
                    directive_record(&db, &uid, &did)["consumed_at_ms"].is_null(),
                    "{ctx}: directive token consumed prematurely"
                );
            };

            // (a) All 4 canonical and padded/mixed-case revocation tags on initiating owner node.
            for tag in REVOCATION_TAGS.iter().chain(RAW_REVOCATION_TAGS.iter()) {
                fb.with_faults(|st| {
                    st.tombstones.clear();
                    st.tombstones.insert(
                        owner_principal.into(),
                        raw_node(owner_principal, &["actor", tag], false),
                    );
                });
                let ctx = format!("{mode} {agent} init tag={tag:?}");
                let resp =
                    post_directive_commit(&client, &base, agent_tok, agent, &dtok, &next_note())
                        .await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                assert_unconsumed(seq_before, &ctx);
            }

            // (b) Revoked agent node and deleted agent tombstone both fail 403 without consuming.
            for (label, tags, deleted) in [
                ("agent-revoked", &[" DISABLED "][..], false),
                ("agent-tombstone", &[][..], true),
            ] {
                fb.with_faults(|st| {
                    st.tombstones.clear();
                    st.tombstones
                        .insert(agent.into(), raw_node(agent, tags, deleted));
                });
                let ctx = format!("{mode} {agent} {label}");
                let resp =
                    post_directive_commit(&client, &base, agent_tok, agent, &dtok, &next_note())
                        .await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                assert_unconsumed(seq_before, &ctx);
            }

            // (d) Owned-agent controller node revocation, demotion, suspension, revocation, removal.
            if agent == "agent:bob--bot" {
                fb.with_faults(|st| {
                    st.tombstones.clear();
                    st.tombstones.insert(
                        "human:bob".into(),
                        raw_node("human:bob", &[" RbAc:DeNiEd "], false),
                    );
                });
                let ctx = format!("{mode} {agent} ctrl-node-revoked");
                let resp =
                    post_directive_commit(&client, &base, agent_tok, agent, &dtok, &next_note())
                        .await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                assert_unconsumed(seq_before, &ctx);
                fb.with_faults(|st| st.tombstones.clear());

                if mode == "populated" {
                    for (label, role, status) in [
                        ("guest", "guest", "active"),
                        ("suspended", "member", "suspended"),
                        ("revoked", "member", "revoked"),
                    ] {
                        fb.with_faults(|st| {
                            st.member_row_patches.insert(
                                "human:bob".into(),
                                RowPatch {
                                    role: Some(Some(SqlVal::Text(role.into()))),
                                    status: Some(Some(SqlVal::Text(status.into()))),
                                    ..Default::default()
                                },
                            );
                        });
                        let ctx = format!("{mode} {agent} ctrl-{label}");
                        let resp = post_directive_commit(
                            &client,
                            &base,
                            agent_tok,
                            agent,
                            &dtok,
                            &next_note(),
                        )
                        .await;
                        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                        assert_unconsumed(seq_before, &ctx);
                    }
                    fb.with_faults(|st| st.member_row_patches.clear());

                    delete_member_raw(&fb.inner, "human:bob");
                    seq_before = store.sync_meta().unwrap().head_seq;
                    let ctx = format!("{mode} {agent} ctrl-removed");
                    let resp = post_directive_commit(
                        &client,
                        &base,
                        agent_tok,
                        agent,
                        &dtok,
                        &next_note(),
                    )
                    .await;
                    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
                    assert_unconsumed(seq_before, &ctx);

                    seed_member_raw(&fb.inner, "human:bob", "member", "active");
                    seq_before = store.sync_meta().unwrap().head_seq;
                }
            }

            // Transient backend read errors return sanitized 500 without consuming.
            for (target, unexpected) in [
                (owner_principal, false),
                (owner_principal, true),
                (agent, false),
            ] {
                fb.with_faults(|st| {
                    st.tombstones.clear();
                    st.fail_node_reads.clear();
                    st.unexpected_node_reads.clear();
                    if unexpected {
                        st.unexpected_node_reads.insert(target.into());
                    } else {
                        st.fail_node_reads.insert(target.into());
                    }
                });
                let ctx = format!("{mode} {agent} fault={target} unexpected={unexpected}");
                let resp =
                    post_directive_commit(&client, &base, agent_tok, agent, &dtok, &next_note())
                        .await;
                assert_sanitized_500(resp, &ctx).await;
                assert_unconsumed(seq_before, &ctx);
            }

            // Deleted human tombstones are treated as absent; retry succeeds at Directive.
            fb.with_faults(|st| {
                st.fail_node_reads.clear();
                st.unexpected_node_reads.clear();
                st.tombstones.clear();
                st.tombstones.insert(
                    owner_principal.into(),
                    raw_node(owner_principal, &RAW_REVOCATION_TAGS, true),
                );
                if agent == "agent:bob--bot" {
                    st.tombstones.insert(
                        "human:bob".into(),
                        raw_node("human:bob", &RAW_REVOCATION_TAGS, true),
                    );
                }
            });
            let ok = post_directive_commit(&client, &base, agent_tok, agent, &dtok, &next_note())
                .await;
            assert_eq!(ok.status(), StatusCode::OK, "{mode} {agent} retry");
            assert_eq!(
                ok.headers()
                    .get(EFFECTIVE_PROVENANCE_HEADER)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "directive",
                "{mode} {agent} header"
            );
            let ok_body: Value = ok.json().await.unwrap();
            assert_eq!(
                ok_body["events"][1]["payload"]["provenance"].as_str(),
                Some("directive"),
                "{mode} {agent} event provenance"
            );
            let db = read_json_file(&db_path);
            assert!(directive_record(&db, &uid, &did)["consumed_at_ms"].is_number());
            fb.with_faults(|st| st.tombstones.clear());
        }

        // EC3: empty-roster MultiUser does not require a `role:owner` tag on `node:<owner>`.
        if matches!(mode, "meta_only" | "server_mu_empty") {
            fb.with_faults(|st| {
                st.tombstones.insert(
                    owner_principal.into(),
                    raw_node(owner_principal, &["actor"], false),
                );
            });
            let (_did, dtok) = mint_directive_ok(&client, &base, "tok-owner", "agent:team").await;
            let ok = post_directive_commit(
                &client,
                &base,
                "tok-team",
                "agent:team",
                &dtok,
                &next_note(),
            )
            .await;
            assert_eq!(ok.status(), StatusCode::OK, "{mode} owner without role:owner tag");
            let pair = mint_member_pair(&client, &base, "tok-owner", "human:alice").await;
            assert_eq!(pair["principal"], "human:alice");
            fb.with_faults(|st| st.tombstones.clear());
        }

        // EC3: SingleUser `human:owner` can still mint member pairs on empty `store_members`.
        if mode == "single_user" {
            let pair = mint_member_pair(&client, &base, "tok-owner", "human:alice").await;
            assert_eq!(pair["principal"], "human:alice");
        }

        handle.shutdown().await.unwrap();
    }

    // (c) `human:owner` directive token minted in SingleUser fails 403 after any MultiUser flip.
    for flip in [
        "seed_members_other",
        "seed_members_raw_owner",
    ] {
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:owner", "owner", "active");
        seed_member_raw(&fb.inner, "human:bob", "member", "active");
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let auth_dir = tempfile::TempDir::new().unwrap();
        let db_path = auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let grants = [
            ("tok-owner", "human:owner", AuthScope::Owner),
            ("tok-team", "agent:team", AuthScope::Peer),
            ("tok-bob-bot", "agent:bob--bot", AuthScope::Peer),
        ];
        let (mut handle, _scoped, uid) = spawn_custom_server_with_mu(
            store.clone(),
            Arc::clone(&clock),
            false,
            SpawnOpts {
                auth_dir: Some(auth_dir.path()),
                device_auth: None,
                push: false,
                grants: &grants,
            },
        )
        .await;
        let (did_team, dtok_team) =
            mint_directive_ok(&client, &handle.base_url(), "tok-owner", "agent:team").await;
        let (did_bob, dtok_bob) =
            mint_directive_ok(&client, &handle.base_url(), "tok-owner", "agent:bob--bot").await;

        match flip {
            "set_multi_user" => {
            }
            "seed_members_other" => {
                delete_member_raw(&fb.inner, "human:owner");
                seed_member_raw(&fb.inner, "human:founder", "owner", "active");
                seed_member_raw(&fb.inner, "human:bob", "member", "active");
            }
            "seed_members_raw_owner" => {
                delete_member_raw(&fb.inner, "human:owner");
                seed_member_raw(&fb.inner, "human:OWNER", "owner", "active");
                seed_member_raw(&fb.inner, "human:bob", "member", "active");
            }
            "server_multi_user" => {
                handle.shutdown().await.unwrap();
                let (reloaded, _scoped2, uid2) = spawn_custom_server_with_mu(
                    store.clone(),
                    Arc::clone(&clock),
                    true,
                    SpawnOpts {
                        auth_dir: Some(auth_dir.path()),
                        device_auth: None,
                        push: false,
                        grants: &grants,
                    },
                )
                .await;
                assert_eq!(uid2, uid);
                handle = reloaded;
            }
            _ => unreachable!(),
        }

        let base = handle.base_url();
        let seq_before = store.sync_meta().unwrap().head_seq;
        for (agent_tok, agent, did, dtok) in [
            ("tok-team", "agent:team", &did_team, &dtok_team),
            ("tok-bob-bot", "agent:bob--bot", &did_bob, &dtok_bob),
        ] {
            let ctx = format!("flip={flip} {agent}");
            let resp =
                post_directive_commit(&client, &base, agent_tok, agent, dtok, &next_note()).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
            let body: Value = resp.json().await.unwrap();
            assert_eq!(
                body["error"], "principal is not permitted",
                "{ctx}"
            );
            assert_eq!(store.sync_meta().unwrap().head_seq, seq_before, "{ctx}: committed");
            let db = read_json_file(&db_path);
            assert!(
                directive_record(&db, &uid, did)["consumed_at_ms"].is_null(),
                "{ctx}: consumed prematurely"
            );
        }
        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn m3_2e_ec2_mint_endpoints_enforce_node_revocation_and_event_seq() {
    let client = http_client();

    // Populated MultiUser store: emit legacy `human:owner` events before enabling `store:meta`.
    let fb = FaultBackend::new();
    let emit_as = |actor: &str| -> u64 {
        fb.inner
            .commit(
                &[],
                &[CommitOp::EmitEvent {
                    kind: "wake.trigger".into(),
                    actor: actor.into(),
                    target: "note:trigger".into(),
                    payload: json!({}),
                }],
            )
            .expect("emit trigger event")
            .events[0]
            .seq
    };
    let seq_coowner = emit_as("human:coowner");
    let seq_owner = emit_as("human:owner");
    let seq_owner_upper = emit_as("human:OWNER");
    let seq_bot = emit_as("agent:bot");
    let seq_store = emit_as("store");

    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    seed_member_raw(&fb.inner, "human:coowner", "owner", "active");
    seed_member_raw(&fb.inner, "human:alice", "member", "active");
    seed_member_raw(&fb.inner, "human:bob", "member", "active");
    seed_member_raw(&fb.inner, "human:OWNER", "owner", "active");
    seed_member_raw(&fb.inner, "agent:bot", "owner", "active");
    seed_member_raw(&fb.inner, "store", "owner", "active");

    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let auth_dir = tempfile::TempDir::new().unwrap();
    let db_path = auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
    let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
    let (handle, _scoped, _uid) = spawn_custom_server(
        store,
        clock,
        SpawnOpts {
            auth_dir: Some(auth_dir.path()),
            device_auth: None,
            push: false,
            grants: &[
                ("tok-founder", "human:founder", AuthScope::Owner),
                ("tok-alice", "human:alice", AuthScope::Peer),
            ],
        },
    )
    .await;
    let base = handle.base_url();
    let initial_bytes = std::fs::read(&db_path).unwrap();

    // `POST /api/v1/tokens/directives`: target agent, controller, and `agent:owner--bot`.
    for agent in ["agent:team", "agent:bob--bot"] {
        for tag in RAW_REVOCATION_TAGS {
            fb.with_faults(|st| {
                st.tombstones.clear();
                st.tombstones
                    .insert(agent.into(), raw_node(agent, &[tag], false));
            });
            let resp =
                mint_directive_req(&client, &base, "tok-founder", json!({ "agent_principal": agent }))
                    .await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "dir {agent} {tag:?}");
            assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
        }
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.tombstones
                .insert(agent.into(), raw_node(agent, &[], true));
        });
        let resp =
            mint_directive_req(&client, &base, "tok-founder", json!({ "agent_principal": agent }))
                .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "dir {agent} tombstone");
        assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
    }
    fb.with_faults(|st| {
        st.tombstones.clear();
        st.tombstones.insert(
            "human:bob".into(),
            raw_node("human:bob", &[" Status:Suspended "], false),
        );
    });
    let ctrl_rev = mint_directive_req(
        &client,
        &base,
        "tok-founder",
        json!({ "agent_principal": "agent:bob--bot" }),
    )
    .await;
    assert_eq!(ctrl_rev.status(), StatusCode::FORBIDDEN, "dir revoked controller");
    assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
    fb.with_faults(|st| st.tombstones.clear());

    let owner_ns = mint_directive_req(
        &client,
        &base,
        "tok-founder",
        json!({ "agent_principal": "agent:owner--bot" }),
    )
    .await;
    assert_eq!(owner_ns.status(), StatusCode::FORBIDDEN, "dir agent:owner--bot");
    assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);

    for (agent, fault_id, unexpected) in [
        ("agent:team", "agent:team", false),
        ("agent:team", "agent:team", true),
        ("agent:bob--bot", "human:bob", false),
        ("agent:bob--bot", "human:bob", true),
    ] {
        fb.with_faults(|st| {
            st.fail_node_reads.clear();
            st.unexpected_node_reads.clear();
            if unexpected {
                st.unexpected_node_reads.insert(fault_id.into());
            } else {
                st.fail_node_reads.insert(fault_id.into());
            }
        });
        let resp =
            mint_directive_req(&client, &base, "tok-founder", json!({ "agent_principal": agent }))
                .await;
        assert_sanitized_500(resp, &format!("dir fault {fault_id} {unexpected}")).await;
        assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
    }
    fb.with_faults(|st| {
        st.fail_node_reads.clear();
        st.unexpected_node_reads.clear();
    });

    // `event_seq` with populated `store_members`.
    for tag in RAW_REVOCATION_TAGS {
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.tombstones
                .insert("human:coowner".into(), raw_node("human:coowner", &[tag], false));
        });
        let resp = mint_directive_req(
            &client,
            &base,
            "tok-founder",
            json!({ "agent_principal": "agent:team", "event_seq": seq_coowner }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "event_seq revoked {tag:?}");
        assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
    }
    for unexpected in [false, true] {
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.fail_node_reads.clear();
            st.unexpected_node_reads.clear();
            if unexpected {
                st.unexpected_node_reads.insert("human:coowner".into());
            } else {
                st.fail_node_reads.insert("human:coowner".into());
            }
        });
        let resp = mint_directive_req(
            &client,
            &base,
            "tok-founder",
            json!({ "agent_principal": "agent:team", "event_seq": seq_coowner }),
        )
        .await;
        assert_sanitized_500(resp, &format!("event_seq fault unexpected={unexpected}")).await;
        assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
    }
    fb.with_faults(|st| {
        st.fail_node_reads.clear();
        st.unexpected_node_reads.clear();
    });
    for (label, seq) in [
        ("human:owner", seq_owner),
        ("human:OWNER", seq_owner_upper),
        ("agent:bot", seq_bot),
        ("store", seq_store),
    ] {
        let resp = mint_directive_req(
            &client,
            &base,
            "tok-founder",
            json!({ "agent_principal": "agent:team", "event_seq": seq }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "event_seq actor={label}");
        assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);
    }
    let missing_ev = mint_directive_req(
        &client,
        &base,
        "tok-founder",
        json!({ "agent_principal": "agent:team", "event_seq": 999_999 }),
    )
    .await;
    assert_eq!(missing_ev.status(), StatusCode::NOT_FOUND);
    assert_eq!(std::fs::read(&db_path).unwrap(), initial_bytes);

    fb.with_faults(|st| {
        st.tombstones.insert(
            "human:coowner".into(),
            raw_node("human:coowner", &RAW_REVOCATION_TAGS, true),
        );
    });
    let ev_ok = mint_directive_req(
        &client,
        &base,
        "tok-founder",
        json!({ "agent_principal": "agent:team", "event_seq": seq_coowner }),
    )
    .await;
    assert_eq!(ev_ok.status(), StatusCode::OK, "event_seq deleted human tombstone");
    fb.with_faults(|st| st.tombstones.clear());

    // `POST /api/v1/tokens/child` and `POST /api/v1/tokens` (agent target).
    let child_endpoints = [
        ("/api/v1/tokens/child", json!({ "agent_principal": "agent:alice--w1" })),
        ("/api/v1/tokens", json!({ "principal": "agent:alice--w1", "mode": "rw" })),
    ];
    let before_child = std::fs::read(&db_path).unwrap();
    for (path, payload) in &child_endpoints {
        for tag in RAW_REVOCATION_TAGS {
            fb.with_faults(|st| {
                st.tombstones.clear();
                st.tombstones.insert(
                    "agent:alice--w1".into(),
                    raw_node("agent:alice--w1", &[tag], false),
                );
            });
            let resp = client
                .post(format!("{base}{path}"))
                .bearer_auth("tok-alice")
                .json(payload)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "child {path} {tag:?}");
            assert_eq!(std::fs::read(&db_path).unwrap(), before_child);
        }
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.tombstones
                .insert("agent:alice--w1".into(), raw_node("agent:alice--w1", &[], true));
        });
        let resp = client
            .post(format!("{base}{path}"))
            .bearer_auth("tok-alice")
            .json(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "child {path} tombstone");
        assert_eq!(std::fs::read(&db_path).unwrap(), before_child);

        for unexpected in [false, true] {
            fb.with_faults(|st| {
                st.tombstones.clear();
                st.fail_node_reads.clear();
                st.unexpected_node_reads.clear();
                if unexpected {
                    st.unexpected_node_reads.insert("agent:alice--w1".into());
                } else {
                    st.fail_node_reads.insert("agent:alice--w1".into());
                }
            });
            let resp = client
                .post(format!("{base}{path}"))
                .bearer_auth("tok-alice")
                .json(payload)
                .send()
                .await
                .unwrap();
            assert_sanitized_500(resp, &format!("child {path} fault {unexpected}")).await;
            assert_eq!(std::fs::read(&db_path).unwrap(), before_child);
        }
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.fail_node_reads.clear();
            st.unexpected_node_reads.clear();
        });
    }
    for (path, payload) in &child_endpoints {
        let ok = client
            .post(format!("{base}{path}"))
            .bearer_auth("tok-alice")
            .json(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK, "child {path} unrevoked");
    }

    // `POST /api/v1/tokens` (human target).
    let before_member = std::fs::read(&db_path).unwrap();
    for tag in REVOCATION_TAGS.iter().chain(RAW_REVOCATION_TAGS.iter()) {
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.tombstones
                .insert("human:bob".into(), raw_node("human:bob", &["actor", tag], false));
        });
        let resp = client
            .post(format!("{base}/api/v1/tokens"))
            .bearer_auth("tok-founder")
            .json(&json!({ "principal": "human:bob", "mode": "rw" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "member mint {tag:?}");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"], "member_revoked", "member mint {tag:?}");
        assert_eq!(std::fs::read(&db_path).unwrap(), before_member);
    }
    for unexpected in [false, true] {
        fb.with_faults(|st| {
            st.tombstones.clear();
            st.fail_node_reads.clear();
            st.unexpected_node_reads.clear();
            if unexpected {
                st.unexpected_node_reads.insert("human:bob".into());
            } else {
                st.fail_node_reads.insert("human:bob".into());
            }
        });
        let resp = client
            .post(format!("{base}/api/v1/tokens"))
            .bearer_auth("tok-founder")
            .json(&json!({ "principal": "human:bob", "mode": "rw" }))
            .send()
            .await
            .unwrap();
        assert_sanitized_500(resp, &format!("member mint fault {unexpected}")).await;
        assert_eq!(std::fs::read(&db_path).unwrap(), before_member);
    }
    fb.with_faults(|st| {
        st.fail_node_reads.clear();
        st.unexpected_node_reads.clear();
    });
    let missing_member = client
        .post(format!("{base}/api/v1/tokens"))
        .bearer_auth("tok-founder")
        .json(&json!({ "principal": "human:nobody", "mode": "rw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_member.status(), StatusCode::NOT_FOUND);
    assert_eq!(std::fs::read(&db_path).unwrap(), before_member);

    fb.with_faults(|st| {
        st.tombstones.insert(
            "human:bob".into(),
            raw_node("human:bob", &RAW_REVOCATION_TAGS, true),
        );
    });
    let bob_pair = mint_member_pair(&client, &base, "tok-founder", "human:bob").await;
    assert_eq!(bob_pair["principal"], "human:bob");
    handle.shutdown().await.unwrap();

    // SingleUser: revoked parent/issuer/target fail 403 (500 on read error) with 0 persisted rows.
    let su_fb = FaultBackend::new();
    let su_store = Store::from_backend(Arc::clone(&su_fb) as Arc<dyn StoreBackend>);
    let su_dir = tempfile::TempDir::new().unwrap();
    let su_db_path = su_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
    let (su_handle, _su_scoped, _su_uid) = spawn_custom_server_with_mu(
        su_store,
        Arc::new(AtomicI64::new(epoch_now_ms())),
        false,
        SpawnOpts {
            auth_dir: Some(su_dir.path()),
            device_auth: None,
            push: false,
            grants: &[
                ("tok-owner", "human:owner", AuthScope::Owner),
                ("tok-alice", "human:alice", AuthScope::Peer),
            ],
        },
    )
    .await;
    let su_base = su_handle.base_url();
    let su_before = std::fs::read(&su_db_path).unwrap();

    for (path, payload) in &child_endpoints {
        su_fb.with_faults(|st| {
            st.tombstones.clear();
            st.fail_node_reads.clear();
            st.tombstones
                .insert("human:alice".into(), raw_node("human:alice", &["disabled"], false));
        });
        let resp = client
            .post(format!("{su_base}{path}"))
            .bearer_auth("tok-alice")
            .json(payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "SingleUser revoked parent {path}");
        assert_eq!(std::fs::read(&su_db_path).unwrap(), su_before);

        su_fb.with_faults(|st| {
            st.tombstones.clear();
            st.fail_node_reads.insert("human:alice".into());
        });
        let resp = client
            .post(format!("{su_base}{path}"))
            .bearer_auth("tok-alice")
            .json(payload)
            .send()
            .await
            .unwrap();
        assert_sanitized_500(resp, &format!("SingleUser parent fault {path}")).await;
        assert_eq!(std::fs::read(&su_db_path).unwrap(), su_before);
    }

    su_fb.with_faults(|st| {
        st.fail_node_reads.clear();
        st.tombstones
            .insert("human:owner".into(), raw_node("human:owner", &["role:revoked"], false));
    });
    let su_dir_rev = mint_directive_req(
        &client,
        &su_base,
        "tok-owner",
        json!({ "agent_principal": "agent:team" }),
    )
    .await;
    assert_eq!(su_dir_rev.status(), StatusCode::FORBIDDEN, "SingleUser revoked issuer");
    assert_eq!(std::fs::read(&su_db_path).unwrap(), su_before);

    seed_member_raw(&su_fb.inner, "human:owner", "owner", "active");
    seed_member_raw(&su_fb.inner, "human:alice", "owner", "active");
    seed_member_raw(&su_fb.inner, "human:carol", "member", "active");
    su_fb.with_faults(|st| {
        st.tombstones.clear();
        st.fail_node_reads.insert("human:owner".into());
    });
    let su_dir_err = mint_directive_req(
        &client,
        &su_base,
        "tok-owner",
        json!({ "agent_principal": "agent:team" }),
    )
    .await;
    assert_sanitized_500(su_dir_err, "SingleUser issuer fault").await;
    assert_eq!(std::fs::read(&su_db_path).unwrap(), su_before);

    su_fb.with_faults(|st| {
        st.fail_node_reads.clear();
        st.tombstones
            .insert("human:carol".into(), raw_node("human:carol", &[" rbac:denied "], false));
    });
    let su_mem_rev = client
        .post(format!("{su_base}/api/v1/tokens"))
        .bearer_auth("tok-owner")
        .json(&json!({ "principal": "human:carol", "mode": "rw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(su_mem_rev.status(), StatusCode::FORBIDDEN);
    assert_eq!(su_mem_rev.json::<Value>().await.unwrap()["error"], "member_revoked");
    assert_eq!(std::fs::read(&su_db_path).unwrap(), su_before);

    su_fb.with_faults(|st| {
        st.tombstones.clear();
        st.fail_node_reads.insert("human:carol".into());
    });
    let su_mem_err = client
        .post(format!("{su_base}/api/v1/tokens"))
        .bearer_auth("tok-owner")
        .json(&json!({ "principal": "human:carol", "mode": "rw" }))
        .send()
        .await
        .unwrap();
    assert_sanitized_500(su_mem_err, "SingleUser member target fault").await;
    assert_eq!(std::fs::read(&su_db_path).unwrap(), su_before);

    su_fb.with_faults(|st| st.fail_node_reads.clear());
    let carol_pair = mint_member_pair(&client, &su_base, "tok-owner", "human:carol").await;
    assert_eq!(carol_pair["principal"], "human:carol");
    let su_child_ok = client
        .post(format!("{su_base}/api/v1/tokens/child"))
        .bearer_auth("tok-alice")
        .json(&json!({ "agent_principal": "agent:alice--w1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(su_child_ok.status(), StatusCode::OK);
    su_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn m3_2e_ec4_sync_revoked_members_scans_directive_tokens_without_rebump() {
    let client = http_client();
    let tmp = tempfile::tempdir().unwrap();
    let (auth_dir, _) = ensure_auth_dir_and_instance_id(&tmp.path().join("auth"), &[]).unwrap();
    let db_path = auth_dir.join(SCOPED_TOKENS_DB_FILENAME);
    let now = epoch_now_ms();
    let clock = Arc::new(AtomicI64::new(now));

    let fb1 = FaultBackend::new();
    let fb2 = FaultBackend::new();
    let s1 = Store::from_backend(Arc::clone(&fb1) as Arc<dyn StoreBackend>);
    let s2 = Store::from_backend(Arc::clone(&fb2) as Arc<dyn StoreBackend>);
    let grants = [
        ("tok-owner", "human:owner", AuthScope::Owner),
        ("tok-oldowner", "human:oldowner", AuthScope::Owner),
        ("tok-founder", "human:founder", AuthScope::Owner),
        ("tok-otheronly", "human:otheronly", AuthScope::Owner),
        ("tok-team", "agent:team", AuthScope::Peer),
    ];
    let (h1, _sc1, uid1) = spawn_custom_server_with_mu(
        s1,
        Arc::clone(&clock),
        false,
        SpawnOpts {
            auth_dir: Some(&auth_dir),
            device_auth: None,
            push: false,
            grants: &grants,
        },
    )
    .await;
    let (h2, _sc2, uid2) = spawn_custom_server_with_mu(
        s2,
        Arc::clone(&clock),
        false,
        SpawnOpts {
            auth_dir: Some(&auth_dir),
            device_auth: None,
            push: false,
            grants: &grants,
        },
    )
    .await;
    assert_ne!(uid1, uid2);
    let b1 = h1.base_url();
    let b2 = h2.base_url();

    // Store 1: pre-flip `human:owner`, static-bearer `human:oldowner`, and owned-agent controller
    // `human:bob` directive tokens with zero `families` or `access_tokens` rows.
    seed_member_raw(&fb1.inner, "human:owner", "owner", "active");
    let (d1_owner, _dt1_owner) = mint_directive_ok(&client, &b1, "tok-owner", "agent:team").await;
    seed_member_raw(&fb1.inner, "human:founder", "owner", "active");
    delete_member_raw(&fb1.inner, "human:owner");
    seed_member_raw(&fb1.inner, "human:oldowner", "owner", "active");
    seed_member_raw(&fb1.inner, "human:bob", "member", "active");
    let (d1_oldowner, dt1_oldowner) =
        mint_directive_ok(&client, &b1, "tok-oldowner", "agent:team").await;
    let (d1_bob, _dt1_bob) = mint_directive_ok(&client, &b1, "tok-founder", "agent:bob--bot").await;
    let (d1_keep, dt1_keep) = mint_directive_ok(&client, &b1, "tok-founder", "agent:team").await;

    // Store 2 (shared `scoped_tokens.db`): cross-`store_uid` directive tokens stay untouched.
    for p in ["human:owner", "human:oldowner", "human:founder", "human:otheronly"] {
        seed_member_raw(&fb2.inner, p, "owner", "active");
    }
    seed_member_raw(&fb2.inner, "human:bob", "member", "active");
    let (d2_owner, dt2_owner) = mint_directive_ok(&client, &b2, "tok-owner", "agent:team").await;
    let (d2_oldowner, _dt2_oldowner) =
        mint_directive_ok(&client, &b2, "tok-oldowner", "agent:team").await;
    let (d2_bob, _dt2_bob) = mint_directive_ok(&client, &b2, "tok-founder", "agent:bob--bot").await;
    let (d2_otheronly, _dt2_otheronly) =
        mint_directive_ok(&client, &b2, "tok-otheronly", "agent:team").await;

    let db_before = read_json_file(&db_path);
    assert!(db_before["families"].as_array().unwrap().is_empty());
    assert!(db_before["access_tokens"].as_array().unwrap().is_empty());

    // Remove `human:oldowner` and `human:bob` outside the event PKs so revocation must come from
    // scanning `directive_tokens` rather than `extract_store_members_event_pks`.
    delete_member_raw(&fb1.inner, "human:oldowner");
    delete_member_raw(&fb1.inner, "human:bob");

    let first_sync = client
        .post(format!("{b1}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [member_put_op_as("human:carol", "member", "active", now + 1, "human:founder")]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first_sync.status(), StatusCode::OK);

    let db_after = read_json_file(&db_path);
    for (label, did) in [
        ("d1_owner", &d1_owner),
        ("d1_oldowner", &d1_oldowner),
        ("d1_bob", &d1_bob),
    ] {
        assert!(
            directive_record(&db_after, &uid1, did)["revoked_at_ms"].is_number(),
            "{label} should be revoked"
        );
    }
    assert!(directive_record(&db_after, &uid1, &d1_keep)["revoked_at_ms"].is_null());
    for (label, did) in [
        ("d2_owner", &d2_owner),
        ("d2_oldowner", &d2_oldowner),
        ("d2_bob", &d2_bob),
        ("d2_otheronly", &d2_otheronly),
    ] {
        assert!(
            directive_record(&db_after, &uid2, did)["revoked_at_ms"].is_null(),
            "{label} must stay unrevoked across store_uid"
        );
    }
    let epochs = &db_after["member_epochs"];
    assert_eq!(epochs[format!("{uid1}|human:owner")].as_u64(), Some(2));
    assert_eq!(epochs[format!("{uid1}|human:oldowner")].as_u64(), Some(2));
    assert_eq!(epochs[format!("{uid1}|human:bob")].as_u64(), Some(2));
    assert_eq!(epochs[format!("{uid1}|human:founder")].as_u64(), Some(1));
    assert!(epochs.get(format!("{uid1}|human:otheronly")).is_none());
    assert_eq!(epochs[format!("{uid2}|human:owner")].as_u64(), Some(1));
    assert_eq!(epochs[format!("{uid2}|human:oldowner")].as_u64(), Some(1));
    assert_eq!(epochs[format!("{uid2}|human:otheronly")].as_u64(), Some(1));
    assert!(epochs.get(format!("{uid2}|human:bob")).is_none());

    // A second unrelated `store_members` commit must not re-bump `token_epoch`.
    let mut patch = BTreeMap::new();
    patch.insert("updated_at_ms".into(), SqlVal::Int(now + 2));
    let second_sync = client
        .post(format!("{b1}/api/v1/commit"))
        .bearer_auth("tok-founder")
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::TablePatch {
                table: "store_members".into(),
                pk: SqlVal::Text("human:carol".into()),
                fields: patch,
                actor: "human:founder".into(),
                silent: false,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second_sync.status(), StatusCode::OK);
    let db_second = read_json_file(&db_path);
    assert_eq!(db_second["member_epochs"], db_after["member_epochs"]);
    assert!(directive_record(&db_second, &uid1, &d1_keep)["revoked_at_ms"].is_null());
    assert!(directive_record(&db_second, &uid2, &d2_owner)["revoked_at_ms"].is_null());

    // Even after re-seeding `human:oldowner`, its revoked directive token stays rejected;
    // active `d1_keep` and cross-store `d2_owner` remain redeemable.
    seed_member_raw(&fb1.inner, "human:oldowner", "owner", "active");
    let revoked_use = post_directive_commit(
        &client,
        &b1,
        "tok-team",
        "agent:team",
        &dt1_oldowner,
        "note:m32e-ec4-old",
    )
    .await;
    assert_eq!(revoked_use.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        revoked_use.json::<Value>().await.unwrap()["error"],
        "directive token revoked"
    );
    let keep_use = post_directive_commit(
        &client,
        &b1,
        "tok-team",
        "agent:team",
        &dt1_keep,
        "note:m32e-ec4-keep",
    )
    .await;
    assert_eq!(keep_use.status(), StatusCode::OK);
    let cross_use = post_directive_commit(
        &client,
        &b2,
        "tok-team",
        "agent:team",
        &dt2_owner,
        "note:m32e-ec4-cross",
    )
    .await;
    assert_eq!(cross_use.status(), StatusCode::OK);

    h1.shutdown().await.unwrap();
    h2.shutdown().await.unwrap();
}

const NOT_ACTIVE_MEMBER_MSG: &str = "principal is not an active store member";

#[derive(Clone, Copy)]
enum TestCred<'a> {
    Bearer(&'a str),
    Proxy(&'a str),
}

impl TestCred<'_> {
    fn apply(self, req: reqwest::RequestBuilder, base: &str) -> reqwest::RequestBuilder {
        match self {
            Self::Bearer(tok) => req.bearer_auth(tok),
            Self::Proxy(email) => req
                .header("x-auth-request-email", email)
                .header("origin", base),
        }
    }
}

fn proxy_http_config(default_scope: DeviceScope, read_only: bool) -> StoreHttpConfig {
    StoreHttpConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
        read_only,
        auth: AuthConfig {
            proxy: ProxyAuthConfig {
                enabled: true,
                header: "x-auth-request-email".into(),
                allowed_domains: vec!["example.com".into()],
                default_scope,
            },
            ..Default::default()
        },
        ..Default::default()
    }
}

async fn spawn_admin_server(
    store: Store,
    config: StoreHttpConfig,
    _server_multi_user: bool,
    auth_backend: Arc<dyn AuthBackend>,
    device_auth: Option<DeviceAuthStore>,
) -> (StoreHttpHandle, String) {
    let mut builder = StoreHttpServer::from_store(store.clone())
        .config(config)
        .server_auth(
            StoreServerAuth::with_secret([0x42u8; 32], None),
        )
        .auth_backend(auth_backend);
    if let Some(dev) = device_auth {
        builder = builder.device_auth(dev);
    }
    let server = builder.build().expect("build admin server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    let uid = store.sync_meta().expect("sync_meta").store_uid;
    (handle, uid)
}

fn read_member_status(backend: &dyn StoreBackend, principal: &str) -> Option<(String, String)> {
    let StoreReadResult::TableRow(row) = backend
        .read(StoreRead::TableGet {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
        })
        .expect("read member row")
    else {
        panic!("unexpected TableGet result for {principal}");
    };
    row.map(|r| {
        let txt = |k: &str| match r.columns.get(k) {
            Some(SqlVal::Text(s)) => s.clone(),
            other => panic!("unexpected {k} for {principal}: {other:?}"),
        };
        (txt("role"), txt("status"))
    })
}

async fn snapshot_admin_state(
    client: &Client,
    base: &str,
    observer_tok: &str,
    backend: &dyn StoreBackend,
    dev: &DeviceAuthStore,
    members: &[&str],
) -> (
    Value,
    Value,
    Vec<(String, Option<(String, String)>)>,
    Vec<(String, Option<i64>)>,
) {
    let tokens: Value = client
        .get(format!("{base}/api/v1/tokens"))
        .bearer_auth(observer_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tokens["ok"], true, "observer list tokens: {tokens}");
    let invites: Value = client
        .get(format!("{base}/api/v1/invites"))
        .bearer_auth(observer_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(invites["ok"], true, "observer list invites: {invites}");
    let statuses = members
        .iter()
        .map(|&m| (m.to_string(), read_member_status(backend, m)))
        .collect();
    let mut devices: Vec<(String, Option<i64>)> = dev
        .list_devices(None)
        .expect("list devices")
        .into_iter()
        .map(|d| (d.device_id, d.revoked_at_ms))
        .collect();
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    (
        tokens["tokens"].clone(),
        invites["invites"].clone(),
        statuses,
        devices,
    )
}

async fn assert_all_admin_routes_403(
    client: &Client,
    base: &str,
    cred: TestCred<'_>,
    label: &str,
    mint_targets: &[(&str, &str)],
    invite_ids: &[&str],
    revoke_targets: &[&str],
) {
    for &(target, mode) in mint_targets {
        let resp = cred
            .apply(client.post(format!("{base}/api/v1/tokens")), base)
            .json(&json!({ "principal": target, "mode": mode }))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{label} mint {target} ({mode}): {body}"
        );
    }
    for role in ["owner", "admin", "member", "guest"] {
        let resp = cred
            .apply(client.post(format!("{base}/api/v1/invites")), base)
            .json(&json!({ "role": role }))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{label} create invite {role}: {body}"
        );
    }
    let list_resp = cred
        .apply(client.get(format!("{base}/api/v1/invites")), base)
        .send()
        .await
        .unwrap();
    let list_status = list_resp.status();
    let list_body = list_resp.text().await.unwrap();
    assert_eq!(
        list_status,
        StatusCode::FORBIDDEN,
        "{label} list invites: {list_body}"
    );
    for &inv_id in invite_ids {
        let resp = cred
            .apply(
                client.delete(format!("{base}/api/v1/invites/{inv_id}")),
                base,
            )
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{label} delete invite {inv_id}: {body}"
        );
    }
    for &target in revoke_targets {
        let resp = cred
            .apply(
                client.post(format!("{base}/api/v1/members/{target}/revoke")),
                base,
            )
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body = resp.text().await.unwrap();
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{label} revoke {target}: {body}"
        );
    }
}

async fn assert_self_token_and_child_ops_allowed(
    client: &Client,
    base: &str,
    cred: TestCred<'_>,
    label: &str,
    caller: &str,
    other_token_id: &str,
) {
    let bare = caller.strip_prefix("human:").unwrap();
    let c1_resp = cred
        .apply(client.post(format!("{base}/api/v1/tokens")), base)
        .json(&json!({ "principal": format!("agent:{bare}--w1"), "mode": "rw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        c1_resp.status(),
        StatusCode::OK,
        "{label} child via /tokens"
    );
    let c1: Value = c1_resp.json().await.unwrap();
    let c1_id = c1["token_id"].as_str().unwrap().to_string();

    let c2_resp = cred
        .apply(client.post(format!("{base}/api/v1/tokens/child")), base)
        .json(&json!({ "agent_principal": format!("agent:{bare}--w2"), "mode": "ro" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        c2_resp.status(),
        StatusCode::OK,
        "{label} child via /tokens/child"
    );
    let c2: Value = c2_resp.json().await.unwrap();
    let c2_id = c2["token_id"].as_str().unwrap().to_string();

    let list_resp = cred
        .apply(client.get(format!("{base}/api/v1/tokens")), base)
        .send()
        .await
        .unwrap();
    assert_eq!(list_resp.status(), StatusCode::OK, "{label} list own tokens");
    let list: Value = list_resp.json().await.unwrap();
    let items = list["tokens"].as_array().unwrap();
    let ids: HashSet<&str> = items
        .iter()
        .map(|t| t["token_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(c1_id.as_str()), "{label} sees c1");
    assert!(ids.contains(c2_id.as_str()), "{label} sees c2");
    assert!(
        !ids.contains(other_token_id),
        "{label} must not see other token"
    );
    for item in items {
        assert!(
            item["principal"].as_str() == Some(caller)
                || item["controller"].as_str() == Some(caller),
            "{label} leaked non-self token: {item}"
        );
    }

    let del_other = cred
        .apply(
            client.delete(format!("{base}/api/v1/tokens/{other_token_id}")),
            base,
        )
        .send()
        .await
        .unwrap();
    assert_eq!(
        del_other.status(),
        StatusCode::FORBIDDEN,
        "{label} cannot delete other token"
    );

    for own_id in [&c1_id, &c2_id] {
        let del = cred
            .apply(client.delete(format!("{base}/api/v1/tokens/{own_id}")), base)
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), StatusCode::OK, "{label} delete own {own_id}");
    }
}

#[tokio::test]
async fn ec1_peer_scoped_owner_credentials_blocked_from_admin_routes() {
    let client = http_client();
    let tmp = tempfile::tempdir().unwrap();
    let dev = DeviceAuthStore::open(tmp.path()).expect("open device_auth");
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    seed_member_raw(&fb.inner, "human:alice", "member", "active");
    seed_member_raw(&fb.inner, "human:adm", "admin", "active");
    seed_member_raw(&fb.inner, "human:bob", "member", "active");
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);

    let auth = DigestTokenAuthBackend::new(dev.instance_id());
    auth.insert(
        "tok-founder",
        TokenGrant::bearer(Principal::parse("human:founder").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-alice-peer",
        TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Peer),
    )
    .unwrap();

    let founder_dev_tok = pair_device_token(&dev, "human:founder", DeviceScope::Owner);
    let alice_peer_dev = pair_device_token(&dev, "human:alice", DeviceScope::Peer);
    let _adm_dev = pair_device_token(&dev, "human:adm", DeviceScope::Full);
    let _bob_dev = pair_device_token(&dev, "human:bob", DeviceScope::Peer);

    let (handle, _uid) = spawn_admin_server(
        store.clone(),
        proxy_http_config(DeviceScope::Peer, false),
        true,
        Arc::new(auth),
        Some(dev.clone()),
    )
    .await;
    let base = handle.base_url();

    // Mint pre-promotion `imps1.` tokens for `human:alice` as `member` and `admin`,
    // then promote `human:alice` to active `owner`.
    let pre_member_tok = mint_member_pair(&client, &base, "tok-founder", "human:alice").await
        ["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    seed_member_raw(&fb.inner, "human:alice", "admin", "active");
    let pre_admin_tok = mint_member_pair(&client, &base, "tok-founder", "human:alice").await
        ["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    seed_member_raw(&fb.inner, "human:alice", "owner", "active");

    let bob_tok_id = mint_member_pair(&client, &base, "tok-founder", "human:bob").await["token_id"]
        .as_str()
        .unwrap()
        .to_string();
    let owner_inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth("tok-founder")
        .json(&json!({ "role": "owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let member_inv: Value = client
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth("tok-founder")
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let owner_inv_id = owner_inv["invite_id"].as_str().unwrap().to_string();
    let member_inv_id = member_inv["invite_id"].as_str().unwrap().to_string();
    let invite_ids = [owner_inv_id.as_str(), member_inv_id.as_str()];
    let members = ["human:founder", "human:alice", "human:adm", "human:bob"];
    let mint_targets = [
        ("human:alice", "rw"),
        ("human:alice", "ro"),
        ("human:founder", "rw"),
        ("human:adm", "rw"),
        ("human:bob", "rw"),
    ];
    let revoke_targets = ["human:founder", "human:adm", "human:bob"];

    let creds = [
        ("device-peer", TestCred::Bearer(&alice_peer_dev)),
        ("proxy-peer", TestCred::Proxy("alice@example.com")),
        ("bearer-peer", TestCred::Bearer("tok-alice-peer")),
        ("pre-promo-member-imps1", TestCred::Bearer(&pre_member_tok)),
        ("pre-promo-admin-imps1", TestCred::Bearer(&pre_admin_tok)),
    ];
    for (label, cred) in creds {
        let before =
            snapshot_admin_state(&client, &base, "tok-founder", &fb.inner, &dev, &members).await;
        assert_all_admin_routes_403(
            &client,
            &base,
            cred,
            label,
            &mint_targets,
            &invite_ids,
            &revoke_targets,
        )
        .await;
        let after =
            snapshot_admin_state(&client, &base, "tok-founder", &fb.inner, &dev, &members).await;
        assert_eq!(after, before, "{label} must leave zero admin side effects");
        assert_self_token_and_child_ops_allowed(
            &client,
            &base,
            cred,
            label,
            "human:alice",
            &bob_tok_id,
        )
        .await;
    }
    handle.shutdown().await.unwrap();

    // `HmacTokenAuthBackend` with default `AuthScope::Peer` is also blocked for an active owner.
    let hmac_secret = [0x55u8; 32];
    let alice_hmac =
        mint_store_auth_token(&hmac_secret, Some("scope-ec1"), "human:alice").unwrap();
    let hmac_backend = Arc::new(HmacTokenAuthBackend::new(
        dev.instance_id(),
        hmac_secret,
        Some("scope-ec1".into()),
    ));
    let (hmac_handle, _) = spawn_admin_server(
        store,
        StoreHttpConfig::default(),
        true,
        hmac_backend,
        Some(dev.clone()),
    )
    .await;
    let hmac_base = hmac_handle.base_url();
    let before =
        snapshot_admin_state(&client, &hmac_base, &founder_dev_tok, &fb.inner, &dev, &members)
            .await;
    assert_all_admin_routes_403(
        &client,
        &hmac_base,
        TestCred::Bearer(&alice_hmac),
        "hmac-default-peer",
        &mint_targets,
        &invite_ids,
        &revoke_targets,
    )
    .await;
    let after =
        snapshot_admin_state(&client, &hmac_base, &founder_dev_tok, &fb.inner, &dev, &members)
            .await;
    assert_eq!(
        after, before,
        "hmac-default-peer must leave zero admin side effects"
    );
    assert_self_token_and_child_ops_allowed(
        &client,
        &hmac_base,
        TestCred::Bearer(&alice_hmac),
        "hmac-default-peer",
        "human:alice",
        &bob_tok_id,
    )
    .await;
    hmac_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn ec2_active_admin_parity_and_device_scope_peer_rejection() {
    let client = http_client();
    let tmp = tempfile::tempdir().unwrap();
    let dev = DeviceAuthStore::open(tmp.path()).expect("open device_auth");
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:founder", "owner", "active");
    seed_member_raw(&fb.inner, "human:adm", "admin", "active");
    seed_member_raw(&fb.inner, "human:adm2", "admin", "active");
    seed_member_raw(&fb.inner, "human:bob", "member", "active");
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);

    let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
    auth.insert(
        "tok-founder",
        TokenGrant::bearer(Principal::parse("human:founder").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-adm-peer",
        TokenGrant::bearer(Principal::parse("human:adm").unwrap(), AuthScope::Peer),
    )
    .unwrap();

    let adm_peer_dev = pair_device_token(&dev, "human:adm", DeviceScope::Peer);
    let adm_full_dev = pair_device_token(&dev, "human:adm", DeviceScope::Full);
    let adm_owner_dev = pair_device_token(&dev, "human:adm", DeviceScope::Owner);
    let _bob_dev = pair_device_token(&dev, "human:bob", DeviceScope::Peer);

    // 1. Active `admin` with `DeviceScope::Peer` (paired device and proxy) gets 403 on all 5 routes.
    let (peer_handle, _) = spawn_admin_server(
        store.clone(),
        proxy_http_config(DeviceScope::Peer, false),
        true,
        auth.clone(),
        Some(dev.clone()),
    )
    .await;
    let peer_base = peer_handle.base_url();
    let adm_imps = mint_member_pair(&client, &peer_base, "tok-founder", "human:adm").await
        ["access_token"]
        .as_str()
        .unwrap()
        .to_string();
    let bob_tok_id = mint_member_pair(&client, &peer_base, "tok-founder", "human:bob").await
        ["token_id"]
        .as_str()
        .unwrap()
        .to_string();
    let member_inv: Value = client
        .post(format!("{peer_base}/api/v1/invites"))
        .bearer_auth("tok-founder")
        .json(&json!({ "role": "member" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let member_inv_id = member_inv["invite_id"].as_str().unwrap().to_string();
    let members = ["human:founder", "human:adm", "human:adm2", "human:bob"];
    let mint_targets = [
        ("human:adm", "rw"),
        ("human:adm", "ro"),
        ("human:bob", "rw"),
        ("human:adm2", "rw"),
        ("human:founder", "rw"),
    ];
    for (label, cred) in [
        ("adm-device-peer", TestCred::Bearer(&adm_peer_dev)),
        ("adm-proxy-peer", TestCred::Proxy("adm@example.com")),
    ] {
        let before =
            snapshot_admin_state(&client, &peer_base, "tok-founder", &fb.inner, &dev, &members)
                .await;
        assert_all_admin_routes_403(
            &client,
            &peer_base,
            cred,
            label,
            &mint_targets,
            &[member_inv_id.as_str()],
            &["human:bob", "human:adm2", "human:founder"],
        )
        .await;
        let after =
            snapshot_admin_state(&client, &peer_base, "tok-founder", &fb.inner, &dev, &members)
                .await;
        assert_eq!(after, before, "{label} must leave zero admin side effects");
        assert_self_token_and_child_ops_allowed(
            &client,
            &peer_base,
            cred,
            label,
            "human:adm",
            &bob_tok_id,
        )
        .await;
    }
    peer_handle.shutdown().await.unwrap();

    // 2. Active `admin` with Full/Owner device, default proxy (Full), `imps1.` rw, or
    // `TokenGrant::bearer(admin, AuthScope::Peer)` keeps member/guest/self-admin parity.
    let (full_handle, _) = spawn_admin_server(
        store,
        proxy_http_config(DeviceScope::Full, false),
        true,
        auth,
        Some(dev),
    )
    .await;
    let base = full_handle.base_url();
    let allowed_creds = [
        ("adm-device-full", TestCred::Bearer(&adm_full_dev)),
        ("adm-device-owner", TestCred::Bearer(&adm_owner_dev)),
        ("adm-proxy-full", TestCred::Proxy("adm@example.com")),
        ("adm-imps1-rw", TestCred::Bearer(&adm_imps)),
        ("adm-bearer-peer", TestCred::Bearer("tok-adm-peer")),
    ];
    for (idx, (label, cred)) in allowed_creds.into_iter().enumerate() {
        let victim = format!("human:mem{idx}");
        seed_member_raw(&fb.inner, &victim, "member", "active");

        for role in ["member", "guest"] {
            let inv_resp = cred
                .apply(client.post(format!("{base}/api/v1/invites")), &base)
                .json(&json!({ "role": role }))
                .send()
                .await
                .unwrap();
            assert_eq!(inv_resp.status(), StatusCode::OK, "{label} invite {role}");
            let inv: Value = inv_resp.json().await.unwrap();
            let inv_id = inv["invite_id"].as_str().unwrap();
            let del = cred
                .apply(
                    client.delete(format!("{base}/api/v1/invites/{inv_id}")),
                    &base,
                )
                .send()
                .await
                .unwrap();
            assert_eq!(del.status(), StatusCode::OK, "{label} revoke invite {role}");
        }
        let list = cred
            .apply(client.get(format!("{base}/api/v1/invites")), &base)
            .send()
            .await
            .unwrap();
        assert_eq!(list.status(), StatusCode::OK, "{label} list invites");

        for role in ["owner", "admin"] {
            let denied = cred
                .apply(client.post(format!("{base}/api/v1/invites")), &base)
                .json(&json!({ "role": role }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                denied.status(),
                StatusCode::FORBIDDEN,
                "{label} denied invite {role}"
            );
        }
        for target in [victim.as_str(), "human:adm"] {
            let ok = cred
                .apply(client.post(format!("{base}/api/v1/tokens")), &base)
                .json(&json!({ "principal": target, "mode": "rw" }))
                .send()
                .await
                .unwrap();
            assert_eq!(ok.status(), StatusCode::OK, "{label} mint {target}");
        }
        for target in ["human:founder", "human:adm2"] {
            let denied_mint = cred
                .apply(client.post(format!("{base}/api/v1/tokens")), &base)
                .json(&json!({ "principal": target, "mode": "rw" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                denied_mint.status(),
                StatusCode::FORBIDDEN,
                "{label} denied mint {target}"
            );
            let denied_rev = cred
                .apply(
                    client.post(format!("{base}/api/v1/members/{target}/revoke")),
                    &base,
                )
                .send()
                .await
                .unwrap();
            assert_eq!(
                denied_rev.status(),
                StatusCode::FORBIDDEN,
                "{label} denied revoke {target}"
            );
        }
        let rev = cred
            .apply(
                client.post(format!("{base}/api/v1/members/{victim}/revoke")),
                &base,
            )
            .send()
            .await
            .unwrap();
        assert_eq!(rev.status(), StatusCode::OK, "{label} revoke {victim}");
        assert_eq!(
            read_member_status(&fb.inner, &victim),
            Some(("member".into(), "revoked".into()))
        );
    }
    full_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn ec3_full_owner_single_user_and_read_only_config_parity() {
    let client = http_client();
    let tmp = tempfile::tempdir().unwrap();
    let dev = DeviceAuthStore::open(tmp.path()).expect("open device_auth");
    let fb = FaultBackend::new();
    seed_member_raw(&fb.inner, "human:alice", "owner", "active");
    seed_member_raw(&fb.inner, "human:bob", "member", "active");
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    store
        .create_scope(&Caller::raw("human:alice"), "proj-ro", "human:alice")
        .unwrap();

    let hmac_secret = [0x66u8; 32];
    let alice_hmac_owner =
        mint_store_auth_token(&hmac_secret, Some("scope-ec3"), "human:alice").unwrap();
    let hmac_owner = Arc::new(
        HmacTokenAuthBackend::new(dev.instance_id(), hmac_secret, Some("scope-ec3".into()))
            .with_default_scope(AuthScope::Owner),
    );
    let alice_full_dev = pair_device_token(&dev, "human:alice", DeviceScope::Full);
    let alice_owner_dev = pair_device_token(&dev, "human:alice", DeviceScope::Owner);

    let (handle, uid) = spawn_admin_server(
        store.clone(),
        proxy_http_config(DeviceScope::Full, false),
        true,
        hmac_owner.clone(),
        Some(dev.clone()),
    )
    .await;
    let base = handle.base_url();
    let alice_imps = mint_member_pair(&client, &base, &alice_hmac_owner, "human:alice").await
        ["access_token"]
        .as_str()
        .unwrap()
        .to_string();

    for (idx, (label, cred, pinned)) in [
        ("hmac-owner", TestCred::Bearer(&alice_hmac_owner), false),
        ("device-full", TestCred::Bearer(&alice_full_dev), false),
        ("device-owner", TestCred::Bearer(&alice_owner_dev), false),
        ("proxy-full", TestCred::Proxy("alice@example.com"), false),
        ("owner-imps1-rw", TestCred::Bearer(&alice_imps), true),
    ]
    .into_iter()
    .enumerate()
    {
        let victim = format!("human:v{idx}");
        seed_member_raw(&fb.inner, &victim, "admin", "active");
        let mint = cred
            .apply(client.post(format!("{base}/api/v1/tokens")), &base)
            .json(&json!({ "principal": "human:alice", "mode": "rw" }))
            .send()
            .await
            .unwrap();
        assert_eq!(mint.status(), StatusCode::OK, "{label} self mint");
        let inv_resp = cred
            .apply(client.post(format!("{base}/api/v1/invites")), &base)
            .json(&json!({ "role": "owner" }))
            .send()
            .await
            .unwrap();
        assert_eq!(inv_resp.status(), StatusCode::OK, "{label} owner invite");
        let inv_id = inv_resp.json::<Value>().await.unwrap()["invite_id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            cred.apply(client.get(format!("{base}/api/v1/invites")), &base)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK,
            "{label} list invites"
        );
        assert_eq!(
            cred.apply(
                client.delete(format!("{base}/api/v1/invites/{inv_id}")),
                &base,
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::OK,
            "{label} delete invite"
        );
        assert_eq!(
            cred.apply(
                client.post(format!("{base}/api/v1/members/{victim}/revoke")),
                &base,
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::OK,
            "{label} revoke admin"
        );
        let mut audit_req = cred.apply(client.get(format!("{base}/api/v1/audit/export")), &base);
        if pinned {
            audit_req = audit_req.header(STORE_UID_HEADER, &uid);
        }
        assert_eq!(
            audit_req.send().await.unwrap().status(),
            StatusCode::OK,
            "{label} audit export"
        );
    }
    handle.shutdown().await.unwrap();

    // `config.read_only = true` keeps `GET /api/v1/audit/export` and `GET /api/v1/scopes/{id}`
    // usable for an active Owner with `AuthScope::Owner`.
    let (ro_handle, _) = spawn_admin_server(
        store,
        proxy_http_config(DeviceScope::Full, true),
        true,
        hmac_owner,
        Some(dev),
    )
    .await;
    let ro_base = ro_handle.base_url();
    assert_eq!(
        client
            .get(format!("{ro_base}/api/v1/audit/export"))
            .bearer_auth(&alice_hmac_owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .get(format!("{ro_base}/api/v1/scopes/proj-ro"))
            .bearer_auth(&alice_hmac_owner)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    ro_handle.shutdown().await.unwrap();

    // SingleUser (`!effective_mu`) keeps `human:owner` bearer and external SSO proxy
    // (`alice@example.com`, since `owner` is reserved in proxy login mapping; direct
    // `human:owner` with `is_external_sso = true` is covered in unit tests) working,
    // including under `config.read_only = true` for audit export and scope reads.
    let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    su_store.seed_owner("human:alice").unwrap();
    su_store.seed_owner("human:owner").unwrap();
    su_store
        .create_scope(&Caller::raw("human:owner"), "su-scope", "human:owner")
        .unwrap();
    su_store
        .create_scope(&Caller::raw("human:alice"), "su-alice", "human:alice")
        .unwrap();
    let su_auth = Arc::new(DigestTokenAuthBackend::new("inst_ec3_su"));
    su_auth
        .insert(
            "tok-owner",
            TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
        )
        .unwrap();
    let (su_handle, _) = spawn_admin_server(
        su_store.clone(),
        proxy_http_config(DeviceScope::Owner, false),
        false,
        su_auth.clone(),
        None,
    )
    .await;
    let su_base = su_handle.base_url();
    for (label, cred, scope_id) in [
        ("su-bearer", TestCred::Bearer("tok-owner"), "su-scope"),
        ("su-sso-proxy", TestCred::Proxy("alice@example.com"), "su-alice"),
    ] {
        assert_eq!(
            cred.apply(client.get(format!("{su_base}/api/v1/invites")), &su_base)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK,
            "{label} invites"
        );
        assert_eq!(
            cred.apply(
                client.get(format!("{su_base}/api/v1/audit/export")),
                &su_base,
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::OK,
            "{label} audit export"
        );
        assert_eq!(
            cred.apply(
                client.get(format!("{su_base}/api/v1/scopes/{scope_id}")),
                &su_base,
            )
            .send()
            .await
            .unwrap()
            .status(),
            StatusCode::OK,
            "{label} get scope"
        );
    }
    su_handle.shutdown().await.unwrap();

    let (su_ro_handle, _) = spawn_admin_server(
        su_store,
        proxy_http_config(DeviceScope::Owner, true),
        false,
        su_auth,
        None,
    )
    .await;
    let su_ro_base = su_ro_handle.base_url();
    for (label, cred, scope_id) in [
        ("su-bearer", TestCred::Bearer("tok-owner"), "su-scope"),
        ("su-sso-proxy", TestCred::Proxy("alice@example.com"), "su-alice"),
    ] {
        for path in [
            "/api/v1/audit/export".to_string(),
            format!("/api/v1/scopes/{scope_id}"),
        ] {
            assert_eq!(
                cred.apply(client.get(format!("{su_ro_base}{path}")), &su_ro_base)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::OK,
                "su read_only {label} {path}"
            );
        }
    }
    su_ro_handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn ec4_unseeded_multi_user_sso_toctou_flips_and_bootstrap_parity() {
    let client = http_client();

    // 1. SingleUser -> unseeded MultiUser `store:meta` flip between `auth_middleware`
    // and `run_blocking` rejects external SSO on `GET /api/v1/audit/export` (plus token,
    // child, directive, invite, scope, and revoke routes) with `NOT_ACTIVE_MEMBER_MSG`.
    let flip_cases: [(&str, reqwest::Method, &str, Option<Value>); 7] = [
        (
            "audit-export",
            reqwest::Method::GET,
            "/api/v1/audit/export",
            None,
        ),
        (
            "mint-token",
            reqwest::Method::POST,
            "/api/v1/tokens",
            Some(json!({ "principal": "human:alice", "mode": "rw" })),
        ),
        (
            "mint-child",
            reqwest::Method::POST,
            "/api/v1/tokens/child",
            Some(json!({ "agent_principal": "agent:alice--w1" })),
        ),
        (
            "mint-directive",
            reqwest::Method::POST,
            "/api/v1/tokens/directives",
            Some(json!({ "agent_principal": "agent:team" })),
        ),
        (
            "create-invite",
            reqwest::Method::POST,
            "/api/v1/invites",
            Some(json!({ "role": "owner" })),
        ),
        (
            "create-scope",
            reqwest::Method::POST,
            "/api/v1/scopes",
            Some(json!({ "scope_id": "proj-flip" })),
        ),
        (
            "revoke-member",
            reqwest::Method::POST,
            "/api/v1/members/human:bob/revoke",
            None,
        ),
    ];

    for (label, method, path, body) in &flip_cases {
        let fb = FaultBackend::new();
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let auth = Arc::new(DigestTokenAuthBackend::new("inst_ec4_meta"));
        auth.insert(
            "tok-founder",
            TokenGrant::bearer(Principal::parse("human:founder").unwrap(), AuthScope::Owner),
        )
        .unwrap();
        let (handle, _) = spawn_admin_server(
            store.clone(),
            proxy_http_config(DeviceScope::Owner, false),
            false,
            auth,
            None,
        )
        .await;
        let base = handle.base_url();

        fb.with_faults(|st| {
            st.node_read_counts.clear();
            st.after_node_read_once = Some((
                "store:meta".into(),
                Box::new(|inner| {
                    inner
                        .commit(
                            &[],
                            &[CommitOp::PutNode {
                                id: Some("store:meta".into()),
                                tags: vec![],
                                owner: "store".into(),
                                body: json!({ "tenancy": "multi_user" }),
                            }],
                        )
                        .expect("flip store:meta to multi_user");
                }),
            ));
        });

        let mut req = TestCred::Proxy("alice@example.com")
            .apply(client.request(method.clone(), format!("{base}{path}")), &base);
        if let Some(payload) = body {
            req = req.json(payload);
        }
        let resp = req.send().await.unwrap();
        let status = resp.status();
        let err_json: Value = resp.json().await.unwrap();
        let (hook_consumed, meta_reads) = fb.with_faults(|st| {
            (
                st.after_node_read_once.is_none(),
                st.node_read_counts.get("store:meta").copied().unwrap_or(0),
            )
        });
        let _ = hook_consumed;
        assert_eq!(meta_reads, 0, "ADR 0001: store:meta not read for {label}");
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "meta flip {label}: {err_json}"
        );
        assert_eq!(
            err_json["error"], NOT_ACTIVE_MEMBER_MSG,
            "meta flip {label}: {err_json}"
        );

        // Non-SSO `human:founder` with `AuthScope::Owner` still succeeds (bootstrap parity),
        // and the rejected SSO request left no tokens or invites behind.
        let toks: Value = client
            .get(format!("{base}/api/v1/tokens"))
            .bearer_auth("tok-founder")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(toks["tokens"], json!([]), "meta flip {label}: zero tokens");
        let invs: Value = client
            .get(format!("{base}/api/v1/invites"))
            .bearer_auth("tok-founder")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(invs["invites"], json!([]), "meta flip {label}: zero invites");
        assert!(
            store.get_scope("proj-flip").unwrap().is_none(),
            "meta flip {label}: zero scopes"
        );
        assert_eq!(
            client
                .get(format!("{base}/api/v1/audit/export"))
                .bearer_auth("tok-founder")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK,
            "meta flip {label}: founder bootstrap audit export"
        );
        handle.shutdown().await.unwrap();
    }

    // 2. Roster-empty flip between `auth_middleware` (`TableGet` sees active owner `human:alice`)
    // and `run_blocking` (`store_members` is now empty) under both `server_multi_user = true`
    // (absent `store:meta`) and `store:meta`-only `MultiUser`.
    for (mode_label, server_mu, _set_meta) in [("server_mu", true, false), ("meta_mu", false, true)]
    {
        for (label, method, path, body) in &flip_cases {
            let fb = FaultBackend::new();
            seed_member_raw(&fb.inner, "human:alice", "owner", "active");
            let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
            let auth = Arc::new(DigestTokenAuthBackend::new("inst_ec4_empty"));
            auth.insert(
                "tok-founder",
                TokenGrant::bearer(Principal::parse("human:founder").unwrap(), AuthScope::Owner),
            )
            .unwrap();
            let (handle, _) = spawn_admin_server(
                store,
                proxy_http_config(DeviceScope::Owner, false),
                server_mu,
                auth,
                None,
            )
            .await;
            let base = handle.base_url();

            fb.with_faults(|st| {
                st.after_member_get_once = Some((
                    "human:alice".into(),
                    Box::new(|inner| delete_member_raw(inner, "human:alice")),
                ));
            });

            let mut req = TestCred::Proxy("alice@example.com")
                .apply(client.request(method.clone(), format!("{base}{path}")), &base);
            if let Some(payload) = body {
                req = req.json(payload);
            }
            let resp = req.send().await.unwrap();
            let status = resp.status();
            let err_json: Value = resp.json().await.unwrap();
            assert!(
                fb.with_faults(|st| st.after_member_get_once.is_none()),
                "roster empty {mode_label} {label}: hook must fire"
            );
            assert!(!store_members_is_populated(&fb.inner).unwrap());
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "roster empty {mode_label} {label}: {err_json}"
            );
            assert_eq!(
                err_json["error"], NOT_ACTIVE_MEMBER_MSG,
                "roster empty {mode_label} {label}: {err_json}"
            );

            // Non-SSO `human:founder` retains bootstrap access after roster empties.
            let founder_inv = client
                .post(format!("{base}/api/v1/invites"))
                .bearer_auth("tok-founder")
                .json(&json!({ "role": "owner" }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                founder_inv.status(),
                StatusCode::OK,
                "roster empty {mode_label} {label}: founder bootstrap"
            );
            handle.shutdown().await.unwrap();
        }
    }
}

mod monotonic_role_ceilings {
    use super::*;
    use impromptu_store::{
        CommitPrivilege, ProtectedWrites, ProtectedWritesRules, OMITTED_ACTOR,
    };
    use impromptu_store_http::CommitRequest;

    fn reaction_catalog_spec() -> TableSpec {
        TableSpec {
            name: "reaction_catalog".into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    fn protected_multi_user_store(fb: &Arc<FaultBackend>) -> Store {
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        });
        let store = Store::from_backend(Arc::clone(fb) as Arc<dyn StoreBackend>)
            .with_protected_writes(pw);
        store.ensure_table_spec(&reaction_catalog_spec()).unwrap();
        store
    }

    fn caller_member_put_op(principal: &str, role: &str) -> CommitOp {
        let now = epoch_now_ms();
        CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(principal.into())),
                ("external_iss".into(), SqlVal::Null),
                ("external_sub".into(), SqlVal::Null),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text("active".into())),
                ("invited_by".into(), SqlVal::Null),
                ("joined_at_ms".into(), SqlVal::Int(now)),
                ("updated_at_ms".into(), SqlVal::Int(now)),
            ]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        }
    }

    fn reaction_put_op(id: &str) -> CommitOp {
        CommitOp::TablePut {
            table: "reaction_catalog".into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        }
    }

    fn note_put_op(id: &str) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["note".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "msg": id }),
        }
    }

    fn maintenance_put_op(mode: &str) -> CommitOp {
        CommitOp::PutNode {
            id: Some("system:maintenance".into()),
            tags: vec!["kind:system".into(), "maintenance".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "mode": mode }),
        }
    }

    fn spoofed_commit(ops: Vec<CommitOp>) -> CommitRequest {
        CommitRequest {
            preconditions: Vec::new(),
            ops,
            provenance: Some(CommitProvenance::Directive),
            caller_privilege: Some(CommitPrivilege::Owner),
            ..Default::default()
        }
    }

    async fn post_commit(
        client: &Client,
        base: &str,
        tok: &str,
        req: &CommitRequest,
    ) -> reqwest::Response {
        client
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth(tok)
            .json(req)
            .send()
            .await
            .unwrap()
    }

    fn prov_header(resp: &reqwest::Response) -> Option<String> {
        resp.headers()
            .get(EFFECTIVE_PROVENANCE_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    async fn list_tokens(client: &Client, base: &str, tok: &str) -> Vec<Value> {
        let resp = client
            .get(format!("{base}/api/v1/tokens"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["ok"], true, "{body}");
        body["tokens"].as_array().unwrap().clone()
    }

    async fn create_invite_id(client: &Client, base: &str, tok: &str, role: &str) -> String {
        let resp = client
            .post(format!("{base}/api/v1/invites"))
            .bearer_auth(tok)
            .json(&json!({ "role": role }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "create {role} invite");
        let body: Value = resp.json().await.unwrap();
        body["invite_id"].as_str().unwrap().to_string()
    }

    async fn assert_owner_routes_and_commits_blocked(
        client: &Client,
        base: &str,
        store: &Store,
        tok: &str,
        label: &str,
        invite_ids: &[&str],
    ) {
        let mint_targets = [
            ("human:alice", "rw"),
            ("human:alice", "ro"),
            ("human:founder", "rw"),
            ("human:bob", "rw"),
        ];
        assert_all_admin_routes_403(
            client,
            base,
            TestCred::Bearer(tok),
            label,
            &mint_targets,
            invite_ids,
            &["human:founder", "human:bob"],
        )
        .await;
        let store_uid = store.sync_meta().unwrap().store_uid;
        for (name, resp) in [
            (
                "audit-export",
                client
                    .get(format!("{base}/api/v1/audit/export"))
                    .bearer_auth(tok)
                    .header(STORE_UID_HEADER, &store_uid)
                    .send()
                    .await
                    .unwrap(),
            ),
            (
                "directive",
                client
                    .post(format!("{base}/api/v1/tokens/directives"))
                    .bearer_auth(tok)
                    .json(&json!({ "agent_principal": "agent:team" }))
                    .send()
                    .await
                    .unwrap(),
            ),
            (
                "create-scope",
                client
                    .post(format!("{base}/api/v1/scopes"))
                    .bearer_auth(tok)
                    .json(&json!({ "scope_id": "proj-denied" }))
                    .send()
                    .await
                    .unwrap(),
            ),
            (
                "tables-ensure-members",
                client
                    .post(format!("{base}/api/v1/tables/ensure"))
                    .bearer_auth(tok)
                    .json(&json!({ "tables": [store_members_spec()] }))
                    .send()
                    .await
                    .unwrap(),
            ),
        ] {
            let status = resp.status();
            let body = resp.text().await.unwrap();
            assert_eq!(status, StatusCode::FORBIDDEN, "{label}/{name}: {body}");
        }
        assert!(store.get_scope("proj-denied").unwrap().is_none(), "{label}");

        for (op_name, op) in [
            ("promote-owner", caller_member_put_op("human:bob", "owner")),
            ("maintenance", maintenance_put_op("draining")),
        ] {
            let head_before = store.head_seq().unwrap();
            let resp = post_commit(client, base, tok, &spoofed_commit(vec![op])).await;
            let status = resp.status();
            let body = resp.text().await.unwrap();
            assert_eq!(status, StatusCode::FORBIDDEN, "{label}/{op_name}: {body}");
            assert_eq!(store.head_seq().unwrap(), head_before, "{label}/{op_name}");
        }

        let note_id = format!("note:ceil-{label}");
        let note_resp = post_commit(client, base, tok, &spoofed_commit(vec![note_put_op(&note_id)])).await;
        let note_status = note_resp.status();
        let note_prov = prov_header(&note_resp);
        let note_body = note_resp.text().await.unwrap();
        assert_eq!(note_status, StatusCode::OK, "{label}/note: {note_body}");
        assert_eq!(note_prov.as_deref(), Some("request"), "{label}/note provenance");
    }

    fn family_in_db<'a>(db: &'a Value, store_uid: &str, family_id: &str) -> &'a Value {
        db["families"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["store_uid"] == store_uid && f["family_id"] == family_id)
            .expect("family in scoped_tokens.db")
    }

    #[tokio::test]
    async fn ec1_pre_promotion_refresh_never_widens_across_endpoints_siblings_and_reload() {
        let client = http_client();
        let auth_dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:founder", "owner", "active");
        seed_member_raw(&fb.inner, "human:adm", "admin", "active");
        seed_member_raw(&fb.inner, "human:alice", "member", "active");
        seed_member_raw(&fb.inner, "human:bob", "member", "active");
        let store = protected_multi_user_store(&fb);

        let grants = [
            ("tok-founder", "human:founder", AuthScope::Owner),
            ("tok-adm", "human:adm", AuthScope::Peer),
        ];
        let (handle, _, uid) = spawn_custom_server(
            store.clone(),
            Arc::clone(&clock),
            SpawnOpts {
                auth_dir: Some(auth_dir.path()),
                device_auth: None,
                push: false,
                grants: &grants,
            },
        )
        .await;
        let base = handle.base_url();
        let endpoints = [
            ("v1", "/api/v1/tokens/refresh"),
            ("auth", "/api/auth/token"),
        ];

        // Mint member pairs (via admin, who sees the plaintext) and admin pairs before promotion.
        let mut minted = Vec::new();
        for &(ep_tag, endpoint) in &endpoints {
            let pair = mint_member_pair(&client, &base, "tok-adm", "human:alice").await;
            assert_eq!(pair["role"], "member");
            minted.push(("member", ep_tag, endpoint, pair));
        }
        seed_member_raw(&fb.inner, "human:alice", "admin", "active");
        for &(ep_tag, endpoint) in &endpoints {
            let pair = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
            assert_eq!(pair["role"], "admin");
            minted.push(("admin", ep_tag, endpoint, pair));
        }
        seed_member_raw(&fb.inner, "human:alice", "owner", "active");

        let owner_inv = create_invite_id(&client, &base, "tok-founder", "owner").await;
        let member_inv = create_invite_id(&client, &base, "tok-founder", "member").await;
        let invite_ids = [owner_inv.as_str(), member_inv.as_str()];

        let mut rotated = Vec::new();
        for (orig_role, ep_tag, endpoint, pair) in minted {
            let old_acc = pair["access_token"].as_str().unwrap().to_string();
            let old_ref = pair["refresh_token"].as_str().unwrap().to_string();
            let fam_id = pair["family_id"].as_str().unwrap().to_string();
            let resp = post_scoped_refresh(&client, &base, endpoint, &old_ref).await;
            assert_eq!(resp.status(), StatusCode::OK, "{orig_role}/{ep_tag} refresh");
            let next: Value = resp.json().await.unwrap();
            assert_eq!(next["role"], orig_role, "{orig_role}/{ep_tag} role widened: {next}");
            assert_eq!(next["mode"], "rw", "{orig_role}/{ep_tag} mode");
            let new_acc = next["access_token"].as_str().unwrap().to_string();
            let new_ref = next["refresh_token"].as_str().unwrap().to_string();
            assert_ne!(old_acc, new_acc);

            for (which, tok) in [("old", &old_acc), ("new", &new_acc)] {
                let label = format!("ec1-{orig_role}-{ep_tag}-{which}");
                assert_owner_routes_and_commits_blocked(
                    &client,
                    &base,
                    &store,
                    tok,
                    &label,
                    &invite_ids,
                )
                .await;
            }
            rotated.push((orig_role, ep_tag, endpoint, fam_id, old_acc, new_acc, new_ref));
        }

        // Freshly owner-minted pair succeeds on owner routes/commits and refreshes as "owner".
        let fresh = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
        assert_eq!(fresh["role"], "owner");
        let fresh_acc = fresh["access_token"].as_str().unwrap().to_string();
        assert_eq!(
            client
                .get(format!("{base}/api/v1/audit/export"))
                .bearer_auth(&fresh_acc)
                .header(STORE_UID_HEADER, &uid)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let owner_commit = post_commit(
            &client,
            &base,
            &fresh_acc,
            &spoofed_commit(vec![maintenance_put_op("normal")]),
        )
        .await;
        assert_eq!(owner_commit.status(), StatusCode::OK);
        assert_eq!(prov_header(&owner_commit).as_deref(), Some("directive"));
        let mut fresh_ref = fresh["refresh_token"].as_str().unwrap().to_string();
        for &(ep_tag, endpoint) in &endpoints {
            let resp = post_scoped_refresh(&client, &base, endpoint, &fresh_ref).await;
            assert_eq!(resp.status(), StatusCode::OK, "fresh owner {ep_tag}");
            let next: Value = resp.json().await.unwrap();
            assert_eq!(next["role"], "owner", "fresh owner {ep_tag}");
            fresh_ref = next["refresh_token"].as_str().unwrap().to_string();
        }

        handle.shutdown().await.unwrap();

        // Reload ScopedTokenStore from disk and verify persisted role ceilings hold.
        let db = read_json_file(&auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME));
        for (orig_role, ep_tag, _, fam_id, _, _, _) in &rotated {
            assert_eq!(
                family_in_db(&db, &uid, fam_id)["role"],
                *orig_role,
                "persisted {orig_role}/{ep_tag}"
            );
        }
        let (reloaded, _, _) = spawn_custom_server(
            store.clone(),
            clock,
            SpawnOpts {
                auth_dir: Some(auth_dir.path()),
                device_auth: None,
                push: false,
                grants: &grants,
            },
        )
        .await;
        let rbase = reloaded.base_url();
        for (orig_role, ep_tag, endpoint, _, old_acc, new_acc, new_ref) in rotated {
            for (which, tok) in [("old", &old_acc), ("new", &new_acc)] {
                let label = format!("ec1-reload-{orig_role}-{ep_tag}-{which}");
                assert_owner_routes_and_commits_blocked(
                    &client,
                    &rbase,
                    &store,
                    tok,
                    &label,
                    &invite_ids,
                )
                .await;
            }
            let again: Value = post_scoped_refresh(&client, &rbase, endpoint, &new_ref)
                .await
                .json()
                .await
                .unwrap();
            assert_eq!(again["role"], orig_role, "reload refresh {orig_role}/{ep_tag}");
        }
        reloaded.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec2_member_to_admin_and_guest_to_member_ceilings_with_admin_parity() {
        let client = http_client();
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:founder", "owner", "active");
        seed_member_raw(&fb.inner, "human:alice", "member", "active");
        seed_member_raw(&fb.inner, "human:adm", "admin", "active");
        seed_member_raw(&fb.inner, "human:bob", "member", "active");
        seed_member_raw(&fb.inner, "human:g1", "guest", "active");
        let store = protected_multi_user_store(&fb);

        let (handle, _, _) = spawn_custom_server(
            store.clone(),
            clock,
            SpawnOpts {
                auth_dir: None,
                device_auth: Some(dev.clone()),
                push: false,
                grants: &[("tok-founder", "human:founder", AuthScope::Owner)],
            },
        )
        .await;
        let base = handle.base_url();

        let pre_mem = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
        let pre_mem_acc = pre_mem["access_token"].as_str().unwrap().to_string();
        let pre_mem_ref = pre_mem["refresh_token"].as_str().unwrap().to_string();
        let adm_pair = mint_member_pair(&client, &base, "tok-founder", "human:adm").await;
        let adm_acc = adm_pair["access_token"].as_str().unwrap().to_string();
        let bob_tok_id = mint_member_pair(&client, &base, "tok-founder", "human:bob").await
            ["token_id"]
            .as_str()
            .unwrap()
            .to_string();
        let member_inv = create_invite_id(&client, &base, "tok-founder", "member").await;
        let guest_inv = create_invite_id(&client, &base, "tok-founder", "guest").await;
        let invite_ids = [member_inv.as_str(), guest_inv.as_str()];

        // Promote alice from member -> admin and test pre-promotion imps1 before and after refresh.
        seed_member_raw(&fb.inner, "human:alice", "admin", "active");
        let check_member_capped = |tok: String, label: String| {
            let (client, base, store, fb, dev, invite_ids, bob_tok_id) = (
                client.clone(),
                base.clone(),
                store.clone(),
                Arc::clone(&fb),
                dev.clone(),
                vec![invite_ids[0].to_string(), invite_ids[1].to_string()],
                bob_tok_id.clone(),
            );
            async move {
                let members = ["human:founder", "human:alice", "human:adm", "human:bob", "human:g1"];
                let before =
                    snapshot_admin_state(&client, &base, "tok-founder", &fb.inner, &dev, &members)
                        .await;
                let inv_refs: Vec<&str> = invite_ids.iter().map(String::as_str).collect();
                assert_all_admin_routes_403(
                    &client,
                    &base,
                    TestCred::Bearer(&tok),
                    &label,
                    &[
                        ("human:alice", "rw"),
                        ("human:alice", "ro"),
                        ("human:bob", "rw"),
                        ("human:g1", "ro"),
                    ],
                    &inv_refs,
                    &["human:bob", "human:g1"],
                )
                .await;
                let ensure = client
                    .post(format!("{base}/api/v1/tables/ensure"))
                    .bearer_auth(&tok)
                    .json(&json!({ "tables": [store_members_spec()] }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(ensure.status(), StatusCode::FORBIDDEN, "{label} tables/ensure");
                let after =
                    snapshot_admin_state(&client, &base, "tok-founder", &fb.inner, &dev, &members)
                        .await;
                assert_eq!(after, before, "{label} zero admin side effects");

                for (op_name, op) in [
                    ("put-member", caller_member_put_op("human:newm", "member")),
                    ("put-guest", caller_member_put_op("human:newg", "guest")),
                    ("reaction", reaction_put_op("rx-denied")),
                ] {
                    let head_before = store.head_seq().unwrap();
                    let resp = post_commit(&client, &base, &tok, &spoofed_commit(vec![op])).await;
                    let status = resp.status();
                    let body = resp.text().await.unwrap();
                    assert_eq!(status, StatusCode::FORBIDDEN, "{label}/{op_name}: {body}");
                    assert_eq!(store.head_seq().unwrap(), head_before, "{label}/{op_name}");
                }

                let note = post_commit(
                    &client,
                    &base,
                    &tok,
                    &spoofed_commit(vec![note_put_op(&format!("note:ec2-{label}"))]),
                )
                .await;
                assert_eq!(note.status(), StatusCode::OK, "{label} normal commit");
                assert_eq!(prov_header(&note).as_deref(), Some("request"), "{label} prov");

                assert_self_token_and_child_ops_allowed(
                    &client,
                    &base,
                    TestCred::Bearer(&tok),
                    &label,
                    "human:alice",
                    &bob_tok_id,
                )
                .await;
            }
        };

        check_member_capped(pre_mem_acc.clone(), "before-refresh".into()).await;
        let rot_resp =
            post_scoped_refresh(&client, &base, "/api/v1/tokens/refresh", &pre_mem_ref).await;
        assert_eq!(rot_resp.status(), StatusCode::OK);
        let rot: Value = rot_resp.json().await.unwrap();
        assert_eq!(rot["role"], "member");
        let rot_acc = rot["access_token"].as_str().unwrap().to_string();
        check_member_capped(pre_mem_acc, "after-refresh-old".into()).await;
        check_member_capped(rot_acc.clone(), "after-refresh-new".into()).await;

        // Admin-minted Rw imps1 retains admin parity (and from_device_auth stays false).
        let adm_self = mint_member_pair(&client, &base, &adm_acc, "human:adm").await;
        assert_eq!(adm_self["role"], "admin");
        assert_eq!(
            client
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth(&adm_acc)
                .json(&json!({ "tables": [store_members_spec()] }))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        for (op_name, op) in [
            ("put-member", caller_member_put_op("human:admm1", "member")),
            ("reaction", reaction_put_op("rx-adm-ok")),
        ] {
            let resp = post_commit(&client, &base, &adm_acc, &spoofed_commit(vec![op])).await;
            assert_eq!(resp.status(), StatusCode::OK, "admin {op_name}");
            assert_eq!(prov_header(&resp).as_deref(), Some("request"));
        }
        for (label, tok) in [("admin-imps1", &adm_acc), ("member-imps1", &rot_acc)] {
            let sess = client
                .post(format!("{base}/api/auth/session"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            assert_eq!(sess.status(), StatusCode::FORBIDDEN, "{label} /api/auth/session");
        }

        // Guest imps1 stays guest/ro and cannot mint child tokens after promotion to member/owner.
        let guest_pair = mint_member_pair(&client, &base, "tok-founder", "human:g1").await;
        assert_eq!((&guest_pair["role"], &guest_pair["mode"]), (&json!("guest"), &json!("ro")));
        let mut guest_acc = guest_pair["access_token"].as_str().unwrap().to_string();
        let mut guest_ref = guest_pair["refresh_token"].as_str().unwrap().to_string();
        let orig_guest_acc = guest_acc.clone();
        for (target_role, endpoint) in [
            ("member", "/api/v1/tokens/refresh"),
            ("owner", "/api/auth/token"),
        ] {
            seed_member_raw(&fb.inner, "human:g1", target_role, "active");
            let before_cnt = list_tokens(&client, &base, "tok-founder").await.len();
            for (phase, tok) in [("pre-orig", &orig_guest_acc), ("pre-cur", &guest_acc)] {
                let ch = client
                    .post(format!("{base}/api/v1/tokens/child"))
                    .bearer_auth(tok)
                    .json(&json!({ "agent_principal": "agent:g1--w1", "mode": "ro" }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(ch.status(), StatusCode::FORBIDDEN, "guest->{target_role} {phase}");
            }
            assert_eq!(list_tokens(&client, &base, "tok-founder").await.len(), before_cnt);

            let r = post_scoped_refresh(&client, &base, endpoint, &guest_ref).await;
            assert_eq!(r.status(), StatusCode::OK, "guest->{target_role} refresh");
            let rj: Value = r.json().await.unwrap();
            assert_eq!(rj["role"], "guest", "guest->{target_role} role");
            assert_eq!(rj["mode"], "ro", "guest->{target_role} mode");
            guest_acc = rj["access_token"].as_str().unwrap().to_string();
            guest_ref = rj["refresh_token"].as_str().unwrap().to_string();

            let after_ref_cnt = list_tokens(&client, &base, "tok-founder").await.len();
            for (phase, tok) in [("post-orig", &orig_guest_acc), ("post-new", &guest_acc)] {
                let ch = client
                    .post(format!("{base}/api/v1/tokens/child"))
                    .bearer_auth(tok)
                    .json(&json!({ "agent_principal": "agent:g1--w1", "mode": "ro" }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(ch.status(), StatusCode::FORBIDDEN, "guest->{target_role} {phase}");
            }
            assert_eq!(list_tokens(&client, &base, "tok-founder").await.len(), after_ref_cnt);
        }

        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec3_demotion_ratchet_repromotion_invalid_stored_role_and_single_user_parity() {
        let client = http_client();
        let auth_dir = tempfile::tempdir().unwrap();
        let db_path = auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:founder", "owner", "active");
        seed_member_raw(&fb.inner, "human:alice", "owner", "active");
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);

        let (handle, _, uid) = spawn_custom_server(
            store,
            Arc::clone(&clock),
            SpawnOpts {
                auth_dir: Some(auth_dir.path()),
                device_auth: None,
                push: false,
                grants: &[("tok-founder", "human:founder", AuthScope::Owner)],
            },
        )
        .await;
        let base = handle.base_url();

        // owner -> admin refresh drops old & new imps1 to Peer; re-promotion to owner stays admin.
        let own = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
        let own_old = own["access_token"].as_str().unwrap().to_string();
        let own_fam = own["family_id"].as_str().unwrap().to_string();
        seed_member_raw(&fb.inner, "human:alice", "admin", "active");
        let dem: Value = post_scoped_refresh(
            &client,
            &base,
            "/api/v1/tokens/refresh",
            own["refresh_token"].as_str().unwrap(),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!((&dem["role"], &dem["mode"]), (&json!("admin"), &json!("rw")));
        let dem_acc = dem["access_token"].as_str().unwrap().to_string();
        seed_member_raw(&fb.inner, "human:alice", "owner", "active");
        let rep: Value = post_scoped_refresh(
            &client,
            &base,
            "/api/auth/token",
            dem["refresh_token"].as_str().unwrap(),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!((&rep["role"], &rep["mode"]), (&json!("admin"), &json!("rw")));
        let rep_acc = rep["access_token"].as_str().unwrap().to_string();
        for (label, tok) in [("old", &own_old), ("dem", &dem_acc), ("rep", &rep_acc)] {
            let st: Value = client
                .get(format!("{base}/api/auth/status"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(st["scope"], "peer", "owner->admin->owner {label}: {st}");
            assert_eq!(
                client
                    .get(format!("{base}/api/v1/audit/export"))
                    .bearer_auth(tok)
                    .header(STORE_UID_HEADER, &uid)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "owner->admin->owner {label}"
            );
        }
        assert_eq!(family_in_db(&read_json_file(&db_path), &uid, &own_fam)["role"], "admin");

        // owner/member -> guest drops family to guest/ro, invalidates impc1, and keeps old imps1 ro.
        for start in ["owner", "member"] {
            seed_member_raw(&fb.inner, "human:alice", start, "active");
            let p = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
            let p_acc = p["access_token"].as_str().unwrap().to_string();
            let p_fam = p["family_id"].as_str().unwrap().to_string();
            let ch: Value = client
                .post(format!("{base}/api/v1/tokens/child"))
                .bearer_auth(&p_acc)
                .json(&json!({ "agent_principal": "agent:alice--dem", "mode": "rw" }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            let ch_acc = ch["access_token"].as_str().unwrap().to_string();
            seed_member_raw(&fb.inner, "human:alice", "guest", "active");
            let rg: Value = post_scoped_refresh(
                &client,
                &base,
                "/api/v1/tokens/refresh",
                p["refresh_token"].as_str().unwrap(),
            )
            .await
            .json()
            .await
            .unwrap();
            assert_eq!((&rg["role"], &rg["mode"]), (&json!("guest"), &json!("ro")), "{start}");
            let db = read_json_file(&db_path);
            let fam = family_in_db(&db, &uid, &p_fam);
            assert_eq!((&fam["role"], &fam["mode"]), (&json!("guest"), &json!("ro")), "{start}");

            // Even after live re-promotion to owner, old imps1 stays read_only and impc1 stays 403.
            seed_member_raw(&fb.inner, "human:alice", "owner", "active");
            let st: Value = client
                .get(format!("{base}/api/auth/status"))
                .bearer_auth(&p_acc)
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(st["scope"], "read_only", "{start}->guest old imps1: {st}");
            assert_eq!(
                post_commit(
                    &client,
                    &base,
                    &p_acc,
                    &spoofed_commit(vec![note_put_op(&format!("note:ec3-{start}"))]),
                )
                .await
                .status(),
                StatusCode::FORBIDDEN,
                "{start}->guest old imps1 write"
            );
            assert_eq!(
                client
                    .get(format!("{base}/api/auth/status"))
                    .bearer_auth(&ch_acc)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN,
                "{start}->guest child invalidated"
            );
        }

        // Tampered stored fam.role revokes with "invalid_member_role" even when live role is owner.
        seed_member_raw(&fb.inner, "human:alice", "owner", "active");
        let tampered = mint_member_pair(&client, &base, "tok-founder", "human:alice").await;
        let t_fam = tampered["family_id"].as_str().unwrap().to_string();
        let t_tok = tampered["token_id"].as_str().unwrap().to_string();
        let mut db = read_json_file(&db_path);
        db["families"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|f| f["store_uid"] == uid && f["family_id"] == t_fam)
            .unwrap()["role"] = json!("superadmin");
        std::fs::write(&db_path, serde_json::to_vec(&db).unwrap()).unwrap();
        let bad_resp = post_scoped_refresh(
            &client,
            &base,
            "/api/v1/tokens/refresh",
            tampered["refresh_token"].as_str().unwrap(),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::FORBIDDEN);
        let db_after = read_json_file(&db_path);
        let fam_after = family_in_db(&db_after, &uid, &t_fam);
        assert!(fam_after["revoked_at_ms"].is_number());
        assert_eq!(fam_after["revoke_reason"], "invalid_member_role");
        assert!(token_revoked_in_db(&db_after, &uid, &t_tok));
        handle.shutdown().await.unwrap();

        // SingleUser (!has_members) refresh parity for owner and member families.
        let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
        let (su_handle, _, _) = spawn_custom_server_with_mu(
            su_store,
            clock,
            false,
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &[("tok-founder", "human:founder", AuthScope::Owner)],
            },
        )
        .await;
        let su_base = su_handle.base_url();
        for (who, exp_role) in [("human:founder", "owner"), ("human:alice", "member")] {
            let p = mint_member_pair(&client, &su_base, "tok-founder", who).await;
            assert_eq!(p["role"], exp_role);
            let r = post_scoped_refresh(
                &client,
                &su_base,
                "/api/v1/tokens/refresh",
                p["refresh_token"].as_str().unwrap(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::OK, "SingleUser {who}");
            let rj: Value = r.json().await.unwrap();
            assert_eq!((&rj["role"], &rj["mode"]), (&json!(exp_role), &json!("rw")));
        }
        su_handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec4_handle_mint_token_admin_to_owner_self_promotion_toctou() {
        let client = http_client();
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let fb = FaultBackend::new();
        seed_member_raw(&fb.inner, "human:founder", "owner", "active");
        seed_member_raw(&fb.inner, "human:adm", "admin", "active");
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);

        let (handle, _, _) = spawn_custom_server(
            store,
            Arc::clone(&clock),
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &[
                    ("tok-founder", "human:founder", AuthScope::Owner),
                    ("tok-adm", "human:adm", AuthScope::Peer),
                ],
            },
        )
        .await;
        let base = handle.base_url();

        // Steady-state admin self-mint and owner self-mint stay 200.
        let adm_ok = mint_member_pair(&client, &base, "tok-adm", "human:adm").await;
        assert_eq!(adm_ok["role"], "admin");
        let own_ok = mint_member_pair(&client, &base, "tok-founder", "human:founder").await;
        assert_eq!(own_ok["role"], "owner");
        let before = list_tokens(&client, &base, "tok-founder").await;

        // Read 1: auth middleware; read 2: require_active_owner_or_admin; read 3: target lookup.
        fb.with_faults(|st| {
            st.member_get_counts.clear();
            st.after_member_get_nth = Some((
                "human:adm".into(),
                2,
                Box::new(|inner| seed_member_raw(inner, "human:adm", "owner", "active")),
            ));
        });
        let resp = client
            .post(format!("{base}/api/v1/tokens"))
            .bearer_auth("tok-adm")
            .json(&json!({ "principal": "human:adm", "mode": "rw" }))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        let (fired, reads) = fb.with_faults(|st| {
            (
                st.after_member_get_nth.is_none(),
                st.member_get_counts.get("human:adm").copied().unwrap_or(0),
            )
        });
        assert!(fired, "2nd TableGet hook must fire");
        assert_eq!(reads, 3, "expected middleware + caller + target TableGet reads");
        assert_eq!(status, StatusCode::FORBIDDEN, "TOCTOU self-mint: {body}");
        assert_eq!(
            body["error"],
            "admin cannot mint tokens for owner or another admin"
        );
        assert_eq!(list_tokens(&client, &base, "tok-founder").await, before);
        handle.shutdown().await.unwrap();

        // Unseeded SingleUser owner bootstrap self-mint stays 200.
        let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
        let (su_handle, _, _) = spawn_custom_server_with_mu(
            su_store,
            clock,
            false,
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &[("tok-founder", "human:founder", AuthScope::Owner)],
            },
        )
        .await;
        let su_self =
            mint_member_pair(&client, &su_handle.base_url(), "tok-founder", "human:founder").await;
        assert_eq!(su_self["role"], "owner");
        su_handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec5_single_user_agent_owner_grant_cannot_list_or_revoke_foreign_tokens() {
        let client = http_client();
        let clock = Arc::new(AtomicI64::new(epoch_now_ms()));
        let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
        su_store.seed_owner("human:owner").unwrap();
        su_store.seed_owner("human:alice").unwrap();
        su_store.seed_owner("human:bob").unwrap();
        let (handle, _, _) = spawn_custom_server_with_mu(
            su_store,
            clock,
            false,
            SpawnOpts {
                auth_dir: None,
                device_auth: None,
                push: false,
                grants: &[
                    ("tok-owner", "human:owner", AuthScope::Owner),
                    ("tok-alice", "human:alice", AuthScope::Peer),
                    ("tok-agent-w1", "agent:w1", AuthScope::Owner),
                    ("tok-agent-self", "agent:alice--w1", AuthScope::Owner),
                ],
            },
        )
        .await;
        let base = handle.base_url();

        let alice_tok = mint_member_pair(&client, &base, "tok-owner", "human:alice").await;
        let alice_id = alice_tok["token_id"].as_str().unwrap().to_string();
        let bob_tok = mint_member_pair(&client, &base, "tok-owner", "human:bob").await;
        let bob_id = bob_tok["token_id"].as_str().unwrap().to_string();
        let child: Value = client
            .post(format!("{base}/api/v1/tokens/child"))
            .bearer_auth("tok-alice")
            .json(&json!({ "agent_principal": "agent:alice--w1", "mode": "rw" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let child_id = child["token_id"].as_str().unwrap().to_string();

        // agent:w1 with AuthScope::Owner sees zero foreign tokens and gets 403 deleting them.
        assert_eq!(list_tokens(&client, &base, "tok-agent-w1").await, Vec::<Value>::new());
        for foreign in [&alice_id, &bob_id, &child_id] {
            let del = client
                .delete(format!("{base}/api/v1/tokens/{foreign}"))
                .bearer_auth("tok-agent-w1")
                .send()
                .await
                .unwrap();
            assert_eq!(del.status(), StatusCode::FORBIDDEN, "agent:w1 delete {foreign}");
        }

        // is_self still works for an agent's own token (and human's own token), not foreign ones.
        let own_agent_list = list_tokens(&client, &base, "tok-agent-self").await;
        assert_eq!(own_agent_list.len(), 1);
        assert_eq!(own_agent_list[0]["token_id"], child_id);
        assert_eq!(
            client
                .delete(format!("{base}/api/v1/tokens/{alice_id}"))
                .bearer_auth("tok-agent-self")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            client
                .delete(format!("{base}/api/v1/tokens/{child_id}"))
                .bearer_auth("tok-agent-self")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            client
                .delete(format!("{base}/api/v1/tokens/{alice_id}"))
                .bearer_auth("tok-alice")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );

        // Human Owner still lists and revokes all tokens in SingleUser.
        let all = list_tokens(&client, &base, "tok-owner").await;
        let ids: HashSet<&str> = all.iter().map(|t| t["token_id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            HashSet::from([alice_id.as_str(), bob_id.as_str(), child_id.as_str()])
        );
        assert!(all
            .iter()
            .find(|t| t["token_id"] == bob_id)
            .unwrap()["revoked_at_ms"]
            .is_null());
        let del_bob = client
            .delete(format!("{base}/api/v1/tokens/{bob_id}"))
            .bearer_auth("tok-owner")
            .send()
            .await
            .unwrap();
        assert_eq!(del_bob.status(), StatusCode::OK);
        let del_body: Value = del_bob.json().await.unwrap();
        assert_eq!(del_body["revoked_count"], 1);

        handle.shutdown().await.unwrap();
    }
}

//! Offline `DeviceAuthStore` integration tests (pairing, scope separation, refresh rotation,
//! `0600` permissions, `push_subscriptions` round-trip & revocation pruning, and `auth_dir`
//! isolation). Live `/api/auth/*` HTTP & SSE revocation are tested in
//! `packages/store_http/tests/device_auth_test.rs`.

use impromptu_ui::device_auth::{
    DeviceAuthStore, DeviceScope, PairExchangeInput, PairStartInput,
};
use impromptu_ui::validate_auth_dir_outside_stores;
use serde_json::{json, Value};
use std::net::IpAddr;

#[test]
fn offline_pairing_scopes_refresh_permissions_and_push_subscription_pruning() {
    let tmp = tempfile::tempdir().unwrap();
    let store_dir = tmp.path().join("store");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&store_dir).unwrap();
    std::fs::create_dir_all(&auth_dir).unwrap();
    let db = store_dir.join("store.db");
    assert!(validate_auth_dir_outside_stores(&store_dir.join("auth"), [db.as_path()]).is_err());
    assert!(validate_auth_dir_outside_stores(&auth_dir, [db.as_path()]).is_ok());

    let store = DeviceAuthStore::open(&auth_dir).expect("open DeviceAuthStore");
    let ip: IpAddr = "127.0.0.1".parse().unwrap();
    let inst = "inst_test_0123456789abcdef";

    let offer_owner = store
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::Owner,
            label: Some("Phone".into()),
            ttl_secs: 300,
            base_url: Some("https://box.tail1234.ts.net".into()),
            instance_id: inst.into(),
        })
        .unwrap();
    let tok_owner = store
        .exchange_pairing(
            PairExchangeInput { code: offer_owner.code, ..Default::default() },
            ip,
            inst,
        )
        .unwrap();

    let offer_ro = store
        .start_pairing(PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::ReadOnly,
            label: Some("Tablet".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: inst.into(),
        })
        .unwrap();
    let tok_ro = store
        .exchange_pairing(
            PairExchangeInput { code: offer_ro.code, ..Default::default() },
            ip,
            inst,
        )
        .unwrap();

    let auth_ro = store.authenticate_access_token(&tok_ro.access_token).expect("ro auth");
    assert!(auth_ro.has_scope(DeviceScope::ReadOnly));
    assert!(!auth_ro.has_scope(DeviceScope::Owner));
    let auth_owner = store.authenticate_access_token(&tok_owner.access_token).expect("owner auth");
    assert!(auth_owner.has_scope(DeviceScope::Owner));
    assert!(store.is_auth_still_valid(&auth_owner));

    let rotated = store.refresh_token(&tok_owner.refresh_token, ip, inst).unwrap();
    assert_ne!(rotated.refresh_token, tok_owner.refresh_token);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(store.db_path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "devices.db must be 0600");
    }

    // Preserve opaque `push_subscriptions` written by `store_http`, pruning only the revoked device.
    let mut raw: Value = serde_json::from_slice(&std::fs::read(store.db_path()).unwrap()).unwrap();
    raw["push_subscriptions"] = json!([
        {"id": "sub-owner", "device_id": tok_owner.device_id, "endpoint": "https://push.example/1"},
        {"id": "sub-ro", "device_id": tok_ro.device_id, "endpoint": "https://push.example/2", "extra": 42}
    ]);
    std::fs::write(store.db_path(), serde_json::to_vec(&raw).unwrap()).unwrap();

    let reopened = DeviceAuthStore::open(&auth_dir).expect("reopen");
    reopened.revoke_device(&tok_owner.device_id).unwrap();
    assert!(!reopened.is_auth_still_valid(&auth_owner));
    assert!(reopened.authenticate_access_token(&tok_ro.access_token).is_some());

    let after: Value = serde_json::from_slice(&std::fs::read(store.db_path()).unwrap()).unwrap();
    let subs = after["push_subscriptions"].as_array().expect("push_subscriptions preserved");
    assert_eq!(subs.len(), 1);
    assert_eq!(subs[0]["id"], json!("sub-ro"));
    assert_eq!(subs[0]["extra"], json!(42));
}

use super::*;
use std::net::Ipv4Addr;

fn mk_store() -> (tempfile::TempDir, DeviceAuthStore) {
    let tmp = tempfile::tempdir().unwrap();
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir(&auth_dir).unwrap();
    let store = DeviceAuthStore::open(&auth_dir).unwrap();
    (tmp, store)
}

fn pair_input(scope: DeviceScope, ttl_secs: u64) -> PairStartInput {
    PairStartInput {
        principal: "human:owner".into(),
        scope,
        label: Some("Phone".into()),
        ttl_secs,
        base_url: Some("https://lab.example.com/imp".into()),
        instance_id: "inst_0123456789abcdef0123456789abcdef".into(),
    }
}

fn ip(octet: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(203, 0, 113, octet))
}

#[test]
fn crockford_normalization_and_permissions_and_no_plaintext_on_disk() {
    assert_eq!(
        normalize_crockford_short_code(" k7m4-p9q2 ").as_deref(),
        Some("K7M4P9Q2")
    );
    assert_eq!(
        normalize_crockford_short_code("oil0-1234").as_deref(),
        Some("01101234")
    );
    assert!(normalize_crockford_short_code("K7M4-P9QU").is_none());
    assert!(normalize_crockford_short_code("K7M4-P9Q").is_none());
    assert!(normalize_crockford_short_code("K7M4-P9Q22").is_none());

    let (tmp, store) = mk_store();
    let t0 = 1_700_000_000_000i64;
    let offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    assert_eq!(offer.code.len(), 9);
    assert_eq!(offer.code.as_bytes()[4], b'-');
    let uri = offer.qr_uri.as_deref().unwrap();
    assert!(uri.starts_with(
        "impromptu://pair?v=1&url=https%3A%2F%2Flab.example.com%2Fimp&code="
    ));
    assert!(uri.ends_with("&iid=inst_0123456789abcdef0123456789abcdef"));

    // Debug representations never leak secrets.
    assert!(!format!("{offer:?}").contains(&offer.code));
    assert!(!format!("{offer:?}").contains(&offer.qr_code));

    // On-disk devices.db contains zero plaintext pairing codes.
    let disk_before = std::fs::read_to_string(store.db_path()).unwrap();
    assert!(!disk_before.contains(&offer.code));
    assert!(!disk_before.contains(&offer.code.replace('-', "")));
    assert!(!disk_before.contains(&offer.qr_code));

    // Redeem using lowercase hyphenless Crockford short code.
    let tokens = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.code.replace('-', "").to_ascii_lowercase(),
                device_label: Some("My iPhone".into()),
                platform: Some("ios".into()),
                app_version: Some("1.0.0".into()),
            },
            ip(1),
            "inst_0123456789abcdef0123456789abcdef",
            t0 + 100,
        )
        .unwrap();
    let sess = store.create_session_at(&tokens.device_id, t0 + 200).unwrap();
    assert!(!format!("{tokens:?}").contains(&tokens.access_token));
    assert!(!format!("{tokens:?}").contains(&tokens.refresh_token));
    assert!(!format!("{sess:?}").contains(&sess.session_token));

    // Neither the short code nor the QR code can be redeemed a second time.
    let err = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code.clone(),
                ..Default::default()
            },
            ip(2),
            "inst_0123456789abcdef0123456789abcdef",
            t0 + 300,
        )
        .unwrap_err();
    assert_eq!(err, DeviceAuthError::Unauthorized("pairing code already used"));

    // Disk holds zero plaintext tokens/sessions and enforces 0700/0600 modes.
    let disk_after = std::fs::read_to_string(store.db_path()).unwrap();
    for secret in [&tokens.access_token, &tokens.refresh_token, &sess.session_token] {
        assert!(!disk_after.contains(secret));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let auth_dir = tmp.path().join("auth");
        assert_eq!(
            std::fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(store.db_path()).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(auth_dir.join(DEVICES_LOCK_FILENAME))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        // Symlinked and corrupt devices.db fail closed.
        let sym_dir = tmp.path().join("sym_auth");
        std::fs::create_dir(&sym_dir).unwrap();
        symlink(store.db_path(), sym_dir.join(DEVICES_DB_FILENAME)).unwrap();
        assert!(DeviceAuthStore::open(&sym_dir).is_err());

        let bad_dir = tmp.path().join("bad_auth");
        std::fs::create_dir(&bad_dir).unwrap();
        std::fs::write(bad_dir.join(DEVICES_DB_FILENAME), "{not-json").unwrap();
        assert!(DeviceAuthStore::open(&bad_dir).is_err());

        let ver_dir = tmp.path().join("ver_auth");
        std::fs::create_dir(&ver_dir).unwrap();
        std::fs::write(ver_dir.join(DEVICES_DB_FILENAME), r#"{"version":99}"#).unwrap();
        assert!(DeviceAuthStore::open(&ver_dir).is_err());
    }
}

#[test]
fn pairing_ttl_five_attempt_burn_and_exponential_backoff() {
    let (_tmp, store) = mk_store();
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = 1_700_000_000_000i64;

    // Invalid TTLs rejected.
    assert!(matches!(
        store.start_pairing_at(pair_input(DeviceScope::Owner, 0), t0),
        Err(DeviceAuthError::BadRequest(_))
    ));
    assert!(matches!(
        store.start_pairing_at(pair_input(DeviceScope::Owner, 3601), t0),
        Err(DeviceAuthError::BadRequest(_))
    ));

    // Expiry at exact TTL boundary.
    let exp_offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let exp_err = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: exp_offer.code.clone(),
                ..Default::default()
            },
            ip(10),
            iid,
            t0 + 300_000,
        )
        .unwrap_err();
    assert_eq!(exp_err, DeviceAuthError::Unauthorized("pairing code expired"));

    // 5 failed attempts burn the active pairing code (both short code and QR secret).
    let t1 = t0 + 400_000;
    let burn_offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t1)
        .unwrap();
    let wrong = if burn_offer.code == "0000-0000" {
        "1111-1111"
    } else {
        "0000-0000"
    };
    for i in 0..5u8 {
        let err = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: wrong.into(),
                    ..Default::default()
                },
                ip(20 + i),
                iid,
                t1 + i as i64,
            )
            .unwrap_err();
        assert!(matches!(err, DeviceAuthError::Unauthorized(_)));
    }
    let burned = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: burn_offer.code.clone(),
                ..Default::default()
            },
            ip(30),
            iid,
            t1 + 10,
        )
        .unwrap_err();
    assert_eq!(
        burned,
        DeviceAuthError::Unauthorized("pairing code burned after too many failed attempts")
    );
    let burned_qr = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: burn_offer.qr_code,
                ..Default::default()
            },
            ip(31),
            iid,
            t1 + 11,
        )
        .unwrap_err();
    assert_eq!(
        burned_qr,
        DeviceAuthError::Unauthorized("pairing code burned after too many failed attempts")
    );

    // Per-IP exponential backoff: 1s -> 2s -> 4s -> 8s.
    let attacker = ip(99);
    let mut now = t1 + 1_000;
    for expected_secs in [1u64, 2, 4, 8] {
        let r = store.exchange_pairing_at(
            PairExchangeInput {
                code: "ZZZZ-ZZZZ".into(),
                ..Default::default()
            },
            attacker,
            iid,
            now,
        );
        assert!(matches!(r, Err(DeviceAuthError::Unauthorized(_))));
        let blocked = store
            .exchange_pairing_at(
                PairExchangeInput {
                    code: "ZZZZ-ZZZZ".into(),
                    ..Default::default()
                },
                attacker,
                iid,
                now + 100,
            )
            .unwrap_err();
        assert_eq!(
            blocked,
            DeviceAuthError::RateLimited {
                retry_after_secs: expected_secs,
                message: "too many pairing attempts; retry later",
            }
        );
        now += (expected_secs as i64) * 1000;
    }
}

#[test]
fn refresh_rotation_grace_window_replay_revocation_and_expiry() {
    let (tmp, store) = mk_store();
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = 1_700_000_000_000i64;
    let offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let p0 = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code,
                ..Default::default()
            },
            ip(1),
            iid,
            t0,
        )
        .unwrap();
    let s0 = store.create_session_at(&p0.device_id, t0).unwrap();

    // Access & session tokens expire at exact 900s boundary.
    assert!(store
        .authenticate_access_token_at(&p0.access_token, t0 + 899_999)
        .is_some());
    assert!(store
        .authenticate_access_token_at(&p0.access_token, t0 + 900_000)
        .is_none());
    assert!(store
        .authenticate_session_token_at(&s0.session_token, t0 + 899_999)
        .is_some());
    assert!(store
        .authenticate_session_token_at(&s0.session_token, t0 + 900_000)
        .is_none());

    // Cross-kind tokens never authenticate.
    assert!(store
        .authenticate_access_token_at(&p0.refresh_token, t0 + 1)
        .is_none());
    assert!(store
        .authenticate_access_token_at(&s0.session_token, t0 + 1)
        .is_none());
    assert!(store
        .authenticate_session_token_at(&p0.access_token, t0 + 1)
        .is_none());

    // Rotate R0 -> R1 at t0 + 1000.
    let t_rot = t0 + 1_000;
    let p1 = store
        .refresh_token_at(&p0.refresh_token, ip(1), iid, t_rot)
        .unwrap();
    assert_ne!(p1.access_token, p0.access_token);
    assert_ne!(p1.refresh_token, p0.refresh_token);
    assert!(store
        .authenticate_access_token_at(&p0.access_token, t_rot + 1)
        .is_none());
    let auth1 = store
        .authenticate_access_token_at(&p1.access_token, t_rot + 1)
        .unwrap();
    let sess_auth = store
        .authenticate_session_token_at(&s0.session_token, t_rot + 1)
        .unwrap();

    // Grace window is in-memory only (not persisted in devices.db).
    let disk = std::fs::read_to_string(store.db_path()).unwrap();
    assert!(!disk.contains(&p1.access_token));
    assert!(!disk.contains(&p1.refresh_token));

    // Replaying R0 at +9_999ms returns the exact same (A1, R1) idempotently.
    let p1_retry = store
        .refresh_token_at(&p0.refresh_token, ip(1), iid, t_rot + 9_999)
        .unwrap();
    assert_eq!(p1_retry.access_token, p1.access_token);
    assert_eq!(p1_retry.refresh_token, p1.refresh_token);

    // Replaying R0 at +10_000ms (outside grace window) revokes the entire device immediately.
    let gen_before = store.revocation_gen();
    let replay_err = store
        .refresh_token_at(&p0.refresh_token, ip(1), iid, t_rot + 10_000)
        .unwrap_err();
    assert!(matches!(replay_err, DeviceAuthError::Unauthorized(_)));
    assert!(store.revocation_gen() > gen_before);
    assert!(auth1.is_cancelled());
    assert!(sess_auth.is_cancelled());
    assert!(store
        .authenticate_access_token_at(&p1.access_token, t_rot + 10_001)
        .is_none());
    assert!(store
        .authenticate_session_token_at(&s0.session_token, t_rot + 10_001)
        .is_none());
    assert!(matches!(
        store.refresh_token_at(&p1.refresh_token, ip(1), iid, t_rot + 10_001),
        Err(DeviceAuthError::Unauthorized(_))
    ));

    // Refresh token expiry (30d) and cross-instance reload.
    let offer2 = store
        .start_pairing_at(pair_input(DeviceScope::ReadOnly, 300), t0)
        .unwrap();
    let p2 = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer2.code,
                ..Default::default()
            },
            ip(2),
            iid,
            t0,
        )
        .unwrap();
    let expired_rt = store
        .refresh_token_at(
            &p2.refresh_token,
            ip(2),
            iid,
            t0 + (REFRESH_TOKEN_TTL_SECS as i64) * 1000,
        )
        .unwrap_err();
    assert_eq!(
        expired_rt,
        DeviceAuthError::Unauthorized("refresh token expired")
    );

    // External handle revoking device 2 is observed immediately by the first store.
    let auth2 = store
        .authenticate_access_token_at(&p2.access_token, t0 + 500)
        .unwrap();
    let external = DeviceAuthStore::open(&tmp.path().join("auth")).unwrap();
    assert!(!external
        .revoke_device_at(&p2.device_id, t0 + 600)
        .unwrap()
        .already_revoked);
    assert!(store
        .authenticate_access_token_at(&p2.access_token, t0 + 700)
        .is_none());
    assert!(auth2.is_cancelled());
}

#[test]
fn replaying_older_than_previous_refresh_token_within_grace_revokes_device() {
    let (_tmp, store) = mk_store();
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = 1_700_000_000_000i64;
    let offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let p0 = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.code,
                ..Default::default()
            },
            ip(1),
            iid,
            t0,
        )
        .unwrap();
    let p1 = store
        .refresh_token_at(&p0.refresh_token, ip(1), iid, t0 + 1_000)
        .unwrap();
    let p2 = store
        .refresh_token_at(&p1.refresh_token, ip(1), iid, t0 + 2_000)
        .unwrap();
    // R0 is no longer the immediately preceding token, even though only 3s elapsed.
    assert!(matches!(
        store.refresh_token_at(&p0.refresh_token, ip(1), iid, t0 + 3_000),
        Err(DeviceAuthError::Unauthorized(_))
    ));
    assert!(store
        .authenticate_access_token_at(&p2.access_token, t0 + 3_001)
        .is_none());
}

#[test]
fn pairing_status_tracks_lifecycle_across_disk_reload_and_preserves_extra_db_keys() {
    let (tmp, store_a) = mk_store();
    let auth_dir = tmp.path().join("auth");
    let store_b = DeviceAuthStore::open(&auth_dir).unwrap();
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = 1_700_000_000_000i64;

    // Unknown pairing ID -> NotFound.
    let missing = store_a.pairing_status_at("pair_missing", t0).unwrap();
    assert_eq!(missing.state, PairingState::NotFound);
    assert_eq!(missing.expires_at_ms, None);
    assert_eq!(missing.consumed_at_ms, None);

    // Inject sibling store_http top-level keys + future key and confirm lossless round-trip.
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let mut raw_val: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&db_path).unwrap()).unwrap();
    raw_val["cloud_bootstrap"] = serde_json::json!({
        "pairing_id": "pair_cloud_1",
        "token_hash": "deadbeef",
        "expires_at_ms": t0 + 900_000,
    });
    raw_val["cloud_bootstrap_audit"] = serde_json::json!([{"source_ip_prefix": "203.0.113.0/24"}]);
    raw_val["future_store_http_key"] = serde_json::json!({"v": 2});
    std::fs::write(&db_path, serde_json::to_string_pretty(&raw_val).unwrap()).unwrap();

    // Pending -> Consumed observed by a separate handle after atomic rename.
    let offer = store_a
        .start_pairing_at(pair_input(DeviceScope::Owner, 60), t0)
        .unwrap();
    let after_write: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&db_path).unwrap()).unwrap();
    assert_eq!(after_write["cloud_bootstrap"], raw_val["cloud_bootstrap"]);
    assert_eq!(
        after_write["cloud_bootstrap_audit"],
        raw_val["cloud_bootstrap_audit"]
    );
    assert_eq!(
        after_write["future_store_http_key"],
        raw_val["future_store_http_key"]
    );

    let pending = store_a.pairing_status_at(&offer.pairing_id, t0 + 100).unwrap();
    assert_eq!(pending.state, PairingState::Pending);
    assert_eq!(pending.expires_at_ms, Some(t0 + 60_000));
    assert_eq!(pending.consumed_at_ms, None);

    store_b
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code.clone(),
                device_label: Some("iPhone".into()),
                platform: Some("ios".into()),
                ..Default::default()
            },
            ip(2),
            iid,
            t0 + 5_000,
        )
        .unwrap();

    // store_a must reload the atomically renamed devices.db and see Consumed + new device.
    let consumed = store_a.pairing_status_at(&offer.pairing_id, t0 + 6_000).unwrap();
    assert_eq!(consumed.state, PairingState::Consumed);
    assert_eq!(consumed.consumed_at_ms, Some(t0 + 5_000));
    let devices = store_a.list_devices(None).unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].created_at_ms, t0 + 5_000);

    // Replay stays rejected and leaves status Consumed.
    assert!(matches!(
        store_b.exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code,
                ..Default::default()
            },
            ip(2),
            iid,
            t0 + 7_000,
        ),
        Err(DeviceAuthError::Unauthorized("pairing code already used"))
    ));

    // Expired offer -> Expired at exact boundary.
    let exp_offer = store_a
        .start_pairing_at(pair_input(DeviceScope::ReadOnly, 10), t0)
        .unwrap();
    assert_eq!(
        store_a.pairing_status_at(&exp_offer.pairing_id, t0 + 9_999).unwrap().state,
        PairingState::Pending
    );
    assert_eq!(
        store_a.pairing_status_at(&exp_offer.pairing_id, t0 + 10_000).unwrap().state,
        PairingState::Expired
    );

    // Burned offer after MAX_PAIR_FAILED_ATTEMPTS bad guesses -> Burned.
    let burn_offer = store_a
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0 + 20_000)
        .unwrap();
    for i in 0..MAX_PAIR_FAILED_ATTEMPTS {
        let _ = store_b.exchange_pairing_at(
            PairExchangeInput {
                code: "0000-0000".into(),
                ..Default::default()
            },
            ip(10 + i as u8),
            iid,
            t0 + 21_000 + i64::from(i),
        );
    }
    assert_eq!(
        store_a
            .pairing_status_at(&burn_offer.pairing_id, t0 + 22_000)
            .unwrap()
            .state,
        PairingState::Burned
    );
}

fn read_db_json(db_path: &Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(db_path).unwrap()).unwrap()
}

fn write_db_bytes_atomic(auth_dir: &Path, db_path: &Path, bytes: &[u8]) {
    let mut tmp = tempfile::NamedTempFile::new_in(auth_dir).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    tmp.write_all(bytes).unwrap();
    tmp.persist(db_path).unwrap();
}

fn write_db_json(auth_dir: &Path, db_path: &Path, val: &serde_json::Value) {
    let encoded = serde_json::to_vec_pretty(val).unwrap();
    write_db_bytes_atomic(auth_dir, db_path, &encoded);
}

fn find_device_json<'a>(db: &'a serde_json::Value, device_id: &str) -> &'a serde_json::Value {
    db["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == device_id)
        .unwrap_or_else(|| panic!("missing device {device_id}"))
}

fn session_hashes_for(db: &serde_json::Value, device_id: &str) -> Vec<String> {
    let mut hashes: Vec<String> = db["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["device_id"] == device_id)
        .map(|s| s["token_hash"].as_str().unwrap().to_string())
        .collect();
    hashes.sort();
    hashes
}

fn sample_extra_fields(tag: &str) -> serde_json::Map<String, serde_json::Value> {
    let val = serde_json::json!({
        format!("future_{tag}_str"): format!("value-{tag}"),
        format!("future_{tag}_int"): 42,
        format!("future_{tag}_neg"): -7,
        format!("future_{tag}_float"): 1.5,
        format!("future_{tag}_bool"): true,
        format!("future_{tag}_false"): false,
        format!("future_{tag}_null"): null,
        format!("future_{tag}_arr"): ["alpha", 2, false, {"k": tag}],
        format!("future_{tag}_obj"): {
            "nested": {"version": 3, "items": [1, "two"]},
            "enabled": true,
        },
    });
    match val {
        serde_json::Value::Object(map) => map,
        _ => unreachable!(),
    }
}

fn insert_extra_fields(
    target: &mut serde_json::Value,
    extras: &serde_json::Map<String, serde_json::Value>,
) {
    let obj = target.as_object_mut().unwrap();
    for (k, v) in extras {
        obj.insert(k.clone(), v.clone());
    }
}

fn assert_extra_fields(
    target: &serde_json::Value,
    extras: &serde_json::Map<String, serde_json::Value>,
) {
    let obj = target.as_object().unwrap();
    assert!(!obj.contains_key("extra"));
    for (k, v) in extras {
        assert_eq!(obj.get(k), Some(v), "mismatch for extra key {k}");
    }
}

fn sorted_keys(val: &serde_json::Value) -> Vec<&str> {
    let mut keys: Vec<&str> = val.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    keys
}

#[test]
fn offline_writes_preserve_sso_device_records_and_sessions() {
    let (tmp, store) = mk_store();
    let auth_dir = tmp.path().join("auth");
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = epoch_now_ms();
    let refresh_exp = t0 + (WEB_DEVICE_TTL_SECS as i64) * 1000;
    let session_exp = t0 + (SESSION_TTL_SECS as i64) * 1000;

    // Pair a sibling non-SSO device first so it can be refreshed and revoked.
    let sib_offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let sibling = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: sib_offer.qr_code,
                device_label: Some("Sibling Phone".into()),
                platform: Some("ios".into()),
                app_version: Some("1.0.0".into()),
            },
            ip(1),
            iid,
            t0 + 10,
        )
        .unwrap();

    // Seed a Tailscale Mode A Owner SSO record (empty refresh_token_hash, two active sessions)
    // and a ReadOnly SSO record alongside the sibling non-SSO device.
    let owner_sso_id = "dev_11111111111111111111111111111111";
    let ro_sso_id = "dev_22222222222222222222222222222222";
    let owner_web_tok = mint_b64url::<OPAQUE_TOKEN_BYTES>().unwrap();
    let owner_sess_tok = mint_b64url::<OPAQUE_TOKEN_BYTES>().unwrap();
    let ro_sess_tok = mint_b64url::<OPAQUE_TOKEN_BYTES>().unwrap();
    let owner_web_hash = hash_domain(DOMAIN_WEB_DEVICE, owner_web_tok.as_bytes());
    let owner_sess_hash = hash_domain(DOMAIN_SESSION, owner_sess_tok.as_bytes());
    let ro_sess_hash = hash_domain(DOMAIN_SESSION, ro_sess_tok.as_bytes());
    let ro_refresh_hash = hash_domain(DOMAIN_REFRESH, b"ro-sso-refresh-seed");
    let mut expected_owner_sessions = vec![owner_web_hash.clone(), owner_sess_hash.clone()];
    expected_owner_sessions.sort();
    let expected_ro_sessions = vec![ro_sess_hash.clone()];

    let mut raw = read_db_json(&db_path);
    raw["devices"].as_array_mut().unwrap().push(serde_json::json!({
        "device_id": owner_sso_id,
        "label": "Tailscale Owner",
        "platform": "web",
        "app_version": null,
        "tailscale_login": "alice@example.com",
        "principal": "human:owner",
        "scopes": ["owner"],
        "is_external_sso": true,
        "created_at_ms": t0,
        "last_seen_ms": t0,
        "refresh_token_hash": "",
        "refresh_expires_at_ms": refresh_exp,
        "retired_refresh_tokens": [],
        "revocation_gen": 1,
        "revoked_at_ms": null,
        "revoke_reason": null,
    }));
    raw["devices"].as_array_mut().unwrap().push(serde_json::json!({
        "device_id": ro_sso_id,
        "label": "OIDC Reader",
        "platform": "web",
        "app_version": "2.0.0",
        "tailscale_login": "viewer@example.com",
        "principal": "human:viewer",
        "scopes": ["read_only"],
        "is_external_sso": true,
        "created_at_ms": t0,
        "last_seen_ms": t0,
        "refresh_token_hash": ro_refresh_hash,
        "refresh_expires_at_ms": refresh_exp,
        "retired_refresh_tokens": [],
        "revocation_gen": 1,
        "revoked_at_ms": null,
        "revoke_reason": null,
    }));
    raw["sessions"].as_array_mut().unwrap().extend([
        serde_json::json!({
            "token_hash": owner_web_hash,
            "device_id": owner_sso_id,
            "created_at_ms": t0,
            "expires_at_ms": refresh_exp,
        }),
        serde_json::json!({
            "token_hash": owner_sess_hash,
            "device_id": owner_sso_id,
            "created_at_ms": t0,
            "expires_at_ms": session_exp,
        }),
        serde_json::json!({
            "token_hash": ro_sess_hash,
            "device_id": ro_sso_id,
            "created_at_ms": t0,
            "expires_at_ms": session_exp,
        }),
    ]);
    write_db_json(&auth_dir, &db_path, &raw);

    let assert_sso_state = |owner_revoked: bool, ro_revoked: bool| {
        let disk = read_db_json(&db_path);
        let owner = find_device_json(&disk, owner_sso_id);
        assert_eq!(owner.get("is_external_sso"), Some(&serde_json::Value::Bool(true)));
        assert_eq!(owner["tailscale_login"], "alice@example.com");
        assert_eq!(owner["refresh_token_hash"], "");
        assert_eq!(owner["scopes"], serde_json::json!(["owner"]));
        assert_eq!(owner["revoked_at_ms"].is_number(), owner_revoked);

        let ro = find_device_json(&disk, ro_sso_id);
        assert_eq!(ro.get("is_external_sso"), Some(&serde_json::Value::Bool(true)));
        assert_eq!(ro["tailscale_login"], "viewer@example.com");
        assert_eq!(ro["scopes"], serde_json::json!(["read_only"]));
        assert_eq!(ro["revoked_at_ms"].is_number(), ro_revoked);
        if ro_revoked {
            assert_eq!(ro["refresh_token_hash"], "");
            assert!(session_hashes_for(&disk, ro_sso_id).is_empty());
        } else {
            assert_eq!(ro["refresh_token_hash"], ro_refresh_hash);
            assert_eq!(session_hashes_for(&disk, ro_sso_id), expected_ro_sessions);
        }

        if owner_revoked {
            assert!(session_hashes_for(&disk, owner_sso_id).is_empty());
        } else {
            assert_eq!(session_hashes_for(&disk, owner_sso_id), expected_owner_sessions);
        }

        let sib = find_device_json(&disk, &sibling.device_id);
        assert!(!sib.as_object().unwrap().contains_key("is_external_sso"));
    };

    // 1. start_pairing_at
    let new_offer = store
        .start_pairing_at(pair_input(DeviceScope::ReadOnly, 300), t0 + 20)
        .unwrap();
    assert_sso_state(false, false);

    // 2. exchange_pairing_at
    let extra_paired = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: new_offer.qr_code,
                device_label: Some("Tablet".into()),
                ..Default::default()
            },
            ip(2),
            iid,
            t0 + 30,
        )
        .unwrap();
    assert_sso_state(false, false);

    // 3. refresh_token_at on the sibling non-SSO device
    let _rotated = store
        .refresh_token_at(&sibling.refresh_token, ip(1), iid, t0 + 40)
        .unwrap();
    assert_sso_state(false, false);

    // 4. revoke_device_at on the sibling non-SSO device
    assert!(!store
        .revoke_device_at(&sibling.device_id, t0 + 50)
        .unwrap()
        .already_revoked);
    assert_sso_state(false, false);

    // Reload via a fresh handle and confirm active SSO sessions still authenticate.
    let reopened = DeviceAuthStore::open(&auth_dir).unwrap();
    assert!(reopened.authenticate_web_device_token(&owner_web_tok).is_some());
    assert!(reopened.authenticate_session_token(&owner_sess_tok).is_some());
    assert!(reopened.authenticate_session_token(&ro_sess_tok).is_some());

    // 5. revoke_device_at on one SSO record (ReadOnly); Owner SSO sessions stay active.
    assert!(!reopened
        .revoke_device_at(ro_sso_id, t0 + 60)
        .unwrap()
        .already_revoked);
    assert_sso_state(false, true);
    assert!(reopened.authenticate_web_device_token(&owner_web_tok).is_some());
    assert!(reopened.authenticate_session_token(&owner_sess_tok).is_some());
    assert!(reopened.authenticate_session_token(&ro_sess_tok).is_none());

    // 6. revoke_all_devices (revokes owner_sso_id and extra_paired).
    let revoked_count = reopened.revoke_all_devices().unwrap();
    assert_eq!(revoked_count, 2);
    assert_sso_state(true, true);
    assert!(find_device_json(&read_db_json(&db_path), &extra_paired.device_id)["revoked_at_ms"]
        .is_number());

    // Reload again and rewrite once more so revoked SSO tombstones round-trip through open().
    let reopened_after = DeviceAuthStore::open(&auth_dir).unwrap();
    let summaries = reopened_after.list_devices(None).unwrap();
    let owner_summary = summaries.iter().find(|d| d.device_id == owner_sso_id).unwrap();
    assert_eq!(owner_summary.tailscale_login.as_deref(), Some("alice@example.com"));
    assert!(owner_summary.revoked_at_ms.is_some());
    let ro_summary = summaries.iter().find(|d| d.device_id == ro_sso_id).unwrap();
    assert_eq!(ro_summary.tailscale_login.as_deref(), Some("viewer@example.com"));
    assert!(ro_summary.revoked_at_ms.is_some());
    reopened_after
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), epoch_now_ms())
        .unwrap();
    assert_sso_state(true, true);
}

#[test]
fn nested_extra_fields_round_trip_and_device_summary_excludes_them() {
    let (tmp, store) = mk_store();
    let auth_dir = tmp.path().join("auth");
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = 1_700_000_000_000i64;

    let offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let p0 = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code,
                device_label: Some("Laptop".into()),
                platform: Some("linux".into()),
                app_version: Some("1.2.3".into()),
            },
            ip(1),
            iid,
            t0 + 10,
        )
        .unwrap();
    // Rotate once to populate retired_refresh_tokens and create a session + active pairing.
    let _p1 = store
        .refresh_token_at(&p0.refresh_token, ip(1), iid, t0 + 20)
        .unwrap();
    let _sess = store.create_session_at(&p0.device_id, t0 + 30).unwrap();
    let active_offer = store
        .start_pairing_at(pair_input(DeviceScope::ReadOnly, 300), t0 + 40)
        .unwrap();

    let db_extras = sample_extra_fields("db");
    let dev_extras = sample_extra_fields("device");
    let pairing_extras = sample_extra_fields("pairing");
    let retired_extras = sample_extra_fields("retired");
    let access_extras = sample_extra_fields("access");
    let session_extras = sample_extra_fields("session");

    let mut raw = read_db_json(&db_path);
    insert_extra_fields(&mut raw, &db_extras);
    let dev = &mut raw["devices"].as_array_mut().unwrap()[0];
    dev["is_external_sso"] = serde_json::Value::Bool(true);
    insert_extra_fields(dev, &dev_extras);
    let retired_hash = dev["retired_refresh_tokens"][0]["hash"]
        .as_str()
        .unwrap()
        .to_string();
    insert_extra_fields(
        &mut dev["retired_refresh_tokens"].as_array_mut().unwrap()[0],
        &retired_extras,
    );
    let pairing = raw["pairings"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|p| p["pairing_id"] == active_offer.pairing_id)
        .unwrap();
    insert_extra_fields(pairing, &pairing_extras);
    let access_hash = raw["access_tokens"][0]["token_hash"]
        .as_str()
        .unwrap()
        .to_string();
    insert_extra_fields(
        &mut raw["access_tokens"].as_array_mut().unwrap()[0],
        &access_extras,
    );
    let session_hash = raw["sessions"][0]["token_hash"]
        .as_str()
        .unwrap()
        .to_string();
    insert_extra_fields(
        &mut raw["sessions"].as_array_mut().unwrap()[0],
        &session_extras,
    );
    write_db_json(&auth_dir, &db_path, &raw);

    // Rewrite via the already-open handle, then reload and rewrite via a fresh handle.
    let probe_offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0 + 50)
        .unwrap();
    let reopened = DeviceAuthStore::open(&auth_dir).unwrap();
    let _probe_dev = reopened
        .exchange_pairing_at(
            PairExchangeInput {
                code: probe_offer.qr_code,
                ..Default::default()
            },
            ip(2),
            iid,
            t0 + 60,
        )
        .unwrap();

    let after = read_db_json(&db_path);
    assert_extra_fields(&after, &db_extras);

    let after_dev = find_device_json(&after, &p0.device_id);
    assert_eq!(
        after_dev.get("is_external_sso"),
        Some(&serde_json::Value::Bool(true))
    );
    assert_extra_fields(after_dev, &dev_extras);

    let after_retired = after_dev["retired_refresh_tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["hash"] == retired_hash)
        .unwrap();
    assert_extra_fields(after_retired, &retired_extras);

    let after_pairing = after["pairings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["pairing_id"] == active_offer.pairing_id)
        .unwrap();
    assert_extra_fields(after_pairing, &pairing_extras);

    let after_access = after["access_tokens"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["token_hash"] == access_hash)
        .unwrap();
    assert_extra_fields(after_access, &access_extras);

    let after_session = after["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["token_hash"] == session_hash)
        .unwrap();
    assert_extra_fields(after_session, &session_extras);

    // DeviceSummary JSON excludes both `extra` (and flattened keys) and `is_external_sso`.
    let summaries = reopened.list_devices(Some(&p0.device_id)).unwrap();
    let summary = summaries
        .iter()
        .find(|d| d.device_id == p0.device_id)
        .unwrap();
    let summary_json = serde_json::to_value(summary).unwrap();
    let summary_obj = summary_json.as_object().unwrap();
    assert!(!summary_obj.contains_key("extra"));
    assert!(!summary_obj.contains_key("is_external_sso"));
    for key in dev_extras.keys() {
        assert!(
            !summary_obj.contains_key(key),
            "DeviceSummary leaked extra key {key}"
        );
    }
    assert_eq!(
        sorted_keys(&summary_json),
        vec![
            "app_version",
            "created_at_ms",
            "current",
            "device_id",
            "label",
            "last_seen_ms",
            "platform",
            "principal",
            "refresh_expires_at_ms",
            "revoke_reason",
            "revoked_at_ms",
            "scopes",
        ]
    );
}

#[test]
fn legacy_and_non_sso_records_omit_is_external_sso_and_extra_keys() {
    let (tmp, store) = mk_store();
    let auth_dir = tmp.path().join("auth");
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = epoch_now_ms();
    let refresh_exp = t0 + (REFRESH_TOKEN_TTL_SECS as i64) * 1000;

    let legacy_id = "dev_33333333333333333333333333333333";
    let explicit_false_id = "dev_44444444444444444444444444444444";
    let mut raw = read_db_json(&db_path);
    raw["devices"].as_array_mut().unwrap().extend([
        serde_json::json!({
            "device_id": legacy_id,
            "label": "Legacy Device",
            "platform": "web",
            "app_version": null,
            "principal": "human:owner",
            "scopes": ["owner"],
            "created_at_ms": t0,
            "last_seen_ms": t0,
            "refresh_token_hash": "",
            "refresh_expires_at_ms": refresh_exp,
            "retired_refresh_tokens": [],
            "revocation_gen": 1,
            "revoked_at_ms": null,
            "revoke_reason": null,
        }),
        serde_json::json!({
            "device_id": explicit_false_id,
            "label": "Explicit False",
            "platform": "ios",
            "app_version": "1.0.0",
            "tailscale_login": "bob@example.com",
            "principal": "human:owner",
            "scopes": ["read_only"],
            "is_external_sso": false,
            "created_at_ms": t0,
            "last_seen_ms": t0,
            "refresh_token_hash": hash_domain(DOMAIN_REFRESH, b"explicit-false-seed"),
            "refresh_expires_at_ms": refresh_exp,
            "retired_refresh_tokens": [],
            "revocation_gen": 1,
            "revoked_at_ms": null,
            "revoke_reason": null,
        }),
    ]);
    write_db_json(&auth_dir, &db_path, &raw);

    let reopened = DeviceAuthStore::open(&auth_dir).unwrap();
    let offer_plain = reopened
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0 + 10)
        .unwrap();
    let plain = reopened
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer_plain.qr_code,
                device_label: Some("Plain".into()),
                ..Default::default()
            },
            ip(1),
            iid,
            t0 + 20,
        )
        .unwrap();
    let _plain_rot = reopened
        .refresh_token_at(&plain.refresh_token, ip(1), iid, t0 + 30)
        .unwrap();
    let _plain_sess = reopened.create_session_at(&plain.device_id, t0 + 40).unwrap();

    let offer_ts = reopened
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0 + 50)
        .unwrap();
    let with_login = reopened
        .exchange_pairing_with_login(
            PairExchangeInput {
                code: offer_ts.qr_code,
                device_label: Some("Tailscale Paired".into()),
                ..Default::default()
            },
            ip(2),
            iid,
            Some("carol@example.com".into()),
            t0 + 60,
        )
        .unwrap();

    let offer_web = reopened
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let web_with_login = reopened
        .exchange_web_pairing(
            PairExchangeInput {
                code: offer_web.qr_code,
                device_label: Some("Tailscale Web".into()),
                platform: Some("web".into()),
                ..Default::default()
            },
            ip(3),
            Some("dave@example.com".into()),
        )
        .unwrap();

    let expected_device_keys = vec![
        "app_version",
        "created_at_ms",
        "device_id",
        "label",
        "last_seen_ms",
        "platform",
        "principal",
        "refresh_expires_at_ms",
        "refresh_token_hash",
        "retired_refresh_tokens",
        "revocation_gen",
        "revoke_reason",
        "revoked_at_ms",
        "scopes",
    ];
    let mut expected_device_keys_with_login = expected_device_keys.clone();
    expected_device_keys_with_login.push("tailscale_login");

    let after = read_db_json(&db_path);
    for id in [legacy_id, plain.device_id.as_str()] {
        let dev = find_device_json(&after, id);
        assert_eq!(sorted_keys(dev), expected_device_keys, "device {id}");
    }
    for (id, login) in [
        (explicit_false_id, "bob@example.com"),
        (with_login.device_id.as_str(), "carol@example.com"),
        (web_with_login.device_id.as_str(), "dave@example.com"),
    ] {
        let dev = find_device_json(&after, id);
        assert_eq!(dev["tailscale_login"], login);
        assert_eq!(
            sorted_keys(dev),
            expected_device_keys_with_login,
            "device {id}"
        );
    }

    // Newly constructed pairings, retired refresh entries, access tokens, and sessions also
    // emit no `extra` key.
    let expected_pairing_keys = vec![
        "burned_at_ms",
        "consumed_at_ms",
        "created_at_ms",
        "expires_at_ms",
        "failed_attempts",
        "label",
        "pairing_id",
        "principal",
        "qr_secret_hash",
        "scopes",
        "short_code_hash",
    ];
    for pairing in after["pairings"].as_array().unwrap() {
        assert_eq!(sorted_keys(pairing), expected_pairing_keys);
    }
    let plain_dev = find_device_json(&after, &plain.device_id);
    let retired = plain_dev["retired_refresh_tokens"].as_array().unwrap();
    assert_eq!(retired.len(), 1);
    assert_eq!(
        sorted_keys(&retired[0]),
        vec!["expires_at_ms", "hash", "rotated_at_ms"]
    );
    let expected_token_keys = vec!["created_at_ms", "device_id", "expires_at_ms", "token_hash"];
    for tok in after["access_tokens"]
        .as_array()
        .unwrap()
        .iter()
        .chain(after["sessions"].as_array().unwrap())
    {
        assert_eq!(sorted_keys(tok), expected_token_keys);
    }
    assert_eq!(after["access_tokens"].as_array().unwrap().len(), 2);
    assert_eq!(after["sessions"].as_array().unwrap().len(), 2);
    drop(store);
}

#[test]
fn corrupt_is_external_sso_unknown_scope_and_oversized_db_fail_closed_without_overwrite() {
    let (tmp, store) = mk_store();
    let auth_dir = tmp.path().join("auth");
    let db_path = auth_dir.join(DEVICES_DB_FILENAME);
    let iid = "inst_0123456789abcdef0123456789abcdef";
    let t0 = 1_700_000_000_000i64;

    let offer = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0)
        .unwrap();
    let paired = store
        .exchange_pairing_at(
            PairExchangeInput {
                code: offer.qr_code,
                ..Default::default()
            },
            ip(1),
            iid,
            t0 + 10,
        )
        .unwrap();
    let base = read_db_json(&db_path);

    let mut corrupt_cases: Vec<(&str, serde_json::Value)> = Vec::new();
    for (label, bad_val) in [
        ("string", serde_json::json!("yes")),
        ("integer", serde_json::json!(1)),
        ("null", serde_json::Value::Null),
    ] {
        let mut doc = base.clone();
        doc["devices"][0]["is_external_sso"] = bad_val;
        corrupt_cases.push((label, doc));
    }
    let mut full_scope_doc = base.clone();
    full_scope_doc["devices"][0]["scopes"] = serde_json::json!(["full"]);
    corrupt_cases.push(("scope_full", full_scope_doc));

    for (label, doc) in corrupt_cases {
        let expected_bytes = serde_json::to_vec_pretty(&doc).unwrap();
        write_db_bytes_atomic(&auth_dir, &db_path, &expected_bytes);

        let open_err = match DeviceAuthStore::open(&auth_dir) {
            Err(err) => err,
            Ok(_) => panic!("open must fail closed for {label}"),
        };
        assert!(
            open_err.contains("corrupt devices.db"),
            "unexpected open error for {label}: {open_err}"
        );
        assert_eq!(std::fs::read(&db_path).unwrap(), expected_bytes);

        let list_err = match store.list_devices(None) {
            Err(err) => err,
            Ok(_) => panic!("list_devices must fail closed for {label}"),
        };
        assert!(
            matches!(&list_err, DeviceAuthError::Storage(m) if m.contains("corrupt devices.db")),
            "unexpected list_devices error for {label}: {list_err:?}"
        );
        assert_eq!(std::fs::read(&db_path).unwrap(), expected_bytes);

        let start_err = match store.start_pairing_at(pair_input(DeviceScope::Owner, 300), t0 + 20) {
            Err(err) => err,
            Ok(_) => panic!("start_pairing_at must fail closed for {label}"),
        };
        assert!(
            matches!(&start_err, DeviceAuthError::Storage(m) if m.contains("corrupt devices.db")),
            "unexpected start_pairing_at error for {label}: {start_err:?}"
        );
        assert_eq!(std::fs::read(&db_path).unwrap(), expected_bytes);

        let revoke_err = match store.revoke_device_at(&paired.device_id, t0 + 30) {
            Err(err) => err,
            Ok(_) => panic!("revoke_device_at must fail closed for {label}"),
        };
        assert!(
            matches!(&revoke_err, DeviceAuthError::Storage(m) if m.contains("corrupt devices.db")),
            "unexpected revoke_device_at error for {label}: {revoke_err:?}"
        );
        assert_eq!(std::fs::read(&db_path).unwrap(), expected_bytes);
    }

    // MAX_DB_BYTES stays enforced on open, live reload, and write when nested extra fields grow
    // the file up to or past the cap.
    let mut near_cap_doc = base.clone();
    near_cap_doc["devices"][0]["future_blob"] = serde_json::Value::String(String::new());
    let overhead = serde_json::to_vec(&near_cap_doc).unwrap().len();
    let pad_len = (MAX_DB_BYTES as usize) - overhead - 16;
    near_cap_doc["devices"][0]["future_blob"] = serde_json::Value::String("a".repeat(pad_len));
    let near_cap_bytes = serde_json::to_vec(&near_cap_doc).unwrap();
    assert!((near_cap_bytes.len() as u64) <= MAX_DB_BYTES);
    write_db_bytes_atomic(&auth_dir, &db_path, &near_cap_bytes);
    let write_cap_err = store
        .start_pairing_at(pair_input(DeviceScope::Owner, 300), t0 + 40)
        .expect_err("start_pairing_at must reject payload exceeding MAX_DB_BYTES");
    assert!(
        matches!(&write_cap_err, DeviceAuthError::Storage(m) if m.contains("exceeds maximum size")),
        "unexpected write-cap error: {write_cap_err:?}"
    );
    assert_eq!(std::fs::read(&db_path).unwrap(), near_cap_bytes);

    let mut oversized_doc = base;
    oversized_doc["devices"][0]["future_blob"] =
        serde_json::Value::String("b".repeat(pad_len + 64));
    let oversized_bytes = serde_json::to_vec(&oversized_doc).unwrap();
    assert!((oversized_bytes.len() as u64) > MAX_DB_BYTES);
    write_db_bytes_atomic(&auth_dir, &db_path, &oversized_bytes);
    let open_cap_err =
        DeviceAuthStore::open(&auth_dir).expect_err("open must reject oversized devices.db");
    assert!(
        open_cap_err.contains("exceeds maximum size"),
        "unexpected oversized open error: {open_cap_err}"
    );
    let revoke_cap_err = store
        .revoke_device_at(&paired.device_id, t0 + 50)
        .expect_err("revoke_device_at must reject oversized devices.db");
    assert!(
        matches!(&revoke_cap_err, DeviceAuthError::Storage(m) if m.contains("exceeds maximum size")),
        "unexpected oversized revoke error: {revoke_cap_err:?}"
    );
    assert_eq!(std::fs::read(&db_path).unwrap(), oversized_bytes);
}

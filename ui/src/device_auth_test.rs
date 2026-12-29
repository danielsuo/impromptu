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

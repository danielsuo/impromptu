//! Behavioral tests for pure `impromptu_core::pkg::runtime` config/loopback contracts,
//! `impromptu_core::redact`, and `impromptu_services::plugin_config` default bundle manifests.

use impromptu_core::emit::SchemeRouter;
use impromptu_core::pkg::runtime::{
    find_unresolved_redacted, is_loopback_addr, is_loopback_host, parse_config_str,
    prepare_merged_config_for_save, reject_legacy_plugin_config_keys, render_config_toml,
    restore_redacted_secrets, ConfigFormat,
};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::rpc::validate_json_schema;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[test] // allow_core_test
fn runtime_loopback_scheme_schema_and_redacted_merge_contracts() {
    assert!(
        is_loopback_host("localhost") && is_loopback_host("[::1]") && !is_loopback_host("10.0.0.1")
    );
    assert!(
        is_loopback_addr("127.0.0.1:8080")
            && is_loopback_addr("localhost:3000")
            && !is_loopback_addr("0.0.0.0:8080")
    );
    let router: SchemeRouter<dyn Fn(&str) -> String + Send + Sync> = SchemeRouter::default();
    router.insert("HTTP://", Arc::new(|t: &str| format!("ok:{t}")));
    let (scheme, handler) = router.resolve("http://example.com");
    assert_eq!(scheme, "http");
    assert_eq!(handler.unwrap()("x"), "ok:x");
    assert!(validate_json_schema(
        &json!({"type": "object", "required": ["a"], "properties": {"a": {"type": "integer"}}}),
        &json!({"a": 1})
    )
    .is_ok());
    assert!(validate_json_schema(&json!({"type": "integer"}), &json!("bad")).is_err());

    let initial = json!({
        "ui": { "port": 7700, "auth_token": "super-secret-token", "unused": null },
        "store": { "path": "/tmp/s.db" }
    });
    let (saved, rendered) =
        prepare_merged_config_for_save(&initial, &json!({}), ConfigFormat::Toml).unwrap();
    assert_eq!(saved["ui"]["auth_token"], json!("super-secret-token"));
    assert!(saved["ui"].get("unused").is_none());

    let loaded = parse_config_str(Some("toml"), &rendered).unwrap();
    let mut redacted = redact_json(&loaded);
    assert_eq!(redacted["ui"]["auth_token"], json!("[REDACTED]"));
    redacted["ui"]["port"] = json!(7788);
    let (updated, _) =
        prepare_merged_config_for_save(&redacted, &loaded, ConfigFormat::Toml).unwrap();
    assert_eq!(updated["ui"]["port"], json!(7788));
    assert_eq!(updated["ui"]["auth_token"], json!("super-secret-token"));

    assert!(parse_config_str(Some("toml"), "[ui\nbad").is_err());
    assert!(parse_config_str(Some("json"), "[1, 2]").is_err());
    assert!(parse_config_str(Some("yaml"), "a: 1").is_err());
    assert!(render_config_toml(&json!(["not", "an", "object"])).is_err());
    assert_eq!(
        restore_redacted_secrets(
            &json!({"a": "[REDACTED]", "b": 2}),
            &json!({"a": "keep-me", "b": 1}),
        ),
        json!({"a": "keep-me", "b": 2})
    );
    let err = prepare_merged_config_for_save(
        &json!({ "ui": { "port": 7788 }, "fresh": { "api_key": "[REDACTED]" } }),
        &loaded,
        ConfigFormat::Toml,
    )
    .unwrap_err();
    assert!(err.contains("fresh.api_key"));
    assert_eq!(
        find_unresolved_redacted(&json!({"x": {"secret": "[REDACTED]"}}), ""),
        Some("x.secret".to_string())
    );
}

#[test]
fn redacts_provider_keys_headers_urls_pems_and_kv_without_false_positives() {
    let oai = ["sk", "-proj-", "AbCdEf1234567890XyZ"].join("");
    let ant = ["sk", "-ant-", "api03-SecretVal987654"].join("");
    let goog = ["AI", "za", "SyA1B2C3D4E5F6G7H8I9J0"].join("");
    let gh = ["gh", "p_", "1234567890abcdefABCDEF"].join("");
    let gh_pat = ["github", "_pat_", "11ABCDEFG_0123456789abcdef"].join("");
    let slack = ["xox", "b-", "1234567890-123456-abcdef"].join("");
    let aws = ["AK", "IA", "IOSFODNN7EXAMPLE"].join("");
    let pem = [
        "-----BEGIN ",
        "RSA ",
        "PRIVATE ",
        "KEY-----\nMIIEowIBAAKCAQEAtest\n-----END ",
        "RSA ",
        "PRIVATE ",
        "KEY-----",
    ]
    .join("");
    let jwt = ["eyJhbGciOiJIUzI1NiJ9", "payload12345", "sig67890"].join(".");

    let msg = format!(
        "oai={oai} ant={ant} goog={goog} gh={gh} pat={gh_pat} slack={slack} aws={aws} \
         Authorization: Bearer {jwt} \
         url=https://alice:hunter2@api.example.com/v1?key=goog_q1&mode=fast&api_key=qsecret \
         x-api-key: hdr_val_9988 x-goog-api-key: goog_hdr_77 \
         OPENAI_API_KEY=\"quoted_secret_1\" password='my_pw_value' \
         pem=\n{pem}\n done"
    );
    let red = redact_secrets(&msg);
    for secret in [
        &oai,
        &ant,
        &goog,
        &gh,
        &gh_pat,
        &slack,
        &aws,
        &jwt,
        "alice:hunter2",
        "goog_q1",
        "qsecret",
        "hdr_val_9988",
        "goog_hdr_77",
        "quoted_secret_1",
        "my_pw_value",
        "MIIEowIBAAKCAQEAtest",
    ] {
        assert!(!red.contains(secret), "leaked `{secret}` in `{red}`");
    }
    assert!(red.contains("Authorization: Bearer [REDACTED]"));
    assert!(red.contains(
        "https://[REDACTED]@api.example.com/v1?key=[REDACTED]&mode=fast&api_key=[REDACTED]"
    ));
    assert!(red.contains("x-api-key: [REDACTED]"));
    assert!(red.contains("x-goog-api-key: [REDACTED]"));
    assert!(red.contains("OPENAI_API_KEY=\"[REDACTED]\""));
    assert!(red.contains("password='[REDACTED]'"));
    assert!(red.contains("[REDACTED_PRIVATE_KEY]"));
    assert_eq!(redact_secrets(&red), red);

    let benign = "task-3265 uuid=550e8400-e29b-41d4-a716-446655440000 \
        bearer of news Bearer token sk-1 api_key_env=\"OPENAI_API_KEY\" \
        api_key: None secret=true tokens_in=1500 \
        https://example.com/search?q=rust&page=2 password==\"\" $OPENAI_API_KEY";
    assert_eq!(redact_secrets(benign), benign);

    let raw_json = json!({
        "api_key": oai,
        "apiKey": ant,
        "access_token": "tok_access_123",
        "refreshToken": "tok_refresh_456",
        "clientSecret": "cli_sec_789",
        "password": "pw_value",
        "headers": {
            "Authorization": format!("Bearer {jwt}"),
            "x-api-key": "xa_secret",
            "x-goog-api-key": "xg_secret",
            "content-type": "application/json"
        },
        "api_key_env": "OPENAI_API_KEY",
        "tokens_in": 42,
        "empty_secret": "",
        "error": format!("failed calling https://bob:pw99@host.test/ep?token=qtok: {goog}")
    });
    let red_json = redact_json(&raw_json);
    assert_eq!(red_json["api_key"], json!("[REDACTED]"));
    assert_eq!(red_json["apiKey"], json!("[REDACTED]"));
    assert_eq!(red_json["access_token"], json!("[REDACTED]"));
    assert_eq!(red_json["refreshToken"], json!("[REDACTED]"));
    assert_eq!(red_json["clientSecret"], json!("[REDACTED]"));
    assert_eq!(red_json["password"], json!("[REDACTED]"));
    assert_eq!(red_json["headers"]["Authorization"], json!("[REDACTED]"));
    assert_eq!(red_json["headers"]["x-api-key"], json!("[REDACTED]"));
    assert_eq!(red_json["headers"]["x-goog-api-key"], json!("[REDACTED]"));
    assert_eq!(red_json["headers"]["content-type"], json!("application/json"));
    assert_eq!(red_json["api_key_env"], json!("OPENAI_API_KEY"));
    assert_eq!(red_json["tokens_in"], json!(42));
    assert_eq!(red_json["empty_secret"], json!(""));
    assert_eq!(
        red_json["error"],
        json!("failed calling https://[REDACTED]@host.test/ep?token=[REDACTED]: [REDACTED]")
    );
    assert_eq!(redact_json(&red_json), red_json);
}

#[test] // allow_core_test
fn materialize_default_plugins_config_and_reject_legacy_keys() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let old_state = std::env::var("XDG_STATE_HOME").ok();
    std::env::set_var("XDG_STATE_HOME", tmp.path());

    let ws_root = tmp.path().join("ws");
    std::fs::create_dir_all(ws_root.join("packages/alpha")).unwrap();
    std::fs::write(ws_root.join("packages/alpha/plugin.toml"), "name = \"alpha\"\n").unwrap();
    let entries = [
        impromptu_services::plugin_config::DefaultPluginEntry {
            name: "alpha",
            embedded_manifest: "name = \"alpha-emb\"\n",
            oop_toml: "allow = [\"tools\"]",
        },
        impromptu_services::plugin_config::DefaultPluginEntry {
            name: "beta",
            embedded_manifest: "name = \"beta\"\nversion = \"0.1.0\"\n",
            oop_toml: "allow = [\"events.observe\"]",
        },
    ];
    let cfg = impromptu_services::plugin_config::materialize_default_plugins_config(
        "test.default.toml",
        "# test header",
        &entries,
        &[ws_root.as_path()],
    )
    .unwrap();
    let rendered = std::fs::read_to_string(&cfg).unwrap();
    assert!(rendered.starts_with("# test header\n[plugins]\npaths = ["));
    assert!(rendered.contains("packages/alpha/plugin.toml"));
    assert!(rendered.contains("[plugins.alpha]\nallow = [\"tools\"]"));
    assert!(rendered.contains("[plugins.beta]\nallow = [\"events.observe\"]"));
    assert!(!rendered.contains("[plugins.oop"));
    assert!(!rendered.contains("[store.plugins"));

    // Legacy [plugins.oop], [store.plugins], and [stores.<alias>.plugins.oop] fail closed.
    for (idx, (label, raw)) in [
        ("plugins.oop", "[plugins.oop.alpha]\nenabled = true\n"),
        ("store.plugins", "[store.plugins.swarm]\nenabled = true\n"),
        ("stores.alias.plugins.oop", "[stores.s1.plugins.oop.swarm]\nenabled = true\n"),
    ]
    .into_iter()
    .enumerate()
    {
        let legacy_path = tmp.path().join(format!("legacy_{idx}.toml"));
        std::fs::write(&legacy_path, raw).unwrap();
        let parsed = parse_config_str(Some("toml"), raw).unwrap();
        let err = reject_legacy_plugin_config_keys(
            parsed.as_object().unwrap(),
            Some(&legacy_path),
        )
        .expect_err(&format!("expected legacy {label} to fail closed"));
        assert!(err.contains("no longer supported"), "{label}: {err}");
    }
    let beta_manifest = "name = \"beta\"\nversion = \"0.1.0\"\n";
    let beta_digest = &impromptu_services::blobs::sha256_hex(beta_manifest.as_bytes())[..24];
    let expected_beta = tmp
        .path()
        .join("impromptu/plugin_manifests/beta")
        .join(beta_digest)
        .join("plugins/beta/plugin.toml");
    assert_eq!(cfg, tmp.path().join("impromptu/test.default.toml"));
    assert!(
        rendered.contains(&expected_beta.to_string_lossy().to_string()),
        "bundle config must reference content-addressed manifest {}: {rendered}",
        expected_beta.display()
    );
    assert_eq!(std::fs::read_to_string(&expected_beta).unwrap(), beta_manifest);
    assert!(
        !tmp.path().join("impromptu/plugins/beta/plugin.toml").exists(),
        "fallback must not write to legacy unversioned state_dir()/plugins/<name>/plugin.toml"
    );
    assert!(
        !tmp.path().join("impromptu/plugin_manifests/alpha").exists(),
        "extra_roots hit must win without creating plugin_manifests/<name>"
    );

    if let Some(v) = old_state {
        std::env::set_var("XDG_STATE_HOME", v);
    } else {
        std::env::remove_var("XDG_STATE_HOME");
    }
}

#[test] // allow_core_test
fn resolve_default_plugin_manifests_isolates_versions_and_repairs_corruption() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let old_state = std::env::var("XDG_STATE_HOME").ok();
    let old_srcdir = std::env::var("TEST_SRCDIR").ok();
    std::env::set_var("XDG_STATE_HOME", tmp.path());
    std::env::remove_var("TEST_SRCDIR");

    let v1_body = "name = \"gamma\"\nversion = \"0.1.0\"\nallow = [\"tools\"]\n";
    let v2_body =
        "name = \"gamma\"\nversion = \"0.2.0\"\ndefault_enabled = false\nallow = [\"tools\", \"skills\"]\n";
    let v1_entry = impromptu_services::plugin_config::DefaultPluginEntry {
        name: "gamma",
        embedded_manifest: v1_body,
        oop_toml: "",
    };
    let v2_entry = impromptu_services::plugin_config::DefaultPluginEntry {
        name: "gamma",
        embedded_manifest: v2_body,
        oop_toml: "",
    };

    // 1. Different manifest bytes for the same plugin produce distinct isolated paths.
    let p1 = impromptu_services::plugin_config::resolve_default_plugin_manifests(&[v1_entry], &[])
        .unwrap()
        .pop()
        .unwrap();
    let p2 = impromptu_services::plugin_config::resolve_default_plugin_manifests(&[v2_entry], &[])
        .unwrap()
        .pop()
        .unwrap();
    assert_ne!(p1, p2, "distinct manifest contents must not collide on disk");
    assert_eq!(std::fs::read_to_string(&p1).unwrap(), v1_body);
    assert_eq!(std::fs::read_to_string(&p2).unwrap(), v2_body);

    // 2. Path shape preserves root_dir.file_name() == entry.name and ends_with plugins/<name>/plugin.toml.
    assert!(p2.ends_with(Path::new("plugins/gamma/plugin.toml")), "path={}", p2.display());
    assert_eq!(
        p2.parent().and_then(|d| d.file_name()).and_then(|n| n.to_str()),
        Some("gamma")
    );

    // 3. Legacy unversioned writes under state_dir()/plugins/<name>/plugin.toml do not touch p2.
    let legacy_path = tmp.path().join("impromptu/plugins/gamma/plugin.toml");
    std::fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
    std::fs::write(&legacy_path, "name = \"gamma\"\nallow = [\"tools\"]\n").unwrap();
    let legacy_skill = tmp.path().join("impromptu/plugins/gamma/skills/keep.md");
    std::fs::create_dir_all(legacy_skill.parent().unwrap()).unwrap();
    std::fs::write(&legacy_skill, "keep").unwrap();

    // 4. Repeat resolution with identical bytes is write-free (same mtime/inode, zero .tmp. leftovers).
    let meta_before = std::fs::metadata(&p2).unwrap();
    let p2_again =
        impromptu_services::plugin_config::resolve_default_plugin_manifests(&[v2_entry], &[])
            .unwrap()
            .pop()
            .unwrap();
    assert_eq!(p2_again, p2);
    let meta_after = std::fs::metadata(&p2).unwrap();
    assert_eq!(meta_after.modified().unwrap(), meta_before.modified().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(meta_after.ino(), meta_before.ino());
    }
    assert_eq!(std::fs::read_to_string(&p2).unwrap(), v2_body);
    assert_eq!(std::fs::read_to_string(&legacy_skill).unwrap(), "keep");

    // 5. Truncating/corrupting the content-addressed file is repaired atomically on next resolve.
    std::fs::write(&p2, "corrupt").unwrap();
    let p2_repaired =
        impromptu_services::plugin_config::resolve_default_plugin_manifests(&[v2_entry], &[])
            .unwrap()
            .pop()
            .unwrap();
    assert_eq!(p2_repaired, p2);
    assert_eq!(std::fs::read_to_string(&p2).unwrap(), v2_body);
    let tmp_leftovers: Vec<_> = std::fs::read_dir(p2.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".tmp."))
        .collect();
    assert!(tmp_leftovers.is_empty(), "leftover temp files: {tmp_leftovers:?}");

    if let Some(v) = old_state {
        std::env::set_var("XDG_STATE_HOME", v);
    } else {
        std::env::remove_var("XDG_STATE_HOME");
    }
    if let Some(v) = old_srcdir {
        std::env::set_var("TEST_SRCDIR", v);
    } else {
        std::env::remove_var("TEST_SRCDIR");
    }
}


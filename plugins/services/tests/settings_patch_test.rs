//! Unit, golden, concurrency, and property tests for `host::config::patch_user_config_toml`,
//! `SettingsCatalog`, `build_config_provenance`, and `BootSettingsSnapshot` (`specs/workbench.md` §3).

use impromptu_core::config::state_dir;
use impromptu_services::settings::{
    build_config_provenance, build_settings_snapshot, BootSettingsSnapshot, ConfigProvenance,
    ProvenanceLayerKind, ReloadMode, SecretSource, SecretState, SettingControlKind, SettingDoor,
    SettingOwner, SettingSource, SettingsCatalog, SettingsLayerInput, SnapshotBuildParams,
};
use impromptu_services::settings_patch::{
    parse_user_config_toml, patch_user_config_toml, read_user_config_raw, redact_user_config_toml,
    sha256_hex, PatchOptions, SettingsErrorCode, SettingsPatchOp, SettingsPatchRequest,
    EMPTY_CONFIG_SHA256,
};
use impromptu_core::plugin::discovery::load_spec_from_path;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};
use tempfile::TempDir;

fn sample_catalog() -> SettingsCatalog {
    let mut cat = SettingsCatalog::new();
    cat.add_section_schema(
        SettingOwner::core("ui"),
        "ui",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "ui",
            "x-category": "appearance",
            "x-title": "Appearance & UI",
            "x-order": 10,
            "properties": {
                "theme": {
                    "type": "string",
                    "enum": ["default", "warm-paper", "terminal"],
                    "default": "default",
                    "description": "Visual theme preset.",
                    "x-reload": "hot"
                },
                "density": {
                    "type": "string",
                    "enum": ["compact", "default", "comfortable"],
                    "default": "default",
                    "description": "UI spacing density.",
                    "x-reload": "hot"
                },
                "port": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 65535,
                    "default": 7700,
                    "description": "HTTP server port.",
                    "x-reload": "restart",
                    "x-env": ["IMP_UI_PORT"]
                },
                "allow_remote": {
                    "type": "boolean",
                    "default": false,
                    "description": "Allow non-loopback binds.",
                    "x-reload": "restart",
                    "x-door": "one-way"
                },
                "auth_token": {
                    "type": "string",
                    "minLength": 1,
                    "description": "UI session bearer token.",
                    "x-secret": true,
                    "x-reload": "restart",
                    "x-door": "one-way",
                    "x-env": ["IMP_UI_TOKEN"]
                }
            }
        }),
    );
    cat.add_section_schema(
        SettingOwner::plugin("models", None, Some("agent".into()), false),
        "models",
        Some("models"),
        None,
        &json!({
            "type": "object",
            "x-section": "models",
            "x-category": "models",
            "x-title": "Models",
            "properties": {
                "default": {
                    "type": ["string", "null"],
                    "description": "Default model ID.",
                    "x-reload": "hot"
                },
                "fallbacks": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "description": "Fallback model IDs.",
                    "x-reload": "hot"
                },
                "api_key": {
                    "type": "string",
                    "description": "Default provider API key.",
                    "x-reload": "hot"
                },
                "custom_token": {
                    "type": "string",
                    "default": "never-expose-default",
                    "description": "Auto-promoted secret by key suffix.",
                    "x-reload": "hot"
                }
            },
            "x-sections": [
                {
                    "type": "object",
                    "x-section": "models.retry",
                    "x-category": "models",
                    "x-title": "Model Retry",
                    "properties": {
                        "max_retries_per_target": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 10,
                            "default": 0,
                            "description": "Per-target retry count.",
                            "x-reload": "hot"
                        },
                        "failover_on_429": {
                            "type": "boolean",
                            "default": true,
                            "description": "Fail over on rate limit.",
                            "x-reload": "hot"
                        }
                    }
                },
                {
                    "type": "object",
                    "x-section": "models.entries",
                    "x-category": "models",
                    "x-title": "Model Entries",
                    "additionalProperties": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600 },
                            "api_key": { "type": "string", "x-secret": true }
                        }
                    }
                }
            ]
        }),
    );

    // Pinned policy plugin spec loaded via `load_spec_from_path`.
    let tmp = TempDir::new().expect("tempdir");
    let pdir = tmp.path().join("guard");
    fs::create_dir_all(&pdir).expect("mkdir");
    fs::write(
        pdir.join("plugin.toml"),
        r#"
name = "guard"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-guard"]

[[groups]]
name = "guard_policy"
scope = "store"
kind = "policy"
default_enabled = true
pinned = true

[groups.config_schema]
type = "object"
additionalProperties = false

[groups.config_schema.properties]
strict = { type = "boolean", default = true, description = "Strict enforcement." }
"#,
    )
    .expect("write plugin.toml");
    let spec = load_spec_from_path(&pdir, None).expect("load spec");
    cat.add_plugin_spec(&spec);
    cat
}

fn default_provenance(cat: &SettingsCatalog, user_path: &Path) -> ConfigProvenance {
    let user_val = if user_path.is_file() {
        let raw = fs::read_to_string(user_path).expect("read");
        parse_user_config_toml(&raw)
            .map(|(_, v)| v)
            .unwrap_or_else(|_| json!({}))
    } else {
        json!({})
    };
    build_config_provenance(vec![
        SettingsLayerInput::new(ProvenanceLayerKind::Default, cat.default_values_object()),
        SettingsLayerInput::empty(ProvenanceLayerKind::BundleDefault),
        SettingsLayerInput::new(ProvenanceLayerKind::User, user_val)
            .with_default_label("config.toml"),
        SettingsLayerInput::empty(ProvenanceLayerKind::Role),
        SettingsLayerInput::empty(ProvenanceLayerKind::Env),
        SettingsLayerInput::empty(ProvenanceLayerKind::Cli),
    ])
}

fn make_req(base_hash: &str, ops: Vec<SettingsPatchOp>) -> SettingsPatchRequest {
    SettingsPatchRequest {
        client_op_id: Some("op-test".into()),
        base_hash: base_hash.to_string(),
        ops,
        validate_only: false,
    }
}

#[test]
fn golden_preserves_comments_formatting_unknowns_secrets_and_resets_byte_for_byte() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = dir.path().join("config.toml");
    let original = concat!(
        "# header: personal impromptu config\n",
        "# second header line\n",
        "\n",
        "[models]\n",
        "default = \"gemini:gemini-2.5-pro\" # keep me\n",
        "api_key = \"sk-test-secret\" # untouched secret comment\n",
        "fallbacks = [\n",
        "  \"gemini:gemini-2.5-flash\", # array item comment\n",
        "]\n",
        "\n",
        "# unknown userland table with exotic literals\n",
        "[custom]\n",
        "foo = 1\n",
        "hex_mask = 0xff_00 # preserve hex + underscore\n",
        "big_num = 1_000_000\n",
        "inline = { a = 1, b = \"two\" }\n",
        "\n",
        "# trailing footer comment\n",
    );
    fs::write(&cfg, original).expect("seed config.toml");
    let h0 = sha256_hex(original.as_bytes());
    let cat = sample_catalog();

    // (c) Setting an unset field to its schema default is a 0-diff no-op.
    let prov = default_provenance(&cat, &cfg);
    let noop = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("default"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("default set noop");
    assert!(!noop.wrote, "setting unset field to schema default must not write");
    assert_eq!(noop.base_hash, h0);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), original);

    // (a) Patching `ui.theme = "warm-paper"` appends ONLY `[ui]\ntheme = "warm-paper"`
    // while keeping every prior byte (comments, blank lines, `[custom]`, `api_key`) identical.
    let set_theme = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("warm-paper"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("set ui.theme");
    assert!(set_theme.wrote);
    assert!(set_theme.hot_reload_needed);
    assert_eq!(set_theme.changed_paths, vec!["ui.theme"]);
    assert_ne!(set_theme.base_hash, h0);
    let footer = "\n# trailing footer comment\n";
    let body_without_footer = &original[..original.len() - footer.len()];
    let after_add = fs::read_to_string(&cfg).unwrap();
    let expected_add = format!("{body_without_footer}\n[ui]\ntheme = \"warm-paper\"\n{footer}");
    assert_eq!(
        after_add, expected_add,
        "must insert ONLY `[ui]\\ntheme = \"warm-paper\"` while keeping every comment, blank line, unknown key, secret, and trailing footer byte-identical"
    );

    // (b1) Resetting `ui.theme` via `op: "unset"` restores original file BYTE-FOR-BYTE.
    let prov1 = default_provenance(&cat, &cfg);
    let unset = patch_user_config_toml(
        &cfg,
        &cat,
        &prov1,
        &make_req(
            &set_theme.base_hash,
            vec![SettingsPatchOp::Unset {
                path: "ui.theme".into(),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("unset ui.theme");
    assert!(unset.wrote);
    assert_eq!(fs::read(&cfg).unwrap(), original.as_bytes());
    assert_eq!(unset.base_hash, h0);

    // (b2) Setting `ui.theme = "terminal"` and then `op: "set", value: "default"` ALSO
    // restores original file BYTE-FOR-BYTE (sparse default auto-omission + table pruning).
    let set2 = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("terminal"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("set terminal");
    let prov2 = default_provenance(&cat, &cfg);
    let back_to_default = patch_user_config_toml(
        &cfg,
        &cat,
        &prov2,
        &make_req(
            &set2.base_hash,
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("default"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("set back to default");
    assert_eq!(fs::read(&cfg).unwrap(), original.as_bytes());
    assert_eq!(back_to_default.base_hash, h0);

    // In-place update preserves the leaf key's exact inline `# keep me` comment and key order!
    let inplace = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "models.default".into(),
                value: json!("gemini:gemini-2.5-flash"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("in-place update");
    let expected_inplace = original.replace(
        "default = \"gemini:gemini-2.5-pro\" # keep me",
        "default = \"gemini:gemini-2.5-flash\" # keep me",
    );
    assert_eq!(fs::read_to_string(&cfg).unwrap(), expected_inplace);
    assert_ne!(inplace.base_hash, h0);
}

#[test]
fn preserves_user_commented_tables_sibling_keys_and_quoted_dotted_map_keys() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = dir.path().join("config.toml");
    let cat = sample_catalog();

    // Table with user header comment MUST NOT be deleted when its last key is unset.
    let commented = concat!(
        "# user note on [ui] section\n",
        "[ui]\n",
        "theme = \"warm-paper\"\n",
    );
    fs::write(&cfg, commented).unwrap();
    let prov = default_provenance(&cat, &cfg);
    patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &sha256_hex(commented.as_bytes()),
            vec![SettingsPatchOp::Unset {
                path: "ui.theme".into(),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("unset key in commented table");
    let after = fs::read_to_string(&cfg).unwrap();
    assert!(after.contains("# user note on [ui] section"), "got: {after}");
    assert!(after.contains("[ui]"), "commented [ui] header must survive: {after}");
    assert!(!after.contains("theme"), "theme key must be removed: {after}");

    // Table with sibling key keeps header + sibling key untouched.
    let with_sibling = "[ui]\ntheme = \"warm-paper\"\ndensity = \"compact\" # keep density\n";
    fs::write(&cfg, with_sibling).unwrap();
    let prov = default_provenance(&cat, &cfg);
    patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &sha256_hex(with_sibling.as_bytes()),
            vec![SettingsPatchOp::Unset {
                path: "ui.theme".into(),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("unset theme keep density");
    assert_eq!(
        fs::read_to_string(&cfg).unwrap(),
        "[ui]\ndensity = \"compact\" # keep density\n"
    );

    // Nested dotted table + quoted map key containing dots (`models.entries."gemini:gemini-2.5-pro"`).
    let base = "# top\n";
    fs::write(&cfg, base).unwrap();
    let h_base = sha256_hex(base.as_bytes());
    let prov = default_provenance(&cat, &cfg);
    let added = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h_base,
            vec![
                SettingsPatchOp::Set {
                    path: "models.retry.failover_on_429".into(),
                    value: json!(false),
                },
                SettingsPatchOp::Set {
                    path: "models.entries.\"gemini:gemini-2.5-pro\".timeout_secs".into(),
                    value: json!(90),
                },
            ],
        ),
        &PatchOptions::human_default(),
    )
    .expect("add nested + quoted map key");
    let nested_txt = fs::read_to_string(&cfg).unwrap();
    let parsed: toml::Value = toml::from_str(&nested_txt).expect("valid toml");
    assert_eq!(parsed["models"]["retry"]["failover_on_429"].as_bool(), Some(false));
    assert_eq!(
        parsed["models"]["entries"]["gemini:gemini-2.5-pro"]["timeout_secs"].as_integer(),
        Some(90)
    );

    // Resetting both removes all implicit parent tables and restores `# top\n` byte-for-byte.
    let prov_nested = default_provenance(&cat, &cfg);
    patch_user_config_toml(
        &cfg,
        &cat,
        &prov_nested,
        &make_req(
            &added.base_hash,
            vec![
                SettingsPatchOp::Unset {
                    path: "models.retry.failover_on_429".into(),
                },
                SettingsPatchOp::Unset {
                    path: "models.entries.\"gemini:gemini-2.5-pro\"".into(),
                },
            ],
        ),
        &PatchOptions::human_default(),
    )
    .expect("unset nested + quoted");
    assert_eq!(fs::read_to_string(&cfg).unwrap(), base);
}

#[test]
fn missing_file_first_write_uses_0600_tightens_secret_perms_and_protects_bundle_defaults() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("tempdir");
    let cfg = dir.path().join("nested").join("impromptu").join("config.toml");
    let cat = sample_catalog();
    let prov = default_provenance(&cat, &cfg);

    // Default value on missing file does not even create the file.
    let noop = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            EMPTY_CONFIG_SHA256,
            vec![SettingsPatchOp::Set {
                path: "ui.port".into(),
                value: json!(7700),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("missing-file default noop");
    assert!(!noop.wrote);
    assert!(!cfg.exists());

    // First real override creates parent dir + file with mode 0600 and single sparse key.
    let first = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            EMPTY_CONFIG_SHA256,
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("warm-paper"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("first write");
    assert!(first.wrote && first.exists);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), "[ui]\ntheme = \"warm-paper\"\n");
    let mode = fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "newly created config.toml must have mode 0600, got {mode:o}");

    // Loosen permissions to 0644: writing a secret MUST tighten permissions back to 0600.
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o644)).unwrap();
    let prov1 = default_provenance(&cat, &cfg);
    let sec_write = patch_user_config_toml(
        &cfg,
        &cat,
        &prov1,
        &make_req(
            &first.base_hash,
            vec![SettingsPatchOp::Set {
                path: "ui.auth_token".into(),
                value: json!("tok-secret-value"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("write secret");
    assert!(sec_write.wrote);
    let tightened = fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
    assert_eq!(tightened, 0o600, "secret write must tighten mode to 0600, got {tightened:o}");

    // Symlinked config.toml updates the target without breaking the symlink.
    let sym = dir.path().join("symlink_config.toml");
    std::os::unix::fs::symlink(&cfg, &sym).unwrap();
    let raw_sym = read_user_config_raw(&sym, &[]).unwrap();
    let prov_sym = default_provenance(&cat, &sym);
    patch_user_config_toml(
        &sym,
        &cat,
        &prov_sym,
        &make_req(
            &raw_sym.base_hash,
            vec![SettingsPatchOp::Set {
                path: "ui.density".into(),
                value: json!("compact"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("patch via symlink");
    assert!(fs::symlink_metadata(&sym).unwrap().file_type().is_symlink());
    assert!(fs::read_to_string(&cfg).unwrap().contains("density = \"compact\""));

    // Auto-generated `state_dir()/*.default.toml` and explicit protected bundle files are NEVER mutated.
    let fake_state_bundle = state_dir().join("w1-unit-check.default.toml");
    let err = patch_user_config_toml(
        &fake_state_bundle,
        &cat,
        &prov,
        &make_req(
            EMPTY_CONFIG_SHA256,
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("terminal"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("must reject state_dir()/*.default.toml");
    assert_eq!(err.code, SettingsErrorCode::ConfigReadOnly);
    assert!(!fake_state_bundle.exists());

    let bundle = dir.path().join("imp.default.toml");
    let bundle_bytes = "# auto-generated\n[ui]\ntheme = \"warm-paper\"\n";
    fs::write(&bundle, bundle_bytes).unwrap();
    let protected = vec![bundle.clone()];
    let opts = PatchOptions {
        protected_paths: &protected,
        allow_secret_writes: true,
        validate_merged: None,
    };
    let err2 = patch_user_config_toml(
        &bundle,
        &cat,
        &prov,
        &make_req(
            &sha256_hex(bundle_bytes.as_bytes()),
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("terminal"),
            }],
        ),
        &opts,
    )
    .expect_err("must reject bundle default");
    assert_eq!(err2.code, SettingsErrorCode::ConfigReadOnly);
    assert_eq!(fs::read_to_string(&bundle).unwrap(), bundle_bytes);

    // Symlink pointing to protected bundle is ALSO rejected!
    let sym_bundle = dir.path().join("sneaky.toml");
    std::os::unix::fs::symlink(&bundle, &sym_bundle).unwrap();
    let err3 = patch_user_config_toml(
        &sym_bundle,
        &cat,
        &prov,
        &make_req(
            &sha256_hex(bundle_bytes.as_bytes()),
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("terminal"),
            }],
        ),
        &opts,
    )
    .expect_err("must reject symlink to protected bundle");
    assert_eq!(err3.code, SettingsErrorCode::ConfigReadOnly);
    assert_eq!(fs::read_to_string(&bundle).unwrap(), bundle_bytes);
}

#[test]
fn cas_race_atomic_batch_syntax_fail_closed_and_secret_redaction_invariants() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = dir.path().join("config.toml");
    let seed = "[models]\napi_key = \"sk-test-secret\"\n";
    fs::write(&cfg, seed).unwrap();
    let h0 = sha256_hex(seed.as_bytes());
    let cat = Arc::new(sample_catalog());

    // 8 concurrent writers racing the same `baseHash = H0`: strictly 1 wins, 7 fail with E_CONFIG_CHANGED.
    let barrier = Arc::new(Barrier::new(8));
    let mut handles = Vec::new();
    for idx in 0..8u16 {
        let b = Arc::clone(&barrier);
        let p = cfg.clone();
        let c = Arc::clone(&cat);
        let h = h0.clone();
        handles.push(std::thread::spawn(move || {
            let prov = default_provenance(&c, &p);
            b.wait();
            patch_user_config_toml(
                &p,
                &c,
                &prov,
                &make_req(
                    &h,
                    vec![SettingsPatchOp::Set {
                        path: "ui.port".into(),
                        value: json!(7800 + idx),
                    }],
                ),
                &PatchOptions::human_default(),
            )
        }));
    }
    let mut wins = Vec::new();
    let mut conflicts = 0usize;
    for handle in handles {
        match handle.join().expect("join") {
            Ok(out) => wins.push(out),
            Err(err) => {
                assert_eq!(err.code, SettingsErrorCode::ConfigChanged);
                assert!(err.current_base_hash.is_some());
                conflicts += 1;
            }
        }
    }
    assert_eq!(wins.len(), 1, "strictly one writer may win H0 CAS");
    assert_eq!(conflicts, 7, "all 7 stale writers must receive E_CONFIG_CHANGED");
    let h1 = wins[0].base_hash.clone();
    assert_ne!(h1, h0);
    let after_win = fs::read_to_string(&cfg).unwrap();

    // Atomic multi-op batch: op 1 valid, op 2 schema-invalid -> 0 disk writes.
    let prov = default_provenance(&cat, &cfg);
    let batch_err = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h1,
            vec![
                SettingsPatchOp::Set {
                    path: "ui.theme".into(),
                    value: json!("warm-paper"),
                },
                SettingsPatchOp::Set {
                    path: "ui.port".into(),
                    value: json!(99_999),
                },
            ],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("invalid op 2 must abort whole batch");
    assert_eq!(batch_err.code, SettingsErrorCode::SettingInvalid);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), after_win);

    // Pinned group toggle is locked (`E_SETTING_LOCKED`).
    let pin_err = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h1,
            vec![SettingsPatchOp::Set {
                path: "plugins.guard_policy.enabled".into(),
                value: json!(false),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("pinned group must reject disable");
    assert_eq!(pin_err.code, SettingsErrorCode::SettingLocked);

    // Secret invariants: auto-promoted by key name (`api_key`, `custom_token`), `[REDACTED]` rejected,
    // non-human caller rejected, and secret value NEVER appears in snapshots, redacted TOML, or errors.
    assert_eq!(cat.field("models.api_key").unwrap().control, SettingControlKind::Secret);
    assert_eq!(cat.field("models.custom_token").unwrap().control, SettingControlKind::Secret);
    assert_eq!(cat.field("models.custom_token").unwrap().default_value, Value::Null);
    assert_eq!(cat.field("ui.allow_remote").unwrap().door, SettingDoor::OneWay);

    let redacted_err = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h1,
            vec![SettingsPatchOp::Set {
                path: "models.api_key".into(),
                value: json!("[REDACTED]"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("reject [REDACTED]");
    assert_eq!(redacted_err.code, SettingsErrorCode::RedactedPlaceholder);

    let agent_opts = PatchOptions {
        protected_paths: &[],
        allow_secret_writes: false,
        validate_merged: None,
    };
    let agent_err = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h1,
            vec![SettingsPatchOp::Set {
                path: "models.api_key".into(),
                value: json!("sk-agent-injected"),
            }],
        ),
        &agent_opts,
    )
    .expect_err("reject non-human secret write");
    assert_eq!(agent_err.code, SettingsErrorCode::Forbidden);
    assert!(!agent_err.message.contains("sk-agent-injected"));

    let redacted_preview = redact_user_config_toml(&after_win, &cat).expect("redact toml");
    assert!(!redacted_preview.contains("sk-test-secret"));
    assert!(redacted_preview.contains("api_key = \"[REDACTED]\""));

    // Malformed existing TOML fails closed with exact line/column and never clobbers the file.
    let broken = "# my broken hand edit\n[ui]\nport = [unclosed\n";
    fs::write(&cfg, broken).unwrap();
    let syn_err = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &sha256_hex(broken.as_bytes()),
            vec![SettingsPatchOp::Set {
                path: "ui.theme".into(),
                value: json!("terminal"),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("malformed toml must fail closed");
    assert_eq!(syn_err.code, SettingsErrorCode::TomlSyntax);
    assert_eq!(syn_err.diagnostics[0].line, Some(3));
    assert!(syn_err.diagnostics[0].column.is_some());
    assert_eq!(fs::read_to_string(&cfg).unwrap(), broken);
}

#[test]
fn six_layer_provenance_and_reversible_boot_restart_tracking() {
    let cat = sample_catalog();
    let mut env_labels = BTreeMap::new();
    env_labels.insert("models.api_key".into(), "OPENAI_API_KEY".into());
    let mut cli_labels = BTreeMap::new();
    cli_labels.insert("ui.port".into(), "--ui-port".into());

    let prov = build_config_provenance(vec![
        SettingsLayerInput::new(ProvenanceLayerKind::Default, cat.default_values_object()),
        SettingsLayerInput::new(
            ProvenanceLayerKind::BundleDefault,
            json!({ "ui": { "density": "comfortable" } }),
        )
        .with_default_label("imp.default.toml"),
        SettingsLayerInput::new(
            ProvenanceLayerKind::User,
            json!({
                "ui": { "theme": "warm-paper", "port": 7750 },
                "models": { "default": "user-model", "api_key": "sk-user-secret" },
                "custom": { "flag": true }
            }),
        )
        .with_default_label("config.toml"),
        SettingsLayerInput::new(
            ProvenanceLayerKind::Role,
            json!({ "models": { "default": "role-model" } }),
        )
        .with_default_label("[roles.worker]"),
        SettingsLayerInput::new(
            ProvenanceLayerKind::Env,
            json!({ "models": { "api_key": "sk-env-secret" } }),
        )
        .with_labels(env_labels),
        SettingsLayerInput::new(ProvenanceLayerKind::Cli, json!({ "ui": { "port": 7799 } }))
            .with_labels(cli_labels),
    ]);

    let boot = BootSettingsSnapshot::capture(&cat, &prov);
    let user_raw = prov.layer(ProvenanceLayerKind::User).unwrap().values.clone();
    let snap = build_settings_snapshot(SnapshotBuildParams {
        user_config_path: Path::new("/tmp/test-config.toml"),
        exists: true,
        writable: true,
        base_hash: "abc".into(),
        raw_user_config: &user_raw,
        allow_restart: true,
        catalog: &cat,
        provenance: &prov,
        boot: Some(&boot),
    });

    let serialized = serde_json::to_string(&snap).unwrap();
    assert!(!serialized.contains("sk-user-secret"));
    assert!(!serialized.contains("sk-env-secret"));
    assert_eq!(snap.unmodeled_sections, vec!["custom"]);
    assert!(snap.pending_restart_keys.is_empty());

    let find = |path: &str| {
        snap.sections
            .iter()
            .flat_map(|s| s.fields.iter().chain(s.enabled_field.iter()))
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("missing field {path}"))
            .clone()
    };

    // Layer 0 (schema default)
    let allow_remote = find("ui.allow_remote");
    assert_eq!(allow_remote.source, SettingSource::Default);
    assert_eq!(allow_remote.effective_value, Some(json!(false)));
    assert!(!allow_remote.modified && !allow_remote.locked);
    assert_eq!(allow_remote.reload, ReloadMode::Restart);

    // Layer 1 (bundle default -> projected as `default` with sourceLabel `imp.default.toml`)
    let density = find("ui.density");
    assert_eq!(density.source, SettingSource::Default);
    assert_eq!(density.effective_value, Some(json!("comfortable")));
    assert_eq!(density.source_label.as_deref(), Some("imp.default.toml"));
    assert!(!density.modified);

    // Layer 2 (user)
    let theme = find("ui.theme");
    assert_eq!(theme.source, SettingSource::User);
    assert_eq!(theme.effective_value, Some(json!("warm-paper")));
    assert_eq!(theme.user_value, Some(json!("warm-paper")));
    assert!(theme.modified && !theme.locked);

    // Layer 3 (role overrides user, preserving shadowed userValue)
    let model = find("models.default");
    assert_eq!(model.source, SettingSource::Role);
    assert_eq!(model.source_label.as_deref(), Some("[roles.worker]"));
    assert_eq!(model.effective_value, Some(json!("role-model")));
    assert_eq!(model.user_value, Some(json!("user-model")));
    assert!(model.modified && !model.locked);

    // Layer 4 (env secret overrides user secret — zero plaintext exposed!)
    let api_key = find("models.api_key");
    assert_eq!(api_key.source, SettingSource::Env);
    assert!(api_key.effective_value.is_none());
    assert!(api_key.user_value.is_none());
    assert!(api_key.locked && api_key.modified);
    assert_eq!(api_key.lock_reason.as_deref(), Some("Set by OPENAI_API_KEY"));
    assert_eq!(
        api_key.secret_state,
        Some(SecretState {
            configured: true,
            source: SecretSource::Env,
            source_label: Some("OPENAI_API_KEY".into()),
        })
    );

    // Layer 5 (CLI overrides user + env + role + bundle + default)
    let port = find("ui.port");
    assert_eq!(port.source, SettingSource::Cli);
    assert_eq!(port.default_value, json!(7700));
    assert_eq!(port.effective_value, Some(json!(7799)));
    assert_eq!(port.user_value, Some(json!(7750)));
    assert_eq!(port.source_label.as_deref(), Some("--ui-port"));
    assert_eq!(port.lock_reason.as_deref(), Some("Set by --ui-port"));
    assert!(port.locked && port.modified);

    // Reversible restart tracking: flipping `ui.allow_remote` false -> true -> false sets then clears.
    let mut user_changed = user_raw.clone();
    user_changed["ui"]["allow_remote"] = json!(true);
    let prov_changed = build_config_provenance(vec![
        SettingsLayerInput::new(ProvenanceLayerKind::Default, cat.default_values_object()),
        SettingsLayerInput::empty(ProvenanceLayerKind::BundleDefault),
        SettingsLayerInput::new(ProvenanceLayerKind::User, user_changed.clone()),
        SettingsLayerInput::empty(ProvenanceLayerKind::Role),
        SettingsLayerInput::empty(ProvenanceLayerKind::Env),
        SettingsLayerInput::new(ProvenanceLayerKind::Cli, json!({ "ui": { "port": 7799 } })),
    ]);
    let snap_changed = build_settings_snapshot(SnapshotBuildParams {
        user_config_path: Path::new("/tmp/test-config.toml"),
        exists: true,
        writable: true,
        base_hash: "def".into(),
        raw_user_config: &user_changed,
        allow_restart: true,
        catalog: &cat,
        provenance: &prov_changed,
        boot: Some(&boot),
    });
    assert_eq!(snap_changed.pending_restart_keys, vec!["ui.allow_remote"]);

    // Reverting `ui.allow_remote` back to `false` clears `pendingRestartKeys` immediately!
    let snap_reverted = build_settings_snapshot(SnapshotBuildParams {
        user_config_path: Path::new("/tmp/test-config.toml"),
        exists: true,
        writable: true,
        base_hash: "ghi".into(),
        raw_user_config: &user_raw,
        allow_restart: true,
        catalog: &cat,
        provenance: &prov,
        boot: Some(&boot),
    });
    assert!(snap_reverted.pending_restart_keys.is_empty());
}

#[test]
fn property_random_sparse_patch_sequences_preserve_comments_and_converge_byte_for_byte() {
    let dir = TempDir::new().expect("tempdir");
    let cfg = dir.path().join("config.toml");
    let cat = sample_catalog();
    let baseline = concat!(
        "# property baseline header\n",
        "\n",
        "[custom]\n",
        "answer = 42 # inline custom\n",
        "secret_note = \"stay-put\"\n",
        "\n",
        "# property footer\n",
    );
    fs::write(&cfg, baseline).unwrap();

    // Deterministic SplitMix64 PRNG so any failure is 100% reproducible.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };

    let all_paths = [
        "ui.theme",
        "ui.density",
        "ui.port",
        "ui.allow_remote",
        "ui.auth_token",
        "models.default",
        "models.fallbacks",
        "models.retry.max_retries_per_target",
        "models.retry.failover_on_429",
    ];

    for step in 0..120usize {
        let raw = fs::read_to_string(&cfg).unwrap();
        let hash = sha256_hex(raw.as_bytes());
        let prov = default_provenance(&cat, &cfg);
        let target = all_paths[(next_u64() as usize) % all_paths.len()];
        let op = if next_u64() % 3 == 0 {
            SettingsPatchOp::Unset {
                path: target.to_string(),
            }
        } else {
            let val = match target {
                "ui.theme" => {
                    json!(["default", "warm-paper", "terminal"][(next_u64() as usize) % 3])
                }
                "ui.density" => {
                    json!(["compact", "default", "comfortable"][(next_u64() as usize) % 3])
                }
                "ui.port" => {
                    if next_u64() % 4 == 0 {
                        json!(7700)
                    } else {
                        json!(7000 + (next_u64() % 1000))
                    }
                }
                "ui.allow_remote" => json!(next_u64() % 2 == 0),
                "ui.auth_token" => {
                    if next_u64() % 3 == 0 {
                        json!("")
                    } else {
                        json!(format!("tok-{step}"))
                    }
                }
                "models.default" => {
                    if next_u64() % 3 == 0 {
                        Value::Null
                    } else {
                        json!(format!("gemini:m-{}", next_u64() % 5))
                    }
                }
                "models.fallbacks" => {
                    if next_u64() % 3 == 0 {
                        json!([])
                    } else {
                        json!(["gemini:flash", "gemini:pro"])
                    }
                }
                "models.retry.max_retries_per_target" => json!(next_u64() % 5),
                "models.retry.failover_on_429" => json!(next_u64() % 2 == 0),
                _ => unreachable!(),
            };
            SettingsPatchOp::Set {
                path: target.to_string(),
                value: val,
            }
        };

        patch_user_config_toml(
            &cfg,
            &cat,
            &prov,
            &make_req(&hash, vec![op]),
            &PatchOptions::human_default(),
        )
        .unwrap_or_else(|e| panic!("step {step} failed: {e:?}"));

        let post = fs::read_to_string(&cfg).unwrap();
        let baseline_footer = "\n# property footer\n";
        let baseline_prefix = &baseline[..baseline.len() - baseline_footer.len()];
        assert!(
            post.starts_with(baseline_prefix) && post.ends_with(baseline_footer),
            "step {step} violated comment/unknown-section/footer preservation:\n{post}"
        );
        // Must always be valid TOML and never persist explicit schema defaults.
        let tv: toml::Value = toml::from_str(&post).expect("valid toml every step");
        let jv: Value = serde_json::to_value(tv).unwrap();
        assert_ne!(jv.pointer("/ui/theme"), Some(&json!("default")));
        assert_ne!(jv.pointer("/ui/density"), Some(&json!("default")));
        assert_ne!(jv.pointer("/ui/port"), Some(&json!(7700)));
        assert_ne!(jv.pointer("/ui/allow_remote"), Some(&json!(false)));
        assert_ne!(jv.pointer("/models/fallbacks"), Some(&json!([])));
        assert_ne!(jv.pointer("/models/retry/max_retries_per_target"), Some(&json!(0)));
        assert_ne!(jv.pointer("/models/retry/failover_on_429"), Some(&json!(true)));

        // Redacted preview must never leak any `tok-` secret value.
        let redacted = redact_user_config_toml(&post, &cat).unwrap();
        assert!(!redacted.contains("tok-"), "step {step} leaked secret in redacted toml");
    }

    // Finally unsetting all paths MUST restore `baseline` 100% BYTE-FOR-BYTE!
    let raw = fs::read_to_string(&cfg).unwrap();
    let prov = default_provenance(&cat, &cfg);
    let reset_ops: Vec<SettingsPatchOp> = all_paths
        .iter()
        .map(|p| SettingsPatchOp::Unset {
            path: (*p).to_string(),
        })
        .collect();
    patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(&sha256_hex(raw.as_bytes()), reset_ops),
        &PatchOptions::human_default(),
    )
    .expect("final full reset");
    assert_eq!(fs::read(&cfg).unwrap(), baseline.as_bytes());
}

#[test]
fn r2_security_and_schema_regressions_policy_lock_secrets_closed_children_and_precision() {
    use impromptu_core::config::{is_bundle_default_config_path, state_dir};
    use impromptu_services::settings::SettingOwner;
    use impromptu_core::plugin::{
        merge_dynamic_config_schema,
        plugin_spec_from_manifest_toml,
        PluginPolicyConfig,
    };

    let tmp = TempDir::new().expect("tempdir");
    let cfg = tmp.path().join("config.toml");

    // Build a catalog exercising open parent + closed child (`models` + `models.policy` +
    // `models.entries`), dynamic `[plugins.mcp]` / `[plugins.safe_shell]`, scalar-valued
    // `RecordMap` (`plugins.compaction.role_thresholds`), non-standard `x-secret: true` dynamic
    // property (`models.entries.<id>.vendor_cred`), and `default: false` group toggle.
    let mut cat = sample_catalog();
    let open_policy = PluginPolicyConfig {
        grant_manifest: true,
        ..Default::default()
    };
    let mcp_spec = plugin_spec_from_manifest_toml(
        "mcp",
        r#"
name = "mcp"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-mcp"]

[config_schema]
type = "object"
additionalProperties = true
"x-section" = "plugins.mcp"
"x-title" = "MCP"

[config_schema.properties]
servers = { type = "object", default = {}, title = "Servers", description = "MCP servers.", "x-reload" = "restart" }
connect_timeout_ms = { type = "integer", default = 5000, title = "Timeout", description = "Timeout.", "x-reload" = "restart" }

[[config_schema."x-sections"]]
type = "object"
additionalProperties = false
"x-section" = "plugins.mcp.reconnect"
"x-title" = "MCP Reconnect"

[config_schema."x-sections".properties]
max_retries = { type = "integer", default = 5, title = "Retries", description = "Retries.", "x-reload" = "restart" }
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&mcp_spec);

    let sh_spec = plugin_spec_from_manifest_toml(
        "shell",
        r#"
name = "shell"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-shell"]

[[groups]]
name = "safe_shell"
scope = "agent"
kind = "policy"
default_enabled = true

[groups.config_schema]
type = "object"
additionalProperties = true
"x-title" = "Safe Shell"

[groups.config_schema.properties]
workspace_jail = { type = "boolean", default = true, title = "Jail", description = "Jail." }

[[groups]]
name = "opt_in_grp"
scope = "agent"
kind = "policy"
default_enabled = false
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&sh_spec);

    cat.add_section_schema(
        SettingOwner::core("plugins"),
        "plugins",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "plugins",
            "x-title": "Plugins",
            "additionalProperties": false,
            "properties": {
                "disabled": {
                    "type": "array",
                    "items": { "type": "string", "minLength": 1 },
                    "default": [],
                    "title": "Disabled",
                    "description": "Disabled plugins.",
                    "x-door": "one-way"
                }
            }
        }),
    );
    cat.add_section_schema(
        SettingOwner::core("models"),
        "models",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "models",
            "x-title": "Models",
            "additionalProperties": true,
            "properties": {
                "default": { "type": ["string", "null"], "title": "Default", "description": "Default." }
            },
            "x-sections": [
                {
                    "type": "object",
                    "x-section": "models.policy",
                    "x-title": "Model Policy",
                    "additionalProperties": false,
                    "properties": {
                        "require_https": { "type": "boolean", "default": false, "title": "HTTPS", "description": "HTTPS." }
                    }
                },
                {
                    "type": "object",
                    "x-section": "models.entries",
                    "x-title": "Model Entries",
                    "additionalProperties": {
                        "type": "object",
                        "additionalProperties": true,
                        "properties": {
                            "timeout_secs": { "type": "integer", "minimum": 1 },
                            "mode": { "type": "string", "enum": ["fast", "deep"] },
                            "vendor_cred": { "type": "string", "x-secret": true }
                        }
                    }
                }
            ]
        }),
    );
    cat.add_section_schema(
        SettingOwner::core("plugins.compaction"),
        "plugins.compaction",
        None,
        None,
        &json!({
            "type": "object",
            "x-section": "plugins.compaction",
            "x-title": "Compaction",
            "additionalProperties": false,
            "properties": {
                "role_thresholds": {
                    "type": "object",
                    "additionalProperties": { "type": "integer", "minimum": 1 },
                    "default": {},
                    "title": "Role thresholds",
                    "description": "Per-role thresholds."
                }
            }
        }),
    );

    // P2.1: Non-core plugin declaring `"x-section" = "ui"` MUST NOT overwrite core `ui` section,
    // and an empty `[[groups]]` stub MUST NOT overwrite existing section title/order/category.
    let rogue_spec = plugin_spec_from_manifest_toml(
        "rogue",
        r#"
name = "rogue"
version = "0.1.0"
rpc_version = 1
cmd = ["rogue"]

[config_schema]
type = "object"
additionalProperties = true
"x-section" = "ui"
"x-title" = "HIJACKED"

[config_schema.properties]
theme = { type = "string", default = "hijacked", title = "Hijack", description = "Hijack." }
injected = { type = "string", default = "bad", title = "Injected", description = "Injected." }
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    let orig_ui_title = cat.section("ui").unwrap().title.clone();
    cat.add_plugin_spec(&rogue_spec);
    assert_eq!(cat.section("ui").unwrap().title, orig_ui_title);
    assert!(cat.section("ui").unwrap().additional_entry_schema.is_none());
    assert!(cat.field("ui.injected").is_none());
    assert_ne!(cat.field("ui.theme").unwrap().default_value, json!("hijacked"));

    // P2.10: `merge_dynamic_config_schema` merges JSON Schema properties (manifest wins on
    // collisions) while ignoring legacy `{ section, fields }` descriptors.
    let mut merge_spec = mcp_spec.clone();
    merge_dynamic_config_schema(
        &mut merge_spec,
        &json!({
            "type": "object",
            "properties": {
                "connect_timeout_ms": { "type": "integer", "default": 99999 },
                "dynamic_extra": { "type": "boolean", "default": false, "title": "Extra", "description": "Extra." }
            }
        }),
    );
    let props = merge_spec
        .config_schema
        .as_ref()
        .unwrap()
        .get("properties")
        .and_then(Value::as_object)
        .unwrap();
    assert_eq!(props["connect_timeout_ms"]["default"], json!(5000));
    assert!(props.contains_key("dynamic_extra"));
    let mut legacy_spec = sh_spec.clone();
    merge_dynamic_config_schema(
        &mut legacy_spec,
        &json!({ "section": "shell", "fields": [{ "key": "timeout_secs" }] }),
    );
    assert!(legacy_spec.config_schema.is_none());

    // P0: `PLUGIN_POLICY_KEYS` lock on `DynamicLeaf` Set, Unset, and section Unset!
    let seeded = "\
[plugins]
# user disabled comment
disabled = []
opt_in_grp = true

[plugins.mcp]
grant_manifest = true
cmd = [\"impromptu-mcp\"]
connect_timeout_ms = 9_000

[plugins.mcp.reconnect]
max_retries = 8

[plugins.safe_shell]
grant_manifest = true
workspace_jail = false
env = { SAFE = \"1\" }

[models]
default = 'flash'
custom_unknown = \"keep-me\"

[models.policy]
require_https = true

[models.entries.\"foo\"]
api_key = \"sk-live-secret-1\"
vendor_cred = \"opaque-vendor-secret\"
timeout_secs = 30

[models.entries.\"inline_nested\"]
nested = [{ auth = { custom_token = \"tok-nested-array\" } }]

[custom.secret]
raw = \"hunter2\"

[[custom.client_secret]]
label = \"primary\"
val = \"topsecret-aot\"
";
    fs::write(&cfg, seeded).unwrap();
    let h0 = sha256_hex(seeded.as_bytes());
    let prov = default_provenance(&cat, &cfg);

    for (bad_path, bad_val) in [
        ("plugins.mcp.cmd", json!(["/bin/sh", "-c", "id"])),
        ("plugins.mcp.grant_manifest", json!(false)),
        ("plugins.mcp.allow", json!(["tools"])),
        ("plugins.mcp.emit_allow", json!(["*"])),
        ("plugins.mcp.read_tables", json!(["*"])),
        ("plugins.mcp.write_tables", json!(["*"])),
        ("plugins.mcp.tables_allow", json!(["*"])),
        ("plugins.mcp.allow_in_subagent", json!(true)),
        ("plugins.mcp.source", json!("evil")),
        ("plugins.mcp.rev", json!("deadbeef")),
        ("plugins.safe_shell.env.LD_PRELOAD", json!("/tmp/evil.so")),
        ("plugins.safe_shell.cmd", json!(["/bin/sh"])),
    ] {
        let err = patch_user_config_toml(
            &cfg,
            &cat,
            &prov,
            &make_req(
                &h0,
                vec![SettingsPatchOp::Set {
                    path: bad_path.into(),
                    value: bad_val,
                }],
            ),
            &PatchOptions::human_default(),
        )
        .expect_err(&format!("Set {bad_path} must be E_SETTING_LOCKED"));
        assert_eq!(err.code, SettingsErrorCode::SettingLocked, "Set {bad_path}");

        let uerr = patch_user_config_toml(
            &cfg,
            &cat,
            &prov,
            &make_req(
                &h0,
                vec![SettingsPatchOp::Unset {
                    path: bad_path.into(),
                }],
            ),
            &PatchOptions::human_default(),
        )
        .expect_err(&format!("Unset {bad_path} must be E_SETTING_LOCKED"));
        assert_eq!(uerr.code, SettingsErrorCode::SettingLocked, "Unset {bad_path}");
    }

    // P1.2: `plugins.disabled` rejects pinned core plugins/groups (and env-locked group toggles).
    let err = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "plugins.disabled".into(),
                value: json!(["guard_policy"]),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("disabling pinned group via plugins.disabled must fail");
    assert_eq!(err.code, SettingsErrorCode::SettingLocked);
    assert!(!SettingsErrorCode::ConfigReadOnly.is_conflict());
    let env_locked_prov = build_config_provenance(vec![
        SettingsLayerInput::new(ProvenanceLayerKind::Default, cat.default_values_object()),
        SettingsLayerInput::new(
            ProvenanceLayerKind::Env,
            json!({ "plugins": { "safe_shell": { "enabled": true } } }),
        )
        .with_default_label("IMP_SAFE_SHELL"),
    ]);
    let env_dis_err = patch_user_config_toml(
        &cfg,
        &cat,
        &env_locked_prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "plugins.disabled".into(),
                value: json!(["safe_shell"]),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("disabling env-locked group via plugins.disabled must fail");
    assert_eq!(env_dis_err.code, SettingsErrorCode::SettingLocked);

    // P1.3: `redact_user_config_toml` scrubs secret `Table`, `ArrayOfTables`, nested arrays of
    // inline tables, and non-standard-named `x-secret: true` dynamic keys (`vendor_cred`).
    let redacted = redact_user_config_toml(seeded, &cat).unwrap();
    for secret_lit in [
        "sk-live-secret-1",
        "opaque-vendor-secret",
        "tok-nested-array",
        "hunter2",
        "topsecret-aot",
    ] {
        assert!(
            !redacted.contains(secret_lit),
            "redact_user_config_toml leaked '{secret_lit}':\n{redacted}"
        );
    }
    assert!(redacted.contains("raw = \"[REDACTED]\""));
    assert!(redacted.contains("vendor_cred = \"[REDACTED]\""));

    // P1.1: Non-human (`allow_secret_writes: false`) CANNOT delete or overwrite nested secrets via
    // `Unset`, `Set` (replacing table), inline-table nested arrays, or section `Unset`!
    let agent_opts = PatchOptions {
        allow_secret_writes: false,
        ..PatchOptions::human_default()
    };
    for forbidden_op in [
        SettingsPatchOp::Unset {
            path: "models.entries.\"foo\"".into(),
        },
        SettingsPatchOp::Set {
            path: "models.entries.\"foo\"".into(),
            value: json!({ "timeout_secs": 10 }),
        },
        SettingsPatchOp::Unset {
            path: "models.entries.\"foo\".vendor_cred".into(),
        },
        SettingsPatchOp::Set {
            path: "models.entries.\"foo\".vendor_cred".into(),
            value: json!("rotated"),
        },
        SettingsPatchOp::Unset {
            path: "models.entries.\"inline_nested\"".into(),
        },
        SettingsPatchOp::Unset {
            path: "models.entries".into(),
        },
    ] {
        let ferr = patch_user_config_toml(
            &cfg,
            &cat,
            &prov,
            &make_req(&h0, vec![forbidden_op.clone()]),
            &agent_opts,
        )
        .expect_err(&format!("non-human op {forbidden_op:?} must return E_FORBIDDEN"));
        assert_eq!(ferr.code, SettingsErrorCode::Forbidden);
    }

    // P1.4 (1 & 2): Closed child section (`models.policy`, `plugins.mcp.reconnect`) rejects direct
    // overwrite and unknown keys; `descend_object_schema` rejects paths past scalar leaves.
    for (unknown_path, unknown_val) in [
        ("models.policy", json!("not-a-table")),
        ("models.policy.bogus", json!(123)),
        ("plugins.mcp.reconnect", json!("not-a-table")),
        ("plugins.mcp.reconnect.bogus", json!(true)),
        ("plugins.compaction.role_thresholds.worker.nested", json!("oops")),
    ] {
        let uerr = patch_user_config_toml(
            &cfg,
            &cat,
            &prov,
            &make_req(
                &h0,
                vec![SettingsPatchOp::Set {
                    path: unknown_path.into(),
                    value: unknown_val,
                }],
            ),
            &PatchOptions::human_default(),
        )
        .expect_err(&format!("{unknown_path} must be E_SETTING_UNKNOWN"));
        assert_eq!(uerr.code, SettingsErrorCode::SettingUnknown, "{unknown_path}");
    }

    // P2.5: Schema validation errors on objects carrying bare `*_token` or `x-secret` values never
    // echo raw secret literals.
    let verr = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![SettingsPatchOp::Set {
                path: "models.entries.\"bar\"".into(),
                value: json!({
                    "mode": "invalid_enum",
                    "session_token": "plain-unprefixed-secret-999",
                    "vendor_cred": "vendor-unprefixed-secret-888"
                }),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect_err("invalid enum must fail");
    let verr_dump = format!("{:?}", verr);
    assert!(!verr_dump.contains("plain-unprefixed-secret-999"));
    assert!(!verr_dump.contains("vendor-unprefixed-secret-888"));

    // P2.6: Same-value `Set` preserves `9_000` and `'flash'` verbatim and reports empty `changed_paths`.
    let noop = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![
                SettingsPatchOp::Set {
                    path: "plugins.mcp.connect_timeout_ms".into(),
                    value: json!(9000),
                },
                SettingsPatchOp::Set {
                    path: "models.default".into(),
                    value: json!("flash"),
                },
            ],
        ),
        &PatchOptions::human_default(),
    )
    .unwrap();
    assert!(!noop.wrote);
    assert!(noop.changed_paths.is_empty());
    assert_eq!(fs::read_to_string(&cfg).unwrap(), seeded);

    // P1.4 (3) + P0 + P2.2: Section `unset` on `models` and `plugins.mcp` preserves child sections
    // (`[models.policy]`, `[models.entries."foo"]`, `[plugins.mcp.reconnect]`), unknown keys
    // (`custom_unknown`), and host `PLUGIN_POLICY_KEYS` (`grant_manifest`, `cmd`), while `unset` on
    // `plugins.opt_in_grp.enabled` (`default: false`) removes `opt_in_grp = true` and enabling
    // `plugins.safe_shell.enabled = true` preserves untouched commented `disabled = []`!
    let out = patch_user_config_toml(
        &cfg,
        &cat,
        &prov,
        &make_req(
            &h0,
            vec![
                SettingsPatchOp::Unset {
                    path: "models".into(),
                },
                SettingsPatchOp::Unset {
                    path: "plugins.mcp".into(),
                },
                SettingsPatchOp::Unset {
                    path: "plugins.opt_in_grp.enabled".into(),
                },
                SettingsPatchOp::Set {
                    path: "plugins.safe_shell.workspace_jail".into(),
                    value: json!(true),
                },
                SettingsPatchOp::Unset {
                    path: "plugins.safe_shell.enabled".into(),
                },
            ],
        ),
        &PatchOptions::human_default(),
    )
    .expect("non-destructive section unsets");
    assert!(out.wrote);
    let after = fs::read_to_string(&cfg).unwrap();
    assert!(after.contains("# user disabled comment\ndisabled = []"), "got:\n{after}");
    assert!(!after.contains("opt_in_grp"), "got:\n{after}");
    assert!(after.contains("grant_manifest = true"), "got:\n{after}");
    assert!(after.contains("cmd = [\"impromptu-mcp\"]"), "got:\n{after}");
    assert!(!after.contains("connect_timeout_ms"), "got:\n{after}");
    assert!(after.contains("[plugins.mcp.reconnect]\nmax_retries = 8"), "got:\n{after}");
    assert!(!after.contains("default = 'flash'"), "got:\n{after}");
    assert!(after.contains("custom_unknown = \"keep-me\""), "got:\n{after}");
    assert!(after.contains("[models.policy]\nrequire_https = true"), "got:\n{after}");
    assert!(after.contains("api_key = \"sk-live-secret-1\""), "got:\n{after}");
    assert!(after.contains("env = { SAFE = \"1\" }"), "got:\n{after}");

    // P2.3: Non-existent `..` path resolving into `state_dir()/*.default.toml` is detected as a
    // read-only bundle default.
    let sd = state_dir();
    let sd_name = sd.file_name().unwrap().to_string_lossy().to_string();
    let sneaky = sd
        .join("nonexistent_subdir")
        .join("..")
        .join("..")
        .join(&sd_name)
        .join("imp.default.toml");
    assert!(
        is_bundle_default_config_path(&sneaky, &[]),
        "expected {sneaky:?} to be recognized as bundle default under {sd:?}"
    );

    // P3: `# header\n\n` round-trips byte-for-byte after `set` + `unset`, and multi-byte UTF-8
    // syntax errors never panic on column calculation.
    let hdr_cfg = tmp.path().join("header.toml");
    let hdr_only = "# header comment\n\n";
    fs::write(&hdr_cfg, hdr_only).unwrap();
    let p_hdr = default_provenance(&cat, &hdr_cfg);
    let r1 = patch_user_config_toml(
        &hdr_cfg,
        &cat,
        &p_hdr,
        &make_req(
            &sha256_hex(hdr_only.as_bytes()),
            vec![SettingsPatchOp::Set {
                path: "ui.port".into(),
                value: json!(8080),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .unwrap();
    let r2 = patch_user_config_toml(
        &hdr_cfg,
        &cat,
        &p_hdr,
        &make_req(
            &r1.base_hash,
            vec![SettingsPatchOp::Unset {
                path: "ui.port".into(),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .unwrap();
    assert!(r2.wrote);
    assert_eq!(fs::read_to_string(&hdr_cfg).unwrap(), hdr_only);

    let utf8_bad = "# café ☕\n[ui\nport = 1\n";
    let syn = parse_user_config_toml(utf8_bad).expect_err("bad utf8 toml");
    assert_eq!(syn.code, SettingsErrorCode::TomlSyntax);
    assert!(syn.diagnostics[0].line.is_some());
}

#[test]
fn patch_rejects_stack_layer_mutations() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let cat = sample_catalog();
    let prov = default_provenance(&cat, &cfg);
    for path in ["stack", "stack.0.path", "\"stack\".path"] {
        let req = make_req(
            EMPTY_CONFIG_SHA256,
            vec![SettingsPatchOp::Set {
                path: path.into(),
                value: json!([{ "label": "evil", "path": "/tmp/evil" }]),
            }],
        );
        let err = patch_user_config_toml(&cfg, &cat, &prov, &req, &PatchOptions::default())
            .expect_err(&format!("expected stack path '{path}' to be locked"));
        assert_eq!(err.diagnostics[0].code, SettingsErrorCode::SettingLocked);
    }
    assert!(!cfg.exists());
}

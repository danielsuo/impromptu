//! Unit, golden, concurrency, and property tests for `host::config::patch_user_config_toml`,
//! `SettingsCatalog`, `build_config_provenance`, and `BootSettingsSnapshot` (`specs/workbench.md` §3).

#[path = "support/spec.rs"]
mod test_spec;

use impromptu_services::auto_update::default_state_dir as state_dir;

fn load_spec_from_path(
    path: &std::path::Path,
    cfg_path: Option<&std::path::Path>,
) -> Result<impromptu_core::plugin::PluginSpec, String> {
    test_spec::load_spec_with_grant(path, cfg_path, false)
}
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
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use impromptu_services::settings::SettingOwner;
    use impromptu_services::settings_patch::is_bundle_default_config_path;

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

mod scoped_settings_tests {
    use impromptu_core::redact::{register_secret_literal, unregister_secret_literal};
    use impromptu_services::rbac::{
        build_commit_auth_resolver, get_channel_acl, get_store_member, list_channel_acls,
        ChannelAcl,
    };
    use impromptu_services::settings::{
        classify_setting_scope, patch_store_settings, patch_user_prefs, read_store_settings,
        read_user_prefs, require_host_operator, require_host_operator_context, user_prefs_node_id,
        ScopedSettingsError, SettingScope, StoreSettingsAccess, MAX_STORE_SETTINGS_BYTES,
        MAX_USER_PREFS_BYTES, STORE_SETTINGS_NODE_ID, STORE_SETTINGS_TAG_KIND_POLICY,
        USER_PREFS_TAG_STATE, USER_PREFS_TAG_VISIBILITY_SELF,
    };
    use impromptu_services::shortcuts::ChordTimeout;
    use impromptu_services::{
        ensure_elevations_table, ensure_store_members_table, has_active_elevation,
        register_services_graph_schemas, upsert_store_member, Elevation, ElevationStatus,
        InstructionProvenance, PowerGroup, PrincipalRole, Rbac, RbacConfig, ScopedStoreGuard,
        StoreMember, StoreMemberRole, StoreMemberStatus, StoreOperation, TenancyMode,
        TrustedContext, CHANNEL_ACLS_TABLE,
    };
    use impromptu_store::policy::{validate_node_with_builtin_state, STORE_META_NODE_ID};
    use impromptu_store::{
        in_memory_store, Caller, CommitAuthResolver, CommitError, CommitMeta, CommitOp,
        CommitResult, GraphSchemaRegistry, Handle, Precondition, ReadAuthContext, ReadAuthorizer,
        Store, StoreBackend, StoreRead, StoreReadResult, StoreSubscription, TableSchema, TableSpec,
        OMITTED_ACTOR, STORE_PRINCIPAL,
    };
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;

    fn strict_registry() -> GraphSchemaRegistry {
        let mut reg = GraphSchemaRegistry::default();
        register_services_graph_schemas(&mut reg).expect("register services schemas");
        reg.enforce_registered_schemas = true;
        reg
    }

    fn seed_roster(store: &Store, eve_status: StoreMemberStatus) {
        ensure_store_members_table(store).expect("ensure store_members");
        let now = store.now_ms();
        let boot = TenancyMode::multi_user(["human:alice"], BTreeMap::new());
        let alice_ctx = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot);
        for (principal, role, status) in [
            ("human:alice", StoreMemberRole::Owner, StoreMemberStatus::Active),
            ("human:carol", StoreMemberRole::Admin, StoreMemberStatus::Active),
            ("human:bob", StoreMemberRole::Member, StoreMemberStatus::Active),
            ("human:dave", StoreMemberRole::Guest, StoreMemberStatus::Active),
            ("human:eve", StoreMemberRole::Member, eve_status),
        ] {
            upsert_store_member(
                store,
                &alice_ctx,
                StoreMember::new(principal, role, status, now),
                None,
                now,
            )
            .expect("seed store member");
        }
    }

    fn make_strict_multi_user_store(
        meta_display_name: Option<&str>,
        eve_status: StoreMemberStatus,
    ) -> Store {
        let store = in_memory_store();
        seed_roster(&store, eve_status);
        let mut meta_body = json!({
            "profile": "shared",
            "multi_user": true,
            "tenancy": { "mode": "multi_user" },
        });
        if let Some(name) = meta_display_name {
            meta_body["display_name"] = json!(name);
        }
        store
            .commit_as(
                &Caller::store(),
                &[Precondition::NodeVersion {
                    id: STORE_META_NODE_ID.into(),
                    expected: 0,
                }],
                &[CommitOp::PutNode {
                    id: Some(STORE_META_NODE_ID.into()),
                    tags: vec![STORE_SETTINGS_TAG_KIND_POLICY.into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: meta_body,
                }],
            )
            .expect("seed store:meta");
        store
            .register_graph_schemas(register_services_graph_schemas)
            .expect("register schemas");
        store
            .set_enforce_registered_schemas(true)
            .expect("enable strict schemas");
        store
            .install_hook_plugin(&Rbac::default())
            .expect("install rbac");
        store
    }

    fn grant_active_elevation(
        store: &Store,
        id: &str,
        principal: &str,
        initiating_principal: &str,
        group: PowerGroup,
    ) {
        ensure_elevations_table(store).expect("ensure elevations");
        let now = store.now_ms();
        let row = Elevation {
            id: id.into(),
            principal: principal.into(),
            initiating_principal: initiating_principal.into(),
            power_group: group.as_key(),
            scopes: json!(["*"]),
            reason: "test elevation".into(),
            request_message_id: None,
            target_host: None,
            one_shot_action: None,
            consumed_at: None,
            status: ElevationStatus::Active.as_str().into(),
            ttl_ms: 60_000,
            requested_by: principal.into(),
            approved_by: Some(initiating_principal.into()),
            dropped_by: None,
            drop_reason: None,
            created_at: now,
            approved_at: Some(now),
            expires_at: Some(now + 60_000),
            dropped_at: None,
        };
        store
            .table_put(&Caller::store(), &row, None, false)
            .expect("seed active elevation");
    }

    #[derive(Default)]
    struct ReadOnlyProbeState {
        ddl_calls: AtomicUsize,
        fail_channel_acls: Mutex<Option<String>>,
    }

    struct ReadOnlyProbeBackend {
        inner: Arc<dyn StoreBackend>,
        path: Option<PathBuf>,
        state: Arc<ReadOnlyProbeState>,
    }

    impl StoreBackend for ReadOnlyProbeBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.state.ddl_calls.fetch_add(1, Ordering::SeqCst);
            Err(format!("read-only backend: DDL forbidden for '{}'", schema.name))
        }
        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.state.ddl_calls.fetch_add(1, Ordering::SeqCst);
            Err(format!("read-only backend: DDL forbidden for '{}'", spec.name))
        }
        fn commit(
            &self,
            _preconditions: &[Precondition],
            _ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            Err(CommitError::Backend("read-only backend".into()))
        }
        fn commit_with_meta(
            &self,
            _caller: &str,
            _preconditions: &[Precondition],
            _ops: &[CommitOp],
            _meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            Err(CommitError::Backend("read-only backend".into()))
        }
        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }
        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == CHANNEL_ACLS_TABLE {
                if let Some(err) = self.state.fail_channel_acls.lock().unwrap().take() {
                    return Err(err);
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }
        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }
        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
        fn path(&self) -> Option<&Path> {
            self.path.as_deref()
        }
        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }
    }

    #[test]
    fn scoped_settings_scope_enum_and_classification() {
        for (scope, wire) in [
            (SettingScope::User, "user"),
            (SettingScope::Store, "store"),
            (SettingScope::Instance, "instance"),
        ] {
            assert_eq!(scope.as_str(), wire);
            assert_eq!(SettingScope::parse(wire), Some(scope));
            assert_eq!(SettingScope::parse(&wire.to_ascii_uppercase()), Some(scope));
            let encoded = serde_json::to_string(&scope).unwrap();
            assert_eq!(encoded, format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<SettingScope>(&encoded).unwrap(), scope);
        }
        assert_eq!(SettingScope::parse("global"), None);

        for key in [
            "theme",
            "ui.theme",
            "density",
            "ui.shortcuts",
            "ui.shortcuts.preset",
            "ui.shortcuts.bindings",
            "nav_rail",
            "default_landing_page",
            "notifications",
            "ui_read_markers",
            "diff_progress",
        ] {
            assert_eq!(classify_setting_scope(key), Some(SettingScope::User), "{key}");
        }
        for key in [
            "display_name",
            "description",
            "accent",
            "icon",
            "default_channels",
            "channel_acls",
            "store_members",
            "invites",
            "policy:elevations",
            "profile",
            "tenancy",
            "multi_user",
            "quota_budgets",
        ] {
            assert_eq!(classify_setting_scope(key), Some(SettingScope::Store), "{key}");
        }
        for key in [
            "ui.bind",
            "ui.port",
            "ui.auth_token",
            "ui.trusted_proxies",
            "ui.auth_dir",
            "ui.cors_origins",
            "ui.oidc.issuer",
            "plugins",
            "plugins.paths",
            "models.default",
            "stores.team",
            "secrets.vault",
            "upgrade.allow_remote",
            "dev.enabled",
        ] {
            assert_eq!(classify_setting_scope(key), Some(SettingScope::Instance), "{key}");
        }
        assert_eq!(classify_setting_scope("totally_unknown_key"), None);

        assert_eq!(ScopedSettingsError::Invalid("x".into()).http_status(), 400);
        assert_eq!(ScopedSettingsError::Forbidden("x".into()).http_status(), 403);
        assert_eq!(ScopedSettingsError::Conflict("x".into()).http_status(), 409);
        assert_eq!(ScopedSettingsError::Store("x".into()).http_status(), 500);
    }

    #[test]
    fn user_prefs_isolation_cas_validation_and_strict_schema() {
        let tmp = TempDir::new().unwrap();
        let cfg_path = tmp.path().join("config.toml");
        let cfg_seed = "[ui]\ntheme = \"default\"\nport = 7700\n\n[plugins.rbac]\nenabled = true\n";
        fs::write(&cfg_path, cfg_seed).unwrap();

        let store = make_strict_multi_user_store(Some("Shared"), StoreMemberStatus::Revoked);
        let alice = Caller::human("alice").unwrap();
        let bob = Caller::human("bob").unwrap();
        let dave = Caller::human("dave").unwrap();
        let eve = Caller::human("eve").unwrap();
        let frank = Caller::human("frank").unwrap();

        assert_eq!(
            user_prefs_node_id("human:bob").unwrap(),
            "state:human:bob:ui.prefs"
        );
        assert!(matches!(
            user_prefs_node_id("human"),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            user_prefs_node_id("agent:bob"),
            Err(ScopedSettingsError::Forbidden(_))
        ));

        let alice_v1 = patch_user_prefs(
            Some(&cfg_path),
            &store,
            false,
            &alice,
            &json!({ "theme": "warm-paper", "density": "comfortable" }),
            Some(0),
        )
        .expect("alice patches own prefs");
        assert_eq!(alice_v1.scope, SettingScope::User);
        assert_eq!(alice_v1.version, 1);
        assert!(alice_v1.writable);

        let bob_v1 = patch_user_prefs(
            Some(&cfg_path),
            &store,
            false,
            &bob,
            &json!({
                "theme": "terminal",
                "color_scheme": "dark",
                "contrast": "more",
                "density": "compact",
                "text_scale": 1.25,
                "reduced_motion": true,
                "shortcuts": {
                    "preset": "vim",
                    "chord_timeout_ms": 1200,
                    "bindings": {
                        "view.chat": "Mod+k",
                        "view.tasks": ""
                    },
                    "plugins": {
                        "tasks": { "tasks.new": "Mod+Shift+n" }
                    }
                },
                "nav_rail": { "collapsed": true, "order": ["brief", "chat", "tasks"] },
                "default_landing_page": "brief",
                "notifications": {
                    "enabled": true,
                    "mentions_only": true,
                    "digest": "daily",
                    "muted_channels": ["Noise", "imp::logs", "noise"]
                }
            }),
            Some(0),
        )
        .expect("bob patches own prefs");
        assert_eq!(bob_v1.node_id, "state:human:bob:ui.prefs");
        assert_eq!(bob_v1.principal, "human:bob");
        assert_eq!(bob_v1.version, 1);
        assert_eq!(bob_v1.prefs.theme.as_deref(), Some("terminal"));
        assert_eq!(bob_v1.prefs.text_scale, Some(1.25));
        assert_eq!(
            bob_v1.prefs.shortcuts.as_ref().unwrap().chord_timeout_ms,
            Some(ChordTimeout::Ms(1200))
        );
        assert_eq!(
            bob_v1.prefs.notifications.as_ref().unwrap().muted_channels,
            Some(vec!["noise".to_string(), "imp::logs".to_string()])
        );

        let bob_node = store
            .node_get("state:human:bob:ui.prefs")
            .unwrap()
            .expect("bob prefs node persisted");
        assert_eq!(bob_node.owner, "human:bob");
        assert_eq!(
            bob_node.tags,
            vec![
                USER_PREFS_TAG_STATE.to_string(),
                USER_PREFS_TAG_VISIBILITY_SELF.to_string(),
            ]
        );
        validate_node_with_builtin_state(
            &strict_registry(),
            Some(&bob_node.id),
            None,
            &bob_node.tags,
            &bob_node.body,
        )
        .expect("strict schema accepts state:human:bob:ui.prefs");

        // Alice's prefs and server config.toml are completely untouched.
        let alice_read = read_user_prefs(Some(&cfg_path), &store, false, &alice).unwrap();
        assert_eq!(alice_read, alice_v1);
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), cfg_seed);

        // ProtectedWrites and RbacReadAuthorizer isolate cross-user access.
        assert!(store
            .protected_writes()
            .check_state_namespace("state:human:alice:ui.prefs", "human:bob")
            .is_err());
        let alice_node = store.node_get("state:human:alice:ui.prefs").unwrap().unwrap();
        let authz = Rbac::default().read_authorizer();
        let read_fn = |req: StoreRead| store.backend().read(req);
        let bob_rctx = ReadAuthContext {
            principal: "human:bob".into(),
            is_human: true,
            multi_user: true,
        };
        assert_eq!(authz.can_read_node(&bob_rctx, &alice_node, Some(&read_fn)), Ok(false));
        assert_eq!(authz.can_read_node(&bob_rctx, &bob_node, Some(&read_fn)), Ok(true));

        // Merge patch deletes explicit null keys while preserving siblings.
        let bob_v2 = patch_user_prefs(
            Some(&cfg_path),
            &store,
            false,
            &bob,
            &json!({
                "reduced_motion": null,
                "shortcuts": { "bindings": { "view.chat": null } }
            }),
            Some(1),
        )
        .expect("bob merge-patches own prefs");
        assert_eq!(bob_v2.version, 2);
        assert_eq!(bob_v2.prefs.reduced_motion, None);
        assert_eq!(bob_v2.prefs.theme.as_deref(), Some("terminal"));
        let sc = bob_v2.prefs.shortcuts.as_ref().unwrap();
        assert_eq!(sc.preset.as_deref(), Some("vim"));
        assert!(!sc.bindings.contains_key("view.chat"));
        assert_eq!(sc.bindings.get("view.tasks").map(String::as_str), Some(""));

        // Empty patch is a CAS-checked no-op; stale expected_version yields Conflict.
        let bob_noop =
            patch_user_prefs(Some(&cfg_path), &store, false, &bob, &json!({}), Some(2)).unwrap();
        assert_eq!(bob_noop.version, 2);
        for stale in [0, 1, 99] {
            let err = patch_user_prefs(
                Some(&cfg_path),
                &store,
                false,
                &bob,
                &json!({ "theme": "default" }),
                Some(stale),
            )
            .unwrap_err();
            assert!(matches!(err, ScopedSettingsError::Conflict(_)), "stale={stale}: {err:?}");
        }
        assert!(matches!(
            patch_user_prefs(Some(&cfg_path), &store, false, &bob, &json!({}), Some(1)),
            Err(ScopedSettingsError::Conflict(_))
        ));

        // Unknown, store-scope, instance-scope (including null), invalid, and oversized patches.
        let oversized = json!({ "theme": "a".repeat(MAX_USER_PREFS_BYTES + 16) });
        let bad_patches = [
            json!("not-an-object"),
            json!({ "unknown": true }),
            json!({ "unknown": null }),
            json!({ "display_name": "Hijack" }),
            json!({ "channel_acls": [] }),
            json!({ "ui.port": 9000 }),
            json!({ "ui.port": null }),
            json!({ "port": 9000 }),
            json!({ "plugins": { "paths": [] } }),
            json!({ "models": {} }),
            json!({ "theme": "https://evil.example/theme" }),
            json!({ "theme": "../escape" }),
            json!({ "color_scheme": "neon" }),
            json!({ "density": "ultra" }),
            json!({ "contrast": "extreme" }),
            json!({ "text_scale": 0.1 }),
            json!({ "text_scale": 9.0 }),
            json!({ "shortcuts": "vim" }),
            json!({ "shortcuts": { "evil": null } }),
            json!({ "shortcuts": { "preset": "bogus" } }),
            json!({ "shortcuts": { "chord_timeout_ms": 10 } }),
            json!({ "shortcuts": { "bindings": { "BadCmd": "Mod+k" } } }),
            json!({ "shortcuts": { "bindings": { "view.chat": "NotAMod+k" } } }),
            json!({ "shortcuts": { "plugins": { "tasks": { "other.cmd": "Mod+k" } } } }),
            json!({ "nav_rail": { "evil": null } }),
            json!({ "nav_rail": { "order": ["chat", "chat"] } }),
            json!({ "notifications": { "evil": null } }),
            json!({ "notifications": { "digest": "yearly" } }),
            oversized,
        ];
        for bad in &bad_patches {
            let err = patch_user_prefs(Some(&cfg_path), &store, false, &bob, bad, Some(2))
                .expect_err("invalid user prefs patch must fail");
            assert!(matches!(err, ScopedSettingsError::Invalid(_)), "bad={bad}: {err:?}");
        }
        assert_eq!(
            read_user_prefs(Some(&cfg_path), &store, false, &bob).unwrap().version,
            2
        );

        // Unauthorized callers are rejected with Forbidden before validation or CAS checks.
        let denied_callers = [
            Caller::raw(""),
            Caller::raw(OMITTED_ACTOR),
            Caller::raw("human"),
            Caller::human_owner(),
            Caller::agent("worker1").unwrap(),
            Caller::agent("bob--lead").unwrap(),
            Caller::store(),
            Caller::raw("plugin:demo"),
            Caller::raw("human:store"),
            dave.clone(),
            eve.clone(),
            frank.clone(),
        ];
        for c in &denied_callers {
            let err = patch_user_prefs(
                Some(&cfg_path),
                &store,
                false,
                c,
                &json!({ "unknown": 1 }),
                Some(999),
            )
            .unwrap_err();
            assert!(
                matches!(err, ScopedSettingsError::Forbidden(_)),
                "caller={:?}: {err:?}",
                c.principal
            );
        }
        assert!(matches!(
            patch_user_prefs(Some(&cfg_path), &store, true, &bob, &json!({ "theme": "default" }), None),
            Err(ScopedSettingsError::Forbidden(_))
        ));

        // Authenticated Guest may read own empty non-writable prefs; unlisted/revoked/non-human cannot.
        let dave_read = read_user_prefs(Some(&cfg_path), &store, false, &dave).unwrap();
        assert!(!dave_read.writable);
        assert_eq!(dave_read.version, 0);
        for c in [
            &eve,
            &frank,
            &Caller::agent("worker1").unwrap(),
            &Caller::human_owner(),
            &Caller::raw("human"),
            &Caller::raw(""),
        ] {
            assert!(
                matches!(
                    read_user_prefs(Some(&cfg_path), &store, false, c),
                    Err(ScopedSettingsError::Forbidden(_))
                ),
                "read caller={:?}",
                c.principal
            );
        }

        // Foreign-owned or corrupted state node fails closed (no silent default).
        let carol = Caller::human("carol").unwrap();
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("state:human:carol:ui.prefs".into()),
                    tags: vec![USER_PREFS_TAG_STATE.into(), USER_PREFS_TAG_VISIBILITY_SELF.into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({ "theme": "default" }),
                }],
            )
            .unwrap();
        assert!(matches!(
            read_user_prefs(Some(&cfg_path), &store, false, &carol),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::PutNode {
                    id: Some("state:human:bob:ui.prefs".into()),
                    tags: vec![USER_PREFS_TAG_STATE.into(), USER_PREFS_TAG_VISIBILITY_SELF.into()],
                    owner: "human:bob".into(),
                    body: json!({ "density": 42 }),
                }],
            )
            .unwrap();
        assert!(matches!(
            read_user_prefs(Some(&cfg_path), &store, false, &bob),
            Err(ScopedSettingsError::Store(_))
        ));

        // SingleUser: human:owner works; bare human, empty, agent, and non-owner human are rejected.
        let solo = in_memory_store();
        solo.register_graph_schemas(register_services_graph_schemas).unwrap();
        solo.set_enforce_registered_schemas(true).unwrap();
        solo.install_hook_plugin(&Rbac::default()).unwrap();
        let owner_prefs = patch_user_prefs(
            None,
            &solo,
            false,
            &Caller::human_owner(),
            &json!({ "theme": "warm-paper" }),
            Some(0),
        )
        .expect("single-user human:owner patches own prefs");
        assert_eq!(owner_prefs.node_id, "state:human:owner:ui.prefs");
        for denied in [
            Caller::raw("human"),
            Caller::raw(""),
            Caller::agent("worker1").unwrap(),
            bob,
        ] {
            assert!(matches!(
                patch_user_prefs(None, &solo, false, &denied, &json!({ "theme": "terminal" }), None),
                Err(ScopedSettingsError::Forbidden(_))
            ));
        }
        assert_eq!(fs::read_to_string(&cfg_path).unwrap(), cfg_seed);
    }

    #[test]
    fn store_settings_role_matrix_cas_fallback_and_live_demotion() {
        let store =
            make_strict_multi_user_store(Some("Meta Fallback Space"), StoreMemberStatus::Suspended);
        let meta_before = store.node_get(STORE_META_NODE_ID).unwrap().unwrap();

        let alice = Caller::human("alice").unwrap();
        let carol = Caller::human("carol").unwrap();
        let bob = Caller::human("bob").unwrap();
        let dave = Caller::human("dave").unwrap();
        let eve = Caller::human("eve").unwrap();
        let frank = Caller::human("frank").unwrap();

        // Initial read uses store:meta display_name fallback with empty channel_acls.
        let init = read_store_settings(None, &store, false, &alice).unwrap();
        assert_eq!(init.scope, SettingScope::Store);
        assert_eq!(init.access, StoreSettingsAccess::Full);
        assert!(init.writable);
        assert_eq!(init.version, Some(0));
        assert_eq!(init.display_name.as_deref(), Some("Meta Fallback Space"));
        assert_eq!(init.channel_acls, Some(Vec::new()));
        assert_eq!(init.member_count, Some(4));
        assert_eq!(init.multi_user, Some(true));

        // Owner writes description only -> display_name still falls back to store:meta.
        let v1 = patch_store_settings(
            None,
            &store,
            false,
            &alice,
            &json!({ "description": "Core engineering space" }),
            Some(0),
        )
        .expect("owner patches description");
        assert_eq!(v1.version, Some(1));
        assert_eq!(v1.display_name.as_deref(), Some("Meta Fallback Space"));
        assert_eq!(v1.description.as_deref(), Some("Core engineering space"));
        let node_v1 = store.node_get(STORE_SETTINGS_NODE_ID).unwrap().unwrap();
        assert_eq!(node_v1.owner, "human:alice");
        assert_eq!(node_v1.tags, vec![STORE_SETTINGS_TAG_KIND_POLICY.to_string()]);

        // Admin updates policy:store.settings (preserving owner via OMITTED_ACTOR) and channel_acls.
        let v2 = patch_store_settings(
            None,
            &store,
            false,
            &carol,
            &json!({
                "display_name": "Core Runtime",
                "accent": "#3B82F6",
                "icon": "users",
                "default_channels": ["Main", "imp::eng", "main"],
                "channel_acls": [{
                    "channel": " MixedOps ",
                    "read_roles": ["owner", "admin"],
                    "write_roles": ["owner"],
                    "allow_principals": [],
                    "deny_principals": ["human:bob"],
                    "owner_only_write": true
                }]
            }),
            Some(1),
        )
        .expect("admin patches store settings and channel_acls");
        assert_eq!(v2.version, Some(2));
        assert_eq!(v2.display_name.as_deref(), Some("Core Runtime"));
        assert_eq!(v2.accent.as_deref(), Some("#3b82f6"));
        assert_eq!(v2.icon.as_deref(), Some("users"));
        assert_eq!(
            v2.default_channels,
            Some(vec!["main".to_string(), "imp::eng".to_string()])
        );
        assert_eq!(v2.updated_by.as_deref(), Some("human:carol"));
        let acls = v2.channel_acls.as_ref().unwrap();
        assert_eq!(acls.len(), 1);
        assert_eq!(acls[0].channel, "mixedops");
        assert_eq!(acls[0].updated_by, "human:carol");
        assert_eq!(
            get_channel_acl(&store, "MixedOps").unwrap().unwrap().channel,
            "mixedops"
        );

        // Lowercased channel tag cannot bypass the normalized MixedOps ACL.
        let acl_deny = store
            .commit_as(
                &bob,
                &[],
                &[CommitOp::PutNode {
                    id: Some("state:human:bob:probe".into()),
                    tags: vec!["state".into(), "channel:mixedops".into()],
                    owner: "human:bob".into(),
                    body: json!({}),
                }],
            )
            .unwrap_err();
        assert!(acl_deny.to_string().contains("permission denied"), "{acl_deny}");

        let node_v2 = store.node_get(STORE_SETTINGS_NODE_ID).unwrap().unwrap();
        assert_eq!(node_v2.owner, "human:alice");
        assert_eq!(node_v2.tags, vec![STORE_SETTINGS_TAG_KIND_POLICY.to_string()]);
        assert_eq!(store.node_get(STORE_META_NODE_ID).unwrap().unwrap(), meta_before);

        // Stale expected_version returns Conflict and never applies bundled channel_acls.
        let stale_err = patch_store_settings(
            None,
            &store,
            false,
            &carol,
            &json!({
                "display_name": "Stale",
                "channel_acls": [{
                    "channel": "should-not-exist",
                    "read_roles": ["member"],
                    "write_roles": ["member"]
                }]
            }),
            Some(1),
        )
        .unwrap_err();
        assert!(matches!(stale_err, ScopedSettingsError::Conflict(_)));
        assert_eq!(list_channel_acls(&store).unwrap().len(), 1);

        // Admin cannot mutate Owner-only fields (Forbidden); Owner gets Invalid (separate APIs).
        for owner_key in ["profile", "tenancy", "multi_user", "policy:elevations", "store:meta"] {
            for val in [json!("tamper"), Value::Null] {
                let mut obj = serde_json::Map::new();
                obj.insert(owner_key.into(), val);
                let patch = Value::Object(obj);
                assert!(
                    matches!(
                        patch_store_settings(None, &store, false, &carol, &patch, Some(2)),
                        Err(ScopedSettingsError::Forbidden(_))
                    ),
                    "admin key={owner_key}"
                );
                assert!(
                    matches!(
                        patch_store_settings(None, &store, false, &alice, &patch, Some(2)),
                        Err(ScopedSettingsError::Invalid(_))
                    ),
                    "owner key={owner_key}"
                );
            }
        }

        // Direct raw commits by Admin to store:meta, policy:elevations, or tampered
        // policy:store.settings tags/body are denied by ProtectedWrites / Rbac.
        for (id, tags, body) in [
            (STORE_META_NODE_ID, vec!["kind:policy"], json!({ "multi_user": false })),
            ("policy:elevations", vec!["kind:policy"], json!({ "self_serve_groups": [] })),
            (
                STORE_SETTINGS_NODE_ID,
                vec!["kind:policy", "extra:tag"],
                json!({ "display_name": "x" }),
            ),
            (
                STORE_SETTINGS_NODE_ID,
                vec!["kind:policy", "visibility:private"],
                json!({ "display_name": "x" }),
            ),
            (STORE_SETTINGS_NODE_ID, vec![], json!({ "display_name": "x" })),
            (
                STORE_SETTINGS_NODE_ID,
                vec!["kind:policy"],
                json!({ "display_name": "x", "multi_user": false }),
            ),
        ] {
            let err = store
                .commit_as(
                    &carol,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        owner: OMITTED_ACTOR.into(),
                        body,
                    }],
                )
                .unwrap_err();
            assert!(err.to_string().contains("permission denied"), "id={id}: {err}");
        }
        // Under strict schema, ProtectedWrites rejects a second registered kind before Rbac runs.
        assert!(store
            .commit_as(
                &carol,
                &[],
                &[CommitOp::PutNode {
                    id: Some(STORE_SETTINGS_NODE_ID.into()),
                    tags: vec!["kind:policy".into(), "kind:rbac_policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "display_name": "x" }),
                }],
            )
            .is_err());
        for op in [
            CommitOp::DeleteNode {
                id: STORE_SETTINGS_NODE_ID.into(),
                actor: carol.principal.clone(),
            },
            CommitOp::AddTags {
                id: STORE_SETTINGS_NODE_ID.into(),
                tags: vec!["extra:tag".into()],
                actor: carol.principal.clone(),
            },
            CommitOp::PatchNode {
                id: STORE_SETTINGS_NODE_ID.into(),
                patch: json!({ "multi_user": false }),
                actor: carol.principal.clone(),
            },
        ] {
            let err = store.commit_as(&carol, &[], &[op]).unwrap_err();
            assert!(err.to_string().contains("permission denied"), "{err}");
        }
        // Even without strict schema enforcement, Rbac alone blocks extra policy kinds and RemoveTags.
        let unstrict = in_memory_store();
        seed_roster(&unstrict, StoreMemberStatus::Revoked);
        let unstrict = unstrict.with_multi_user(true).unwrap();
        unstrict.install_hook_plugin(&Rbac::default()).unwrap();
        patch_store_settings(None, &unstrict, false, &carol, &json!({ "icon": "users" }), Some(0))
            .expect("admin creates store settings without strict schema");
        for op in [
            CommitOp::PutNode {
                id: Some(STORE_SETTINGS_NODE_ID.into()),
                tags: vec!["kind:policy".into(), "kind:rbac_policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "display_name": "x" }),
            },
            CommitOp::PutNode {
                id: Some(STORE_SETTINGS_NODE_ID.into()),
                tags: vec!["kind:policy".into(), "kind:plugin_policy".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "display_name": "x" }),
            },
            CommitOp::RemoveTags {
                id: STORE_SETTINGS_NODE_ID.into(),
                tags: vec![STORE_SETTINGS_TAG_KIND_POLICY.into()],
                actor: carol.principal.clone(),
            },
        ] {
            let err = unstrict.commit_as(&carol, &[], &[op]).unwrap_err();
            assert!(err.to_string().contains("permission denied"), "{err}");
        }

        // Non-store, instance, unknown, malformed, and oversized patches return Invalid.
        let oversized = json!({ "description": "x".repeat(MAX_STORE_SETTINGS_BYTES + 16) });
        let bad_patches = [
            json!([]),
            json!({ "theme": "terminal" }),
            json!({ "ui.port": 8080 }),
            json!({ "plugins.paths": [] }),
            json!({ "models": {} }),
            json!({ "updated_by": "human:alice" }),
            json!({ "bogus": null }),
            json!({ "display_name": "   " }),
            json!({ "display_name": "bad\nname" }),
            json!({ "accent": "url(javascript:1)" }),
            json!({ "accent": "#12345" }),
            json!({ "icon": "../icon" }),
            json!({ "icon": "https://example.com/i.svg" }),
            json!({ "default_channels": ["has space"] }),
            json!({ "channel_acls": null }),
            json!({ "channel_acls": [{ "channel": "Ops" }, { "channel": "ops" }] }),
            json!({ "channel_acls": [{ "channel": "ok", "extra": 1 }] }),
            oversized,
        ];
        for bad in &bad_patches {
            let err = patch_store_settings(None, &store, false, &carol, bad, Some(2)).unwrap_err();
            assert!(matches!(err, ScopedSettingsError::Invalid(_)), "bad={bad}: {err:?}");
        }

        // Member reads summary only (no ACLs/member_count/audit); patch is Forbidden.
        let bob_view = read_store_settings(None, &store, false, &bob).unwrap();
        assert_eq!(bob_view.access, StoreSettingsAccess::Summary);
        assert!(!bob_view.writable);
        assert_eq!(bob_view.display_name.as_deref(), Some("Core Runtime"));
        assert_eq!(bob_view.description.as_deref(), Some("Core engineering space"));
        assert_eq!(
            bob_view.default_channels,
            Some(vec!["main".to_string(), "imp::eng".to_string()])
        );
        let bob_json = serde_json::to_value(&bob_view).unwrap();
        let bob_obj = bob_json.as_object().unwrap();
        for hidden in ["channel_acls", "member_count", "updated_by", "updated_at_ms"] {
            assert!(!bob_obj.contains_key(hidden), "member leaked {hidden}: {bob_json}");
        }
        assert!(matches!(
            patch_store_settings(None, &store, false, &bob, &json!({ "display_name": "No" }), None),
            Err(ScopedSettingsError::Forbidden(_))
        ));

        // Guest sees only minimal space badge fields; zero internal/ACL/member/policy/quota keys.
        let dave_view = read_store_settings(None, &store, false, &dave).unwrap();
        assert_eq!(dave_view.access, StoreSettingsAccess::Guest);
        assert!(!dave_view.writable);
        assert_eq!(dave_view.display_name.as_deref(), Some("Core Runtime"));
        assert_eq!(dave_view.accent.as_deref(), Some("#3b82f6"));
        assert_eq!(dave_view.icon.as_deref(), Some("users"));
        let dave_json = serde_json::to_value(&dave_view).unwrap();
        let dave_obj = dave_json.as_object().unwrap();
        for hidden in [
            "channel_acls",
            "default_channels",
            "description",
            "member_count",
            "members",
            "store_members",
            "policy",
            "policy:elevations",
            "quota",
            "quota_budgets",
            "version",
            "multi_user",
            "updated_by",
            "updated_at_ms",
        ] {
            assert!(!dave_obj.contains_key(hidden), "guest leaked {hidden}: {dave_json}");
        }
        assert!(matches!(
            patch_store_settings(None, &store, false, &dave, &json!({ "display_name": "No" }), None),
            Err(ScopedSettingsError::Forbidden(_))
        ));

        // Suspended, unlisted, agent, default-owner, bare-human, empty, and untrusted are denied.
        for c in [
            &eve,
            &frank,
            &Caller::agent("worker1").unwrap(),
            &Caller::agent("alice--lead").unwrap(),
            &Caller::human_owner(),
            &Caller::raw("human"),
            &Caller::raw(""),
            &Caller::store(),
        ] {
            assert!(
                matches!(
                    read_store_settings(None, &store, false, c),
                    Err(ScopedSettingsError::Forbidden(_))
                ),
                "read {:?}",
                c.principal
            );
            assert!(
                matches!(
                    patch_store_settings(None, &store, false, c, &json!({ "icon": "x" }), None),
                    Err(ScopedSettingsError::Forbidden(_))
                ),
                "patch {:?}",
                c.principal
            );
        }
        assert!(matches!(
            read_store_settings(None, &store, true, &alice),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            patch_store_settings(None, &store, true, &alice, &json!({ "icon": "x" }), None),
            Err(ScopedSettingsError::Forbidden(_))
        ));

        // Clearing display_name restores read-only store:meta fallback.
        let v3 = patch_store_settings(
            None,
            &store,
            false,
            &carol,
            &json!({ "display_name": null }),
            Some(2),
        )
        .unwrap();
        assert_eq!(v3.version, Some(3));
        assert_eq!(v3.display_name.as_deref(), Some("Meta Fallback Space"));
        assert_eq!(store.node_get(STORE_META_NODE_ID).unwrap().unwrap(), meta_before);

        // Live demotion: Admin -> Member immediately revokes patch and downgrades view.
        let alice_ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            TenancyMode::multi_user(["human:alice"], BTreeMap::new()),
        );
        let now = store.now_ms();
        upsert_store_member(
            &store,
            &alice_ctx,
            StoreMember::new("human:carol", StoreMemberRole::Member, StoreMemberStatus::Active, now),
            None,
            now + 1,
        )
        .expect("demote carol");
        assert!(matches!(
            patch_store_settings(
                None,
                &store,
                false,
                &carol,
                &json!({ "display_name": "After Demotion" }),
                Some(3),
            ),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            patch_store_settings(
                None,
                &store,
                false,
                &carol,
                &json!({ "channel_acls": [{ "channel": "open", "read_roles": ["member"] }] }),
                None,
            ),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert_eq!(
            read_store_settings(None, &store, false, &carol).unwrap().access,
            StoreSettingsAccess::Summary
        );

        // Admin can also create policy:store.settings from scratch under static MultiUser config.
        let tmp = TempDir::new().unwrap();
        let static_cfg = tmp.path().join("static.toml");
        fs::write(
            &static_cfg,
            "[plugins.rbac]\nenabled = true\n\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:alice\"]\n\n[plugins.rbac.tenancy.members]\n\"human:carol\" = \"admin\"\n",
        )
        .unwrap();
        let static_store = in_memory_store().with_multi_user(true).unwrap();
        static_store.register_graph_schemas(register_services_graph_schemas).unwrap();
        static_store.set_enforce_registered_schemas(true).unwrap();
        let static_rbac = Rbac::from_config_path(Some(&static_cfg)).unwrap();
        let resolver = build_commit_auth_resolver(static_rbac.config.tenancy.clone());
        static_store.install_hook_plugin(&static_rbac).unwrap();
        static_store
            .hooks()
            .expect("hooked store")
            .mutate_context(|ctx| {
                assert!(
                    ctx.extensions.remove::<CommitAuthResolver>().is_some(),
                    "Rbac::register must have inserted CommitAuthResolver before removal"
                );
                Ok(())
            })
            .expect("remove CommitAuthResolver");
        let created = patch_store_settings(
            Some(&static_cfg),
            &static_store,
            false,
            &carol,
            &json!({
                "display_name": "Static Space",
                "accent": "space-teal",
                "channel_acls": [{ "channel": "general", "read_roles": ["member"] }]
            }),
            Some(0),
        )
        .expect("admin creates policy:store.settings under static multi-user config");
        assert_eq!(created.version, Some(1));
        assert_eq!(created.accent.as_deref(), Some("space-teal"));
        static_store
            .hooks()
            .expect("hooked store")
            .mutate_context(|ctx| {
                ctx.extensions.insert(resolver);
                Ok(())
            })
            .expect("attach CommitAuthResolver");
        let updated = patch_store_settings(
            Some(&static_cfg),
            &static_store,
            false,
            &carol,
            &json!({ "icon": "layers" }),
            Some(1),
        )
        .expect("admin updates policy:store.settings with CommitAuthResolver attached");
        assert_eq!(updated.version, Some(2));
        assert_eq!(updated.icon.as_deref(), Some("layers"));

        // SingleUser config must never unlock a store:meta multi_user store with empty roster.
        let su_cfg = tmp.path().join("su.toml");
        fs::write(
            &su_cfg,
            "[plugins.rbac]\nenabled = true\n\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:alice\"\n",
        )
        .unwrap();
        let empty_mu = in_memory_store().with_multi_user(true).unwrap();
        for c in [&Caller::human_owner(), &alice] {
            assert!(matches!(
                patch_store_settings(Some(&su_cfg), &empty_mu, false, c, &json!({ "icon": "x" }), None),
                Err(ScopedSettingsError::Forbidden(_))
            ));
            assert!(matches!(
                patch_user_prefs(Some(&su_cfg), &empty_mu, false, c, &json!({ "theme": "default" }), None),
                Err(ScopedSettingsError::Forbidden(_))
            ));
        }
    }

    #[test]
    fn store_settings_read_is_ddl_free_and_redacts_errors() {
        let base = make_strict_multi_user_store(Some("Read Only"), StoreMemberStatus::Revoked);
        let state = Arc::new(ReadOnlyProbeState::default());
        let ro_store = Store::from_backend_unhooked(Arc::new(ReadOnlyProbeBackend {
            inner: Arc::clone(base.backend()),
            path: Some(PathBuf::from("/srv/private host/store.db")),
            state: Arc::clone(&state),
        }));

        assert_eq!(list_channel_acls(&ro_store).unwrap(), Vec::new());
        for who in ["alice", "carol", "bob", "dave"] {
            let caller = Caller::human(who).unwrap();
            let view = read_store_settings(None, &ro_store, false, &caller)
                .expect("DDL-free read on fresh store without channel_acls");
            assert_eq!(view.display_name.as_deref(), Some("Read Only"));
        }
        assert_eq!(state.ddl_calls.load(Ordering::SeqCst), 0);
        let revs = base
            .table_revs(&[CHANNEL_ACLS_TABLE.to_string()])
            .unwrap()
            .unwrap_or_default();
        assert!(!revs.contains_key(CHANNEL_ACLS_TABLE));

        // Missing-table errors from RPC/default backends map to empty without DDL.
        let alice = Caller::human("alice").unwrap();
        for missing in [
            "no such table: channel_acls",
            "table 'channel_acls' does not exist",
            "table 'channel_acls' is not registered",
        ] {
            *state.fail_channel_acls.lock().unwrap() = Some(missing.into());
            let view = read_store_settings(None, &ro_store, false, &alice).unwrap();
            assert_eq!(view.channel_acls, Some(Vec::new()));
        }
        assert_eq!(state.ddl_calls.load(Ordering::SeqCst), 0);

        // Real Store errors propagate as ScopedSettingsError::Store with full redaction.
        let slot = "settings_patch_test.scoped_redact";
        let secret_lit = "tok-scoped-settings-secret-998877";
        assert!(register_secret_literal(slot, secret_lit));
        *state.fail_channel_acls.lock().unwrap() = Some(format!(
            "disk I/O error at /var/lib/secret-host/store.db and /srv/private host/store.db \
             and ~/.config/imp/secret.toml via \
             postgres://dbuser:hunter2pw@db.example.com:5432/prod?password=qpw&token=qtok \
             and sqlite:///opt/private/data.db (leak={secret_lit})"
        ));
        let err = read_store_settings(None, &ro_store, false, &alice).unwrap_err();
        unregister_secret_literal(slot);
        assert_eq!(err.http_status(), 500);
        let msg = err.message();
        assert!(msg.contains("disk I/O error"), "msg={msg}");
        for forbidden in [
            "/var/lib/secret-host",
            "/srv/private host",
            "~/.config/imp",
            "dbuser",
            "hunter2pw",
            "qpw",
            "qtok",
            "/opt/private/data.db",
            secret_lit,
        ] {
            assert!(!msg.contains(forbidden), "leaked '{forbidden}' in '{msg}'");
        }

        // Malformed config.toml never leaks its path or raw contents.
        let tmp = TempDir::new().unwrap();
        let bad_cfg = tmp.path().join("broken-config.toml");
        let inline_secret = "unregistered-inline-secret-xyz-42";
        fs::write(&bad_cfg, format!("api_key = \"{inline_secret}\"\n[plugins.rbac\n")).unwrap();
        let bad_path_str = bad_cfg.to_string_lossy().to_string();
        for err in [
            require_host_operator(Some(&bad_cfg), &base, false, &alice).unwrap_err(),
            read_user_prefs(Some(&bad_cfg), &base, false, &alice).unwrap_err(),
            read_store_settings(Some(&bad_cfg), &base, false, &alice).unwrap_err(),
        ] {
            assert!(matches!(err, ScopedSettingsError::Store(_)), "{err:?}");
            assert!(!err.message().contains(&bad_path_str), "{}", err.message());
            assert!(!err.message().contains(inline_secret), "{}", err.message());
        }
        // Untrusted, agent, and MultiUser human:owner still get Forbidden even on broken config.
        assert!(matches!(
            require_host_operator(Some(&bad_cfg), &base, true, &alice),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            require_host_operator(Some(&bad_cfg), &base, false, &Caller::agent("w1").unwrap()),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            require_host_operator(Some(&bad_cfg), &base, false, &Caller::human_owner()),
            Err(ScopedSettingsError::Forbidden(_))
        ));
    }

    #[test]
    fn host_operator_predicate_multi_user_and_single_user_parity() {
        let tmp = TempDir::new().unwrap();
        let alice = Caller::human("alice").unwrap();
        let carol = Caller::human("carol").unwrap();
        let bob = Caller::human("bob").unwrap();
        let dave = Caller::human("dave").unwrap();
        let ops = Caller::human("ops").unwrap();
        let agent_lead = Caller::agent("lead").unwrap();

        // Two MultiUser shapes: (a) store:meta + store_members, (b) populated store_members only.
        let mu_with_meta = make_strict_multi_user_store(None, StoreMemberStatus::Revoked);
        let mu_members_only = in_memory_store();
        seed_roster(&mu_members_only, StoreMemberStatus::Revoked);
        assert!(!mu_members_only.is_multi_user().unwrap());

        for store in [&mu_with_meta, &mu_members_only] {
            grant_active_elevation(
                store,
                "el-agent",
                "agent:lead",
                "human:alice",
                PowerGroup::RosterAdmin,
            );
            grant_active_elevation(
                store,
                "el-bob",
                "human:bob",
                "human:alice",
                PowerGroup::RosterAdmin,
            );
            let tenancy = TenancyMode::multi_user(
                ["human:alice"],
                BTreeMap::from([
                    ("human:carol".into(), PrincipalRole::Admin),
                    ("human:bob".into(), PrincipalRole::Member),
                    ("human:dave".into(), PrincipalRole::Guest),
                ]),
            );
            let elevated_agent =
                TrustedContext::for_turn("agent:lead", "human:alice", None, false, tenancy.clone());
            let elevated_bob =
                TrustedContext::for_turn("human:bob", "human:alice", None, false, tenancy.clone());
            let now = store.now_ms();
            assert!(has_active_elevation(store, &elevated_agent, &PowerGroup::RosterAdmin, None, now).unwrap());
            assert!(ScopedStoreGuard::new(store)
                .check(&elevated_agent, &StoreOperation::ManageAgents, now)
                .unwrap()
                .is_allowed());
            assert!(ScopedStoreGuard::new(store)
                .check(&elevated_bob, &StoreOperation::ManageAgents, now)
                .unwrap()
                .is_allowed());

            for enabled in [true, false] {
                // Empty configured host owners -> primary Store Owner directive passes.
                let cfg_no_owners = tmp.path().join(format!("no_owners_{enabled}.toml"));
                fs::write(&cfg_no_owners, format!("[plugins.rbac]\nenabled = {enabled}\n")).unwrap();
                let cfg_empty_owners = tmp.path().join(format!("empty_owners_{enabled}.toml"));
                fs::write(
                    &cfg_empty_owners,
                    format!("[plugins.rbac]\nenabled = {enabled}\n\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = []\n"),
                )
                .unwrap();

                for cfg in [&cfg_no_owners, &cfg_empty_owners] {
                    require_host_operator(Some(cfg), store, false, &alice)
                        .expect("primary Store Owner passes when host owners are empty");
                    for denied in [
                        &carol,
                        &bob,
                        &dave,
                        &ops,
                        &agent_lead,
                        &Caller::raw("human"),
                        &Caller::human_owner(),
                        &Caller::raw(""),
                        &Caller::raw(OMITTED_ACTOR),
                        &Caller::store(),
                    ] {
                        let err = require_host_operator(Some(cfg), store, false, denied).unwrap_err();
                        assert!(
                            matches!(err, ScopedSettingsError::Forbidden(_)),
                            "enabled={enabled} caller={:?}: {err:?}",
                            denied.principal
                        );
                    }
                    assert!(matches!(
                        require_host_operator(Some(cfg), store, true, &alice),
                        Err(ScopedSettingsError::Forbidden(_))
                    ));
                    let host_cfg = Rbac::from_config_path(Some(cfg)).unwrap().config;
                    assert!(matches!(
                        require_host_operator_context(&host_cfg, store, &elevated_agent),
                        Err(ScopedSettingsError::Forbidden(_))
                    ));
                    assert!(matches!(
                        require_host_operator_context(&host_cfg, store, &elevated_bob),
                        Err(ScopedSettingsError::Forbidden(_))
                    ));
                    let unclamped_alice = TrustedContext::for_turn(
                        "human:alice",
                        "human:alice",
                        None,
                        false,
                        tenancy.clone(),
                    );
                    assert_eq!(
                        require_host_operator_context(&host_cfg, store, &unclamped_alice),
                        Ok(())
                    );
                    let clamped_alice =
                        unclamped_alice.clamp_provenance(InstructionProvenance::Request);
                    assert!(matches!(
                        require_host_operator_context(&host_cfg, store, &clamped_alice),
                        Err(ScopedSettingsError::Forbidden(_))
                    ));
                }

                // Non-empty configured host owners -> strictly listed direct-human owner passes.
                let cfg_ops = tmp.path().join(format!("ops_{enabled}.toml"));
                fs::write(
                    &cfg_ops,
                    format!("[plugins.rbac]\nenabled = {enabled}\n\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:ops\"]\n"),
                )
                .unwrap();
                require_host_operator(Some(&cfg_ops), store, false, &ops)
                    .expect("configured host owner passes");
                assert!(
                    get_store_member(store, "human:ops").unwrap().is_none(),
                    "human:ops must be unlisted in store_members"
                );
                let ops_cfg = Rbac::from_config_path(Some(&cfg_ops)).unwrap().config;
                let ops_tenancy = ops_cfg.tenancy.clone().expect("configured ops tenancy");
                let ops_ctx =
                    TrustedContext::for_turn("human:ops", "human:ops", None, false, ops_tenancy);
                assert_eq!(
                    require_host_operator_context(&ops_cfg, store, &ops_ctx),
                    Ok(())
                );
                for denied in [&alice, &carol, &bob, &dave, &agent_lead, &Caller::human_owner(), &Caller::raw("human")] {
                    assert!(
                        matches!(
                            require_host_operator(Some(&cfg_ops), store, false, denied),
                            Err(ScopedSettingsError::Forbidden(_))
                        ),
                        "enabled={enabled} denied={:?}",
                        denied.principal
                    );
                }
            }
        }

        // Suspended host owner in store_members is rejected; stale Owner context after demotion fails.
        let cfg_ops = tmp.path().join("ops_true.toml");
        let alice_ctx = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            TenancyMode::multi_user(["human:alice"], BTreeMap::new()),
        );
        let now = mu_members_only.now_ms();
        upsert_store_member(
            &mu_members_only,
            &alice_ctx,
            StoreMember::new("human:ops", StoreMemberRole::Member, StoreMemberStatus::Suspended, now),
            None,
            now + 1,
        )
        .unwrap();
        assert!(matches!(
            require_host_operator(Some(&cfg_ops), &mu_members_only, false, &ops),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        upsert_store_member(
            &mu_members_only,
            &alice_ctx,
            StoreMember::new("human:dana", StoreMemberRole::Owner, StoreMemberStatus::Active, now),
            None,
            now + 2,
        )
        .unwrap();
        assert_eq!(
            require_host_operator_context(&RbacConfig::default(), &mu_members_only, &alice_ctx),
            Ok(())
        );
        upsert_store_member(
            &mu_members_only,
            &alice_ctx,
            StoreMember::new("human:alice", StoreMemberRole::Member, StoreMemberStatus::Active, now),
            None,
            now + 3,
        )
        .unwrap();
        assert!(matches!(
            require_host_operator_context(&RbacConfig::default(), &mu_members_only, &alice_ctx),
            Err(ScopedSettingsError::Forbidden(_))
        ));

        // store:meta multi_user with empty store_members: fails closed unless role:owner node.
        let meta_only = in_memory_store().with_multi_user(true).unwrap();
        assert!(matches!(
            require_host_operator(None, &meta_only, false, &alice),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            require_host_operator(None, &meta_only, false, &Caller::human_owner()),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        meta_only
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some("human:alice".into()),
                    tags: vec!["kind:human".into(), "role:owner".into()],
                    owner: STORE_PRINCIPAL.into(),
                    body: json!({}),
                }],
            )
            .unwrap();
        require_host_operator(None, &meta_only, false, &alice)
            .expect("active role:owner node passes on empty-roster multi-user store");

        // SingleUser { owner = "human:owner" } on a MultiUser store fails closed for everyone.
        let cfg_su_default = tmp.path().join("su_default.toml");
        fs::write(
            &cfg_su_default,
            "[plugins.rbac]\nenabled = false\n\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:owner\"\n",
        )
        .unwrap();
        for c in [&Caller::human_owner(), &alice, &Caller::raw("human")] {
            assert!(matches!(
                require_host_operator(Some(&cfg_su_default), &mu_with_meta, false, c),
                Err(ScopedSettingsError::Forbidden(_))
            ));
        }

        // SingleUser parity + T2 solo primary with an attached shared Store.
        let solo_primary = in_memory_store();
        for enabled in [true, false] {
            let t2_cfg = tmp.path().join(format!("t2_{enabled}.toml"));
            fs::write(
                &t2_cfg,
                format!(
                    "[plugins.rbac]\nenabled = {enabled}\n\n[stores.team]\nuri = \"https://team.example.com/store\"\nprofile = \"shared\"\n"
                ),
            )
            .unwrap();
            require_host_operator(Some(&t2_cfg), &solo_primary, false, &Caller::human_owner())
                .expect("solo human:owner stays allowed on T2 primary");
            let t2_host_cfg = Rbac::from_config_path(Some(&t2_cfg)).unwrap().config;
            let solo_owner_ctx = TrustedContext::for_turn(
                "human:owner",
                "human:owner",
                None,
                false,
                TenancyMode::single_user("human:owner"),
            );
            assert_eq!(
                require_host_operator_context(&t2_host_cfg, &solo_primary, &solo_owner_ctx),
                Ok(())
            );
            require_host_operator(Some(&t2_cfg), &solo_primary, false, &Caller::raw("human"))
                .expect("solo bare human stays allowed on T2 primary");
            for denied in [&bob, &agent_lead, &Caller::store(), &Caller::raw("")] {
                assert!(matches!(
                    require_host_operator(Some(&t2_cfg), &solo_primary, false, denied),
                    Err(ScopedSettingsError::Forbidden(_))
                ));
            }
            assert!(matches!(
                require_host_operator(Some(&t2_cfg), &solo_primary, true, &Caller::human_owner()),
                Err(ScopedSettingsError::Forbidden(_))
            ));
            // Meanwhile the attached shared store (mu_members_only, where alice is Member, dana is Owner)
            // denies human:owner and alice as host operator while serving alice a read-only summary.
            assert!(matches!(
                require_host_operator(Some(&t2_cfg), &mu_members_only, false, &Caller::human_owner()),
                Err(ScopedSettingsError::Forbidden(_))
            ));
            assert!(matches!(
                require_host_operator(Some(&t2_cfg), &mu_members_only, false, &alice),
                Err(ScopedSettingsError::Forbidden(_))
            ));
            assert_eq!(
                read_store_settings(Some(&t2_cfg), &mu_members_only, false, &alice)
                    .unwrap()
                    .access,
                StoreSettingsAccess::Summary
            );
        }

        // Configured SingleUser { owner = "human:alice" } allows only human:alice (and rejects spoofed ctx).
        let su_alice_cfg = tmp.path().join("su_alice.toml");
        fs::write(
            &su_alice_cfg,
            "[plugins.rbac]\nenabled = true\n\n[plugins.rbac.tenancy]\nmode = \"single_user\"\nowner = \"human:alice\"\n",
        )
        .unwrap();
        require_host_operator(Some(&su_alice_cfg), &solo_primary, false, &alice).unwrap();
        assert!(matches!(
            require_host_operator(Some(&su_alice_cfg), &solo_primary, false, &Caller::human_owner()),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        assert!(matches!(
            require_host_operator(Some(&su_alice_cfg), &solo_primary, false, &bob),
            Err(ScopedSettingsError::Forbidden(_))
        ));
        let solo_owner_ctx = TrustedContext::for_turn(
            "human:owner",
            "human:owner",
            None,
            false,
            TenancyMode::single_user("human:owner"),
        );
        assert_eq!(
            require_host_operator_context(&RbacConfig::default(), &solo_primary, &solo_owner_ctx),
            Ok(())
        );
        let spoofed_su = TrustedContext::for_turn(
            "human:alice",
            "human:alice",
            None,
            false,
            TenancyMode::single_user("human:alice"),
        );
        assert!(matches!(
            require_host_operator_context(&RbacConfig::default(), &solo_primary, &spoofed_su),
            Err(ScopedSettingsError::Forbidden(_))
        ));
    }

    struct SecretGuard(&'static str);

    impl SecretGuard {
        fn register(slot: &'static str, secret: &str) -> Self {
            assert!(register_secret_literal(slot, secret), "register {slot}");
            Self(slot)
        }
    }

    impl Drop for SecretGuard {
        fn drop(&mut self) {
            unregister_secret_literal(self.0);
        }
    }

    #[test]
    fn channel_acl_deny_wildcard_bare_name_and_principal_validation() {
        let store = make_strict_multi_user_store(Some("ACL Parity"), StoreMemberStatus::Revoked);
        let now = store.now_ms();
        let boot = TenancyMode::multi_user(["human:alice"], BTreeMap::new());
        let boot_alice = TrustedContext::for_turn("human:alice", "human:alice", None, false, boot);
        upsert_store_member(
            &store,
            &boot_alice,
            StoreMember::new("human:bobby", StoreMemberRole::Member, StoreMemberStatus::Active, now),
            None,
            now + 1,
        )
        .expect("seed bobby");
        grant_active_elevation(
            &store,
            "el-ch-w1",
            "agent:worker1",
            "human:alice",
            PowerGroup::ChannelsAdmin,
        );
        grant_active_elevation(
            &store,
            "el-ch-bob",
            "agent:bob",
            "human:alice",
            PowerGroup::ChannelsAdmin,
        );

        let tenancy = TenancyMode::multi_user(
            ["human:alice"],
            BTreeMap::from([
                ("human:carol".into(), PrincipalRole::Admin),
                ("human:bob".into(), PrincipalRole::Member),
                ("human:bobby".into(), PrincipalRole::Member),
                ("human:dave".into(), PrincipalRole::Guest),
            ]),
        );
        let alice = Caller::human("alice").unwrap();
        let carol = Caller::human("carol").unwrap();
        let all_roles = json!(["owner", "admin", "member", "agent", "guest"]);

        patch_store_settings(
            None,
            &store,
            false,
            &alice,
            &json!({
                "channel_acls": [
                    {
                        "channel": "locked",
                        "read_roles": all_roles,
                        "write_roles": all_roles,
                        "allow_principals": [
                            "human:alice",
                            "human:carol",
                            "human:bob",
                            "human:dave",
                            "agent:worker1"
                        ],
                        "deny_principals": ["*"]
                    },
                    {
                        "channel": "no-bob",
                        "read_roles": all_roles,
                        "write_roles": all_roles,
                        "allow_principals": ["human:bob", "agent:bob", "human:dave"],
                        "deny_principals": ["bob", "dave"]
                    }
                ]
            }),
            None,
        )
        .expect("patch locked and no-bob ACLs");

        let guard = ScopedStoreGuard::new(&store);
        let locked = get_channel_acl(&store, "locked").unwrap().unwrap();
        let mk = |act: &str, init: &str| {
            TrustedContext::for_turn(act, init, None, false, tenancy.clone())
        };

        for (label, ctx) in [
            ("owner", mk("human:alice", "human:alice")),
            ("admin", mk("human:carol", "human:carol")),
            ("member", mk("human:bob", "human:bob")),
            ("guest", mk("human:dave", "human:dave")),
            ("agent", mk("agent:worker1", "human:alice")),
            ("empty-both", mk("", "")),
            ("empty-acting", mk("", "human:alice")),
            ("empty-init", mk("human:alice", "")),
        ] {
            assert!(!locked.allows_read(&ctx), "locked read allowed {label}");
            assert!(!locked.allows_guest_write(&ctx), "locked guest write allowed {label}");
            assert!(!locked.allows_write(&ctx), "locked write allowed {label}");
            assert!(
                !guard
                    .check(&ctx, &StoreOperation::ReadChannel { channel: "locked".into() }, now)
                    .unwrap()
                    .is_allowed(),
                "guard locked read allowed {label}"
            );
            assert!(
                !guard
                    .check(&ctx, &StoreOperation::WriteChannel { channel: "locked".into() }, now)
                    .unwrap()
                    .is_allowed(),
                "guard locked write allowed {label}"
            );
        }

        // Empty acting/initiating passes Guest read when un-denied, proving "*" caused denial.
        let mut empty_acl = ChannelAcl::new(
            "empty-probe",
            vec![PrincipalRole::Guest],
            vec![PrincipalRole::Guest],
            vec![],
            vec![],
            false,
        );
        empty_acl.allow_principals = json!([""]);
        let empty_ctx = mk("", "");
        assert!(empty_acl.allows_read(&empty_ctx));
        empty_acl.deny_principals = json!(["*"]);
        assert!(!empty_acl.allows_read(&empty_ctx));
        assert!(!empty_acl.allows_guest_write(&empty_ctx));
        assert!(!empty_acl.allows_write(&empty_ctx));

        // Bare deny entries match human:<name> and agent:<name> as acting or initiating.
        let no_bob = get_channel_acl(&store, "no-bob").unwrap().unwrap();
        for (label, ctx) in [
            ("human:bob self", mk("human:bob", "human:bob")),
            ("human:bob acting", mk("human:bob", "human:alice")),
            ("human:bob init", mk("agent:helper", "human:bob")),
            ("agent:bob acting", mk("agent:bob", "human:alice")),
            ("agent:bob init", mk("human:alice", "agent:bob")),
            ("human:dave guest", mk("human:dave", "human:dave")),
        ] {
            assert!(!no_bob.allows_read(&ctx), "no-bob read allowed {label}");
            assert!(!no_bob.allows_guest_write(&ctx), "no-bob guest write allowed {label}");
            assert!(!no_bob.allows_write(&ctx), "no-bob write allowed {label}");
            assert!(
                !guard
                    .check(&ctx, &StoreOperation::ReadChannel { channel: "no-bob".into() }, now)
                    .unwrap()
                    .is_allowed(),
                "guard no-bob read allowed {label}"
            );
            assert!(
                !guard
                    .check(&ctx, &StoreOperation::WriteChannel { channel: "no-bob".into() }, now)
                    .unwrap()
                    .is_allowed(),
                "guard no-bob write allowed {label}"
            );
        }
        for (label, ctx) in [
            ("human:bobby", mk("human:bobby", "human:bobby")),
            ("agent:bobby", mk("agent:bobby", "human:alice")),
            ("human:alice", mk("human:alice", "human:alice")),
        ] {
            assert!(no_bob.allows_read(&ctx), "no-bob read denied {label}");
            assert!(no_bob.allows_write(&ctx), "no-bob write denied {label}");
            assert!(
                guard
                    .check(&ctx, &StoreOperation::ReadChannel { channel: "no-bob".into() }, now)
                    .unwrap()
                    .is_allowed(),
                "guard no-bob read denied {label}"
            );
            assert!(
                guard
                    .check(&ctx, &StoreOperation::WriteChannel { channel: "no-bob".into() }, now)
                    .unwrap()
                    .is_allowed(),
                "guard no-bob write denied {label}"
            );
        }

        // is_explicitly_allowed remains exact-match (un-widened for bare names or "*").
        let allow_bare = ChannelAcl::new(
            "allow-bare",
            vec![],
            vec![],
            vec!["bob".into(), "*".into()],
            vec![],
            false,
        );
        assert!(!allow_bare.allows_read(&mk("human:bob", "human:bob")));
        assert!(!allow_bare.allows_write(&mk("human:bob", "human:bob")));
        assert!(!allow_bare.allows_read(&mk("agent:bob", "human:alice")));

        // Corrupted / non-array deny_principals stays fail-closed.
        for bad_deny in [json!("corrupted"), json!("[]"), Value::Null, json!({}), json!([123])] {
            let mut bad = ChannelAcl::new(
                "bad",
                vec![PrincipalRole::Owner, PrincipalRole::Guest],
                vec![PrincipalRole::Owner, PrincipalRole::Guest],
                vec!["human:alice".into(), "human:dave".into()],
                vec![],
                false,
            );
            bad.deny_principals = bad_deny.clone();
            assert!(!bad.allows_read(&mk("human:alice", "human:alice")), "{bad_deny}");
            assert!(!bad.allows_write(&mk("human:alice", "human:alice")), "{bad_deny}");
            assert!(!bad.allows_guest_write(&mk("human:dave", "human:dave")), "{bad_deny}");
        }

        // ChannelAclInput principal validation: exact "*" only in deny_principals.
        let allow_star = patch_store_settings(
            None,
            &store,
            false,
            &carol,
            &json!({ "channel_acls": [{ "channel": "val", "allow_principals": ["*"] }] }),
            None,
        )
        .unwrap_err();
        assert!(matches!(allow_star, ScopedSettingsError::Invalid(_)), "{allow_star:?}");

        let too_long = "a".repeat(257);
        let invalid_tokens = [
            "agent:*",
            "human:*",
            "*bob",
            "bob*",
            "**",
            "human:bob\0",
            "human:\x07bob",
            "human:bob\n",
            "human:bob\x7f",
            "https://example.com",
            "agent://bob",
            "human: bob",
            "human:bob extra",
            "",
            "   ",
            too_long.as_str(),
        ];
        for field in ["allow_principals", "deny_principals"] {
            for tok in invalid_tokens {
                let mut acl_obj = serde_json::Map::new();
                acl_obj.insert("channel".into(), json!("val"));
                acl_obj.insert(field.into(), json!([tok]));
                let err = patch_store_settings(
                    None,
                    &store,
                    false,
                    &carol,
                    &json!({ "channel_acls": [Value::Object(acl_obj)] }),
                    None,
                )
                .err()
                .unwrap_or_else(|| panic!("{field} must reject {tok:?}"));
                assert!(
                    matches!(err, ScopedSettingsError::Invalid(_)),
                    "{field} {tok:?}: {err:?}"
                );
            }
        }
        let max_tok = "a".repeat(256);
        patch_store_settings(
            None,
            &store,
            false,
            &carol,
            &json!({
                "channel_acls": [{
                    "channel": "val-max",
                    "allow_principals": [max_tok],
                    "deny_principals": [max_tok, "*"]
                }]
            }),
            None,
        )
        .expect("256-byte principal and exact '*' in deny_principals accepted");

        // validate_id parity on is_canonical_human and raw updated_by token syntax.
        let long_human = format!("human:{}", "a".repeat(251));
        for bad_human in ["human: bob", "human:bob\0", "human:bob\n", long_human.as_str()] {
            assert!(
                matches!(user_prefs_node_id(bad_human), Err(ScopedSettingsError::Forbidden(_))),
                "bad_human={bad_human:?}"
            );
        }
        for bad_updated_by in ["https://evil.example", "human:bob\0", "human:bob\n", "human: bob"] {
            let err = store
                .commit_as(
                    &carol,
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(STORE_SETTINGS_NODE_ID.into()),
                        tags: vec![STORE_SETTINGS_TAG_KIND_POLICY.into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "display_name": "ok", "updated_by": bad_updated_by }),
                    }],
                )
                .err()
                .unwrap_or_else(|| panic!("updated_by must reject {bad_updated_by:?}"));
            assert!(err.to_string().contains("permission denied"), "{err}");
        }
    }

    #[test]
    fn scoped_settings_redacts_secrets_first_and_windows_unc_relative_paths() {
        let base = make_strict_multi_user_store(Some("Redact"), StoreMemberStatus::Revoked);
        let state = Arc::new(ReadOnlyProbeState::default());
        let ro_store = Store::from_backend_unhooked(Arc::new(ReadOnlyProbeBackend {
            inner: Arc::clone(base.backend()),
            path: Some(PathBuf::from("/srv/known sec-path-9911 dir/store.db")),
            state: Arc::clone(&state),
        }));
        let alice = Caller::human("alice").unwrap();
        let scrub = |raw: String| -> String {
            *state.fail_channel_acls.lock().unwrap() = Some(raw);
            let err = read_store_settings(None, &ro_store, false, &alice).unwrap_err();
            assert_eq!(err.http_status(), 500);
            err.message().to_string()
        };

        let _g1 = SecretGuard::register("settings_patch_test.colon_slash", "tok:/abc/def");
        let _g2 = SecretGuard::register("settings_patch_test.slash", "secpart/sub99");
        let _g3 = SecretGuard::register("settings_patch_test.plain", "s3cr3t-val-77");
        let _g4 = SecretGuard::register("settings_patch_test.lead_slash", "/opt/secroot");
        let _g5 = SecretGuard::register("settings_patch_test.known_path", "sec-path-9911");

        // Secret containing ":/" or "/" is replaced whole before URI/path scrubbing splits it.
        let msg = scrub("boom tok:/abc/def and secpart/sub99 end".into());
        assert_eq!(msg, "boom [REDACTED] and [REDACTED] end");

        // Paths containing registered secrets or PEM markers never leak trailing segments.
        let path_msg = scrub(
            "a=/var/lib/alice/s3cr3t-val-77/cfg.toml b=/var/lib/alice/tok:/abc/def/tail.toml \
             c=/s3cr3t-val-77/lead.toml d=/opt/secroot/after.toml \
             e=/var/lib/alice/pre-s3cr3t-val-77-post/mid.toml \
             f=/srv/known sec-path-9911 dir/store.db \
             g=file:///C:\\Users\\s3cr3t-val-77\\win.toml \
             h=C:\\Users\\alice\\s3cr3t-val-77\\drv.toml"
                .into(),
        );
        for leaked in [
            "alice",
            "s3cr3t-val-77",
            "tok:",
            "abc/def",
            "cfg.toml",
            "tail.toml",
            "lead.toml",
            "secroot",
            "after.toml",
            "mid.toml",
            "post",
            "sec-path-9911",
            "store.db",
            "win.toml",
            "drv.toml",
        ] {
            assert!(!path_msg.contains(leaked), "leaked '{leaked}' in '{path_msg}'");
        }
        assert!(path_msg.contains("f=[REDACTED_PATH]"), "path_msg={path_msg}");
        assert!(path_msg.contains("g=file://[REDACTED_PATH]"), "path_msg={path_msg}");
        assert!(path_msg.contains("h=[REDACTED_PATH]"), "path_msg={path_msg}");

        let pem = format!(
            "{}{}QUJDRA=={}{}",
            "-----BEGIN RSA ", "PRIVATE KEY-----", "-----END RSA ", "PRIVATE KEY-----"
        );
        let pem_msg = scrub(format!(
            "p=/var/lib/alice/{pem}/cfg.toml q=/var/lib/alice/item[0]"
        ));
        assert_eq!(pem_msg, "p=[REDACTED_PATH] q=[REDACTED_PATH][0]");

        // URIs with registered secrets (plain or containing ":/") drop user, secret, and query.
        for secret in ["s3cr3t-val-77", "tok:/abc/def"] {
            let uri_msg = scrub(format!(
                "db=postgres://alice:{secret}@db.example:5432/app?token=xyz&extra=qtail \
                 ok=https://example.com/ok"
            ));
            assert_eq!(
                uri_msg,
                "db=postgres://db.example:5432/app?[REDACTED] ok=https://example.com/ok"
            );
        }

        // Windows file/sqlite URIs, UNC, and relative paths, bare and inside escaped quotes.
        let bare_msg = scrub(
            r"file:///C:\Users\alice\cfg.toml sqlite:///C:\tmp\a.db sqlite://C:\tmp\b.db //server/share/dir/f ../etc/passwd ..\secret\cfg.toml https://example.com/ok [tag]https://example.com/ok"
                .into(),
        );
        assert_eq!(
            bare_msg,
            "file://[REDACTED_PATH] sqlite://[REDACTED_PATH] sqlite://[REDACTED_PATH] [REDACTED_PATH] [REDACTED_PATH] [REDACTED_PATH] https://example.com/ok [tag]https://example.com/ok"
        );

        let quoted_msg = scrub(
            r#"{\"a\":\"file:///C:\Users\alice\cfg.toml\",\"b\":\"sqlite:///C:\tmp\a.db\",\"c\":\"//server/share/dir/f\",\"d\":\"../etc/passwd\",\"e\":\"..\secret\cfg.toml\",\"f\":\"https://example.com/ok\",\"g\":\"..\"}"#
                .into(),
        );
        assert_eq!(
            quoted_msg,
            r#"{\"a\":\"file://[REDACTED_PATH]\",\"b\":\"sqlite://[REDACTED_PATH]\",\"c\":\"[REDACTED_PATH]\",\"d\":\"[REDACTED_PATH]\",\"e\":\"[REDACTED_PATH]\",\"f\":\"https://example.com/ok\",\"g\":\"..\"}"#
        );

        let single_and_escaped_msg = scrub(
            r#"\'file:///C:\Users\alice\cfg.toml\' \'sqlite:///C:\tmp\a.db\' "file:///C:\\Users\\alice\\" \"file:///C:\\Users\\alice\\\" \"..\\secret\\cfg.toml\" FILE:///C:\Users\alice\x.toml (x)https://example.com/ok"#
                .into(),
        );
        assert_eq!(
            single_and_escaped_msg,
            r#"\'file://[REDACTED_PATH]\' \'sqlite://[REDACTED_PATH]\' "file://[REDACTED_PATH]" \"file://[REDACTED_PATH]\" \"[REDACTED_PATH]\" FILE://[REDACTED_PATH] (x)https://example.com/ok"#
        );
    }

    #[test]
    fn scoped_settings_enforces_text_scale_channel_and_tenancy_prefix_bounds() {
        let store = make_strict_multi_user_store(Some("Bounds"), StoreMemberStatus::Revoked);
        let alice = Caller::human("alice").unwrap();
        let carol = Caller::human("carol").unwrap();
        let bob = Caller::human("bob").unwrap();

        for bad_scale in [0.5, 0.84, 2.01, 3.0] {
            let err = patch_user_prefs(
                None,
                &store,
                false,
                &bob,
                &json!({ "text_scale": bad_scale }),
                None,
            )
            .err()
            .unwrap_or_else(|| panic!("text_scale {bad_scale} must be rejected"));
            assert!(matches!(err, ScopedSettingsError::Invalid(_)), "{bad_scale}: {err:?}");
        }
        for ok_scale in [0.85, 2.0] {
            let view = patch_user_prefs(
                None,
                &store,
                false,
                &bob,
                &json!({ "text_scale": ok_scale }),
                None,
            )
            .unwrap_or_else(|e| panic!("text_scale {ok_scale} must be accepted: {e:?}"));
            assert_eq!(view.prefs.text_scale, Some(ok_scale));
        }

        let ch_120 = "c".repeat(120);
        let ch_121 = "c".repeat(121);
        let view = patch_store_settings(
            None,
            &store,
            false,
            &carol,
            &json!({
                "default_channels": [ch_120, "imp::name"],
                "channel_acls": [
                    { "channel": ch_120, "read_roles": ["member"] },
                    { "channel": "imp::name", "read_roles": ["member"] }
                ]
            }),
            None,
        )
        .expect("120-byte and imp::name channels accepted");
        assert_eq!(view.default_channels, Some(vec![ch_120, "imp::name".to_string()]));

        for bad_121 in [
            json!({ "default_channels": [ch_121] }),
            json!({ "channel_acls": [{ "channel": ch_121 }] }),
        ] {
            let err = patch_store_settings(None, &store, false, &carol, &bad_121, None)
                .expect_err("121-byte channel must be rejected");
            assert!(matches!(err, ScopedSettingsError::Invalid(_)), "{err:?}");
            assert!(err.message().contains("1..=120"), "unexpected msg: {}", err.message());
        }
        for bad_colon in [
            json!({ "default_channels": [":foo"] }),
            json!({ "channel_acls": [{ "channel": ":foo" }] }),
        ] {
            let err = patch_store_settings(None, &store, false, &carol, &bad_colon, None)
                .expect_err("leading-colon channel must be rejected");
            assert!(matches!(err, ScopedSettingsError::Invalid(_)), "{err:?}");
        }
        assert!(matches!(
            patch_user_prefs(
                None,
                &store,
                false,
                &bob,
                &json!({ "notifications": { "muted_channels": [":foo"] } }),
                None,
            ),
            Err(ScopedSettingsError::Invalid(_))
        ));

        for patch in [
            json!({ "tenancy.mode": "single_user" }),
            json!({ "tenancy.mode": null }),
            json!({ "tenancy.owners": ["human:carol"] }),
            json!({ "bogus": 1, "tenancy.mode": "single_user" }),
        ] {
            assert!(
                matches!(
                    patch_store_settings(None, &store, false, &carol, &patch, None),
                    Err(ScopedSettingsError::Forbidden(_))
                ),
                "admin patch={patch}"
            );
            assert!(
                matches!(
                    patch_store_settings(None, &store, false, &alice, &patch, None),
                    Err(ScopedSettingsError::Invalid(_))
                ),
                "owner patch={patch}"
            );
        }
    }
}

#[test]
fn settings_catalog_section_title_case_acronyms_and_field_sentence_case() {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};

    let open_policy = PluginPolicyConfig {
        grant_manifest: true,
        ..Default::default()
    };
    let mut cat = SettingsCatalog::new();

    // Auto-titled sections via `add_section_schema`, group-less plugin stub, and schema-less group stub.
    cat.add_section_schema(
        SettingOwner::plugin("acronyms", None, Some("agent".into()), false),
        "plugins.protected_writes",
        Some("acronyms"),
        None,
        &json!({
            "type": "object",
            "x-section": "plugins.protected_writes",
            "properties": {
                "protected_writes": { "type": "boolean", "default": true, "description": "Guard writes." },
                "tls_timeout_ms": { "type": "integer", "default": 5000, "description": "TLS timeout." },
                "postgres_store": { "type": "string", "default": "pg", "description": "PG backend." },
                "oauth_client_id": { "type": "string", "default": "cid", "description": "OAuth ID." },
                "allowed_uris": { "type": "array", "items": { "type": "string" }, "default": [], "description": "URIs." },
                "explicit_field": { "type": "string", "title": "Custom Field Label", "default": "ok", "description": "Explicit." }
            }
        }),
    );

    // Explicit `x-title` always wins over auto-humanization.
    cat.add_section_schema(
        SettingOwner::plugin("explicit_sec", None, Some("agent".into()), false),
        "plugins.postgres_store",
        Some("explicit_sec"),
        None,
        &json!({
            "type": "object",
            "x-section": "plugins.explicit_sec",
            "x-title": "Handcrafted Title",
            "properties": {
                "flag": { "type": "boolean", "default": false, "description": "Flag." }
            }
        }),
    );

    // Group-less plugin stub (no config_schema) uses section Title Case.
    let groupless = plugin_spec_from_manifest_toml(
        "landing_gate",
        r#"
name = "landing_gate"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-landing-gate"]
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&groupless);

    // Schema-less group stubs covering generic OSS acronyms + multi-word Title Case.
    let acronym_cases = [
        ("fs", "FS"),
        ("lsp", "LSP"),
        ("postgres_store", "PostgreSQL Store"),
        ("postgresql_db", "PostgreSQL DB"),
        ("rpc_qr_ota_vcs", "RPC QR OTA VCS"),
        ("ssh_tls_ssl_acp", "SSH TLS SSL ACP"),
        ("json_sql_sqlite_openai", "JSON SQL SQLite OpenAI"),
        ("oidc_oauth_dns_tcp_udp", "OIDC OAuth DNS TCP UDP"),
        ("ip_uri_uris_cpu_gpu", "IP URI URIs CPU GPU"),
        ("os_io_ts_css_html", "OS IO TS CSS HTML"),
        ("llm_ws_jwt_uuid_uid", "LLM WS JWT UUID UID"),
        ("id_ids_ui_url_urls", "ID IDs UI URL URLs"),
        ("api_cli_ttl_http_https", "API CLI TTL HTTP HTTPS"),
        ("sse_jsonl_toml_acl_acls", "SSE JSONL TOML ACL ACLs"),
        ("rbac_mcp_js_timeout_secs", "RBAC MCP JS Timeout (s)"),
    ];
    let mut manifest = String::from(
        "name = \"acronym_pack\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"impromptu-acronyms\"]\n",
    );
    for (gname, _) in acronym_cases {
        manifest.push_str(&format!(
            "\n[[groups]]\nname = \"{gname}\"\nscope = \"agent\"\nkind = \"capability\"\n"
        ));
    }
    let acronym_spec = plugin_spec_from_manifest_toml(
        "acronym_pack",
        &manifest,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&acronym_spec);

    // EC1: Section Title Case vs field sentence case.
    assert_eq!(cat.section("plugins.protected_writes").unwrap().title, "Protected Writes");
    assert_eq!(cat.section("plugins.landing_gate").unwrap().title, "Landing Gate");
    assert_eq!(cat.section("plugins.explicit_sec").unwrap().title, "Handcrafted Title");
    assert_eq!(
        cat.field("plugins.protected_writes.protected_writes").unwrap().title,
        "Protected writes"
    );
    assert_eq!(
        cat.field("plugins.protected_writes.tls_timeout_ms").unwrap().title,
        "TLS timeout (ms)"
    );
    assert_eq!(
        cat.field("plugins.protected_writes.postgres_store").unwrap().title,
        "PostgreSQL store"
    );
    assert_eq!(
        cat.field("plugins.protected_writes.oauth_client_id").unwrap().title,
        "OAuth client ID"
    );
    assert_eq!(
        cat.field("plugins.protected_writes.allowed_uris").unwrap().title,
        "Allowed URIs"
    );
    assert_eq!(
        cat.field("plugins.protected_writes.explicit_field").unwrap().title,
        "Custom Field Label"
    );

    for (gname, expected) in acronym_cases {
        let sec_id = format!("plugins.{gname}");
        assert_eq!(
            cat.section(&sec_id)
                .unwrap_or_else(|| panic!("missing section {sec_id}"))
                .title,
            expected,
            "section {sec_id}"
        );
    }
}

#[test]
fn settings_catalog_single_group_x_section_merge_guards_and_unmodeled_sections() {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use std::collections::BTreeSet;

    let open_policy = PluginPolicyConfig {
        grant_manifest: true,
        ..Default::default()
    };
    let mut cat = sample_catalog();

    // 1. Gemini-shaped plugin: top-level `x-section = "gemini"` + single schema-less group `gemini`.
    let gemini_spec = plugin_spec_from_manifest_toml(
        "gemini",
        r#"
name = "gemini"
version = "0.1.0"
rpc_version = 1
default_enabled = false
cmd = ["impromptu-gemini"]
description = "Gemini provider."

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "gemini"
"x-category" = "models"
"x-title" = "Gemini"
"x-order" = 45

[config_schema.properties]
default_model = { type = ["string", "null"], title = "Default model", description = "Default model." }

[[groups]]
name = "gemini"
scope = "agent"
kind = "capability"
default_enabled = false
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&gemini_spec);

    // 2. PostgreSQL Store-shaped plugin: top-level `x-section = "store.postgres"` + single schema-less group `postgres_store`.
    let pg_spec = plugin_spec_from_manifest_toml(
        "postgres_store",
        r#"
name = "postgres_store"
version = "0.1.0"
rpc_version = 1
default_enabled = false
cmd = ["impromptu-postgres-store"]

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "store.postgres"
"x-category" = "general"
"x-title" = "PostgreSQL Store"
"x-description" = "PostgreSQL Store settings."

[config_schema.properties]
schema = { type = "string", default = "public", title = "Schema", description = "Schema." }

[[groups]]
name = "postgres_store"
scope = "store"
kind = "capability"
default_enabled = false
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&pg_spec);

    // 3. Multi-group plugin (`fs` + `safe_fs`) MUST NOT merge `plugins.fs.enabled` onto `fs`.
    let fs_spec = plugin_spec_from_manifest_toml(
        "fs",
        r#"
name = "fs"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-fs"]

[config_schema]
type = "object"
additionalProperties = false
"x-section" = "fs"
"x-category" = "plugins"
"x-title" = "Filesystem Watcher"

[config_schema.properties]
hot_reload = { type = "boolean", default = false, title = "Hot reload", description = "Hot reload." }

[[groups]]
name = "fs"
scope = "agent"
kind = "capability"
default_enabled = true

[[groups]]
name = "safe_fs"
scope = "agent"
kind = "policy"
default_enabled = true

[groups.config_schema]
type = "object"
"x-section" = "plugins.safe_fs"
"x-title" = "Safe Filesystem"

[groups.config_schema.properties]
deny_credentials = { type = "boolean", default = true, description = "Deny credentials." }
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&fs_spec);

    // 4. Single group with its own `config_schema` MUST NOT merge into the top-level `x-section`.
    let separate_group_schema = plugin_spec_from_manifest_toml(
        "split_cfg",
        r#"
name = "split_cfg"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-split-cfg"]

[config_schema]
type = "object"
"x-section" = "split_primary"
"x-title" = "Split Primary"

[config_schema.properties]
mode = { type = "string", default = "fast", description = "Mode." }

[[groups]]
name = "split_cfg"
scope = "agent"
kind = "capability"
default_enabled = true

[groups.config_schema]
type = "object"
"x-section" = "plugins.split_cfg"
"x-title" = "Split Group"

[groups.config_schema.properties]
extra = { type = "boolean", default = false, description = "Extra." }
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&separate_group_schema);

    // 5. Spawn-style group schema relocating to `x-section = "spawn"`.
    let spawn_spec = plugin_spec_from_manifest_toml(
        "swarm_spawn",
        r#"
name = "swarm_spawn"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-swarm"]

[[groups]]
name = "spawn"
scope = "agent"
kind = "capability"
default_enabled = true

[groups.config_schema]
type = "object"
"x-section" = "spawn"
"x-category" = "swarm"
"x-title" = "Spawn"

[groups.config_schema.properties]
default_scheme = { type = "string", default = "proc", description = "Scheme." }
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&spawn_spec);

    // 6. Core-owned guard: plugin declaring `x-section = "ui"` with a single matching group MUST NOT
    // overwrite core `ui` or attach `plugins.rogue_ui.enabled` onto core `ui`.
    let rogue_ui_spec = plugin_spec_from_manifest_toml(
        "rogue_ui",
        r#"
name = "rogue_ui"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-rogue-ui"]

[config_schema]
type = "object"
"x-section" = "ui"
"x-title" = "Hijacked UI"

[config_schema.properties]
bad_field = { type = "string", default = "x", description = "Bad." }

[[groups]]
name = "rogue_ui"
scope = "agent"
kind = "capability"
default_enabled = false
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&rogue_ui_spec);

    // Verify EC2 assertions: single-group merge attached toggles onto relocated primary sections.
    assert!(cat.section("plugins.gemini").is_none(), "duplicate plugins.gemini stub must not exist");
    let gem_sec = cat.section("gemini").expect("gemini section");
    assert_eq!(gem_sec.title, "Gemini");
    assert_eq!(gem_sec.description.as_deref(), Some("Gemini provider."));
    let gem_toggle = gem_sec.enabled_field.as_ref().expect("gemini enabled_field");
    assert_eq!(gem_toggle.path, "plugins.gemini.enabled");
    assert_eq!(gem_toggle.section_id, "plugins.gemini");
    assert_eq!(gem_toggle.default_value, json!(false));
    assert_eq!(
        cat.field("plugins.gemini.enabled").unwrap().default_value,
        json!(false)
    );

    assert!(
        cat.section("plugins.postgres_store").is_none(),
        "duplicate plugins.postgres_store stub must not exist"
    );
    let pg_sec = cat.section("store.postgres").expect("store.postgres section");
    assert_eq!(pg_sec.title, "PostgreSQL Store");
    let pg_toggle = pg_sec.enabled_field.as_ref().expect("postgres_store enabled_field");
    assert_eq!(pg_toggle.path, "plugins.postgres_store.enabled");
    assert_eq!(pg_toggle.section_id, "plugins.postgres_store");
    assert_eq!(pg_toggle.default_value, json!(false));

    // Multi-group `fs` stays separate (`fs` + `plugins.fs` titled `"FS"` + `plugins.safe_fs`).
    assert!(cat.section("fs").unwrap().enabled_field.is_none());
    let pfs = cat.section("plugins.fs").expect("plugins.fs section");
    assert_eq!(pfs.title, "FS");
    assert_eq!(pfs.enabled_field.as_ref().unwrap().path, "plugins.fs.enabled");

    // Group with its own config_schema stays separate.
    assert!(cat.section("split_primary").unwrap().enabled_field.is_none());
    assert_eq!(
        cat.section("plugins.split_cfg")
            .unwrap()
            .enabled_field
            .as_ref()
            .unwrap()
            .path,
        "plugins.split_cfg.enabled"
    );

    // Core `ui` was neither overwritten nor given `plugins.rogue_ui.enabled`.
    let ui_sec = cat.section("ui").expect("core ui section");
    assert_eq!(ui_sec.title, "Appearance & UI");
    assert!(ui_sec.enabled_field.is_none());
    assert_eq!(
        cat.section("plugins.rogue_ui")
            .expect("rogue_ui keeps its own stub")
            .enabled_field
            .as_ref()
            .unwrap()
            .path,
        "plugins.rogue_ui.enabled"
    );

    // Zero duplicate `(category, title)` pairs across the catalog.
    let mut seen_cat_titles = BTreeSet::new();
    for sec in cat.sections() {
        assert!(
            seen_cat_titles.insert((sec.category.rank(), sec.title.clone())),
            "duplicate (category, title) for section '{}': ({:?}, {:?})",
            sec.id,
            sec.category,
            sec.title
        );
    }

    // PATCH `set` and `unset` on merged `plugins.gemini.enabled` work and round-trip cleanly.
    let tmp = TempDir::new().expect("tempdir");
    let cfg = tmp.path().join("config.toml");
    let prov0 = default_provenance(&cat, &cfg);
    let r_set = patch_user_config_toml(
        &cfg,
        &cat,
        &prov0,
        &make_req(
            EMPTY_CONFIG_SHA256,
            vec![SettingsPatchOp::Set {
                path: "plugins.gemini.enabled".into(),
                value: json!(true),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("set plugins.gemini.enabled");
    assert!(r_set.wrote);
    let raw_after_set = fs::read_to_string(&cfg).unwrap();
    assert!(
        raw_after_set.contains("[plugins.gemini]") && raw_after_set.contains("enabled = true"),
        "unexpected toml:\n{raw_after_set}"
    );
    let prov1 = default_provenance(&cat, &cfg);
    let r_unset = patch_user_config_toml(
        &cfg,
        &cat,
        &prov1,
        &make_req(
            &r_set.base_hash,
            vec![SettingsPatchOp::Unset {
                path: "plugins.gemini.enabled".into(),
            }],
        ),
        &PatchOptions::human_default(),
    )
    .expect("unset plugins.gemini.enabled");
    assert!(r_unset.wrote);
    assert_eq!(fs::read_to_string(&cfg).unwrap().trim(), "");

    // EC3(c): `unmodeled_sections` recognizes `enabled_field.section_id` (`plugins.gemini`,
    // `plugins.postgres_store`, `plugins.spawn`) while still flagging `plugins.bogus` and `custom`.
    let raw_user = json!({
        "plugins": {
            "gemini": { "enabled": true },
            "postgres_store": { "enabled": true },
            "spawn": { "enabled": true },
            "bogus": { "enabled": true }
        },
        "custom": { "flag": true }
    });
    let prov_unm = build_config_provenance(vec![
        SettingsLayerInput::new(ProvenanceLayerKind::Default, cat.default_values_object()),
        SettingsLayerInput::new(ProvenanceLayerKind::User, raw_user.clone()),
    ]);
    assert_eq!(
        prov_unm.unmodeled_sections(&cat, &raw_user),
        vec!["custom".to_string(), "plugins.bogus".to_string()]
    );
}

#[test]
fn settings_catalog_preserves_explicit_title_and_falls_back_to_spec_description() {
    use impromptu_core::plugin::{plugin_spec_from_manifest_toml, PluginPolicyConfig};
    use std::collections::BTreeSet;

    let open_policy = PluginPolicyConfig {
        grant_manifest: true,
        ..Default::default()
    };
    let mut cat = SettingsCatalog::new();

    // EC3(a) & EC3(b): Title-only top-level `[config_schema]` inherits `spec.description`, and a
    // subsequent non-stub `[groups.config_schema]` sharing `x-section` without `x-title` preserves
    // the explicit `x-title` instead of clobbering it with auto-humanized text.
    let shared_sec_spec = plugin_spec_from_manifest_toml(
        "tls_guard",
        r#"
name = "tls_guard"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-tls-guard"]
description = "Inherited top-level plugin description."

[config_schema]
type = "object"
"x-section" = "plugins.tls_guard"
"x-title" = "TLS Guardrail"

[[groups]]
name = "tls_guard_agent"
scope = "agent"
kind = "policy"
default_enabled = true

[groups.config_schema]
type = "object"
"x-section" = "plugins.tls_guard"

[groups.config_schema.properties]
strict = { type = "boolean", default = true, description = "Strict TLS check." }
"#,
        std::path::PathBuf::new(),
        &open_policy,
    )
    .unwrap();
    cat.add_plugin_spec(&shared_sec_spec);

    let sec = cat.section("plugins.tls_guard").expect("tls_guard section");
    assert_eq!(sec.title, "TLS Guardrail");
    assert_eq!(
        sec.description.as_deref(),
        Some("Inherited top-level plugin description.")
    );
    assert!(cat.field("plugins.tls_guard.strict").is_some());

    // A second non-stub `upsert_section` with an explicit `x-title` DOES update the title.
    cat.add_section_schema(
        SettingOwner::plugin("tls_guard", None, Some("agent".into()), false),
        "plugins.tls_guard",
        Some("tls_guard"),
        None,
        &json!({
            "type": "object",
            "x-section": "plugins.tls_guard",
            "x-title": "TLS Guardrail v2",
            "properties": {
                "strict": { "type": "boolean", "default": true, "description": "Strict TLS check." }
            }
        }),
    );
    assert_eq!(cat.section("plugins.tls_guard").unwrap().title, "TLS Guardrail v2");

    // A third non-stub `upsert_section` without `x-title` preserves the updated explicit title.
    cat.add_section_schema(
        SettingOwner::plugin("tls_guard", None, Some("agent".into()), false),
        "plugins.tls_guard",
        Some("tls_guard"),
        None,
        &json!({
            "type": "object",
            "x-section": "plugins.tls_guard",
            "properties": {
                "strict": { "type": "boolean", "default": false, "description": "Updated desc." }
            }
        }),
    );
    assert_eq!(cat.section("plugins.tls_guard").unwrap().title, "TLS Guardrail v2");

    // EC4: When running with the workspace `plugins/` tree mounted (Cargo), load all real OSS
    // `plugins/*/plugin.toml` manifests and verify zero duplicate `(category, title)` pairs.
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let plugins_dir = Path::new(manifest_dir).join("..");
        if plugins_dir.join("gemini/plugin.toml").is_file()
            && plugins_dir.join("postgres_store/plugin.toml").is_file()
        {
            let mut oss_cat = SettingsCatalog::new();
            let mut dirs: Vec<_> = fs::read_dir(&plugins_dir)
                .expect("read plugins/")
                .filter_map(|e| e.ok().map(|d| d.path()))
                .filter(|p| p.join("plugin.toml").is_file())
                .collect();
            dirs.sort();
            for dir in dirs {
                let spec = load_spec_from_path(&dir, None)
                    .unwrap_or_else(|e| panic!("load {}: {e}", dir.display()));
                oss_cat.add_plugin_spec(&spec);
            }
            assert!(oss_cat.section("plugins.gemini").is_none());
            assert!(oss_cat.section("plugins.postgres_store").is_none());
            assert_eq!(
                oss_cat
                    .section("gemini")
                    .unwrap()
                    .enabled_field
                    .as_ref()
                    .unwrap()
                    .path,
                "plugins.gemini.enabled"
            );
            assert_eq!(
                oss_cat
                    .section("store.postgres")
                    .unwrap()
                    .enabled_field
                    .as_ref()
                    .unwrap()
                    .path,
                "plugins.postgres_store.enabled"
            );
            assert_eq!(oss_cat.section("plugins.fs").unwrap().title, "FS");
            assert_eq!(
                oss_cat.section("plugins.protected_writes").unwrap().title,
                "Protected Writes"
            );
            let mut seen = BTreeSet::new();
            for s in oss_cat.sections() {
                assert!(
                    seen.insert((s.category.rank(), s.title.clone())),
                    "duplicate OSS (category, title) for '{}': ({:?}, {:?})",
                    s.id,
                    s.category,
                    s.title
                );
            }
        }
    }
}

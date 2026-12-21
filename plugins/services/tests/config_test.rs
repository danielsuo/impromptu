//! Unit tests for `impromptu_config` path resolution and TOML/JSON5 loading.

use impromptu_core::config::{is_loopback_addr, is_loopback_host, default_config_path, find_unresolved_redacted, load_config_json, parse_config_str, render_config_toml, resolve_config_path, resolve_path, resolve_path_with_roots, restore_redacted_secrets, save_config_json, state_dir, try_load_config, try_load_config_section};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::rpc::validate_json_schema;
use impromptu_core::emit::SchemeRouter;
use std::sync::Arc;
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static ENV_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Sample {
    name: String,
    retries: u32,
}

#[test] // allow_core_test
fn path_resolution_config_loading_and_xdg_dirs() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let xdg = tmp.path().join("xdg");
    let vars = [
        ("HOME", "/tmp/h"),
        ("IMP_TEST_V", "n/d"),
        ("IMP_REPO_ROOT", "/tmp/r"),
        ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
        ("XDG_STATE_HOME", "/tmp/st"),
    ];
    let saved: Vec<_> = vars
        .iter()
        .map(|&(k, v)| {
            let o = std::env::var(k).ok();
            std::env::set_var(k, v);
            (k, o)
        })
        .collect();

    assert_eq!((resolve_path(""), resolve_path("  \n")), (None, None));
    assert_eq!(resolve_path(" ~/s/$IMP_TEST_V/S.md "), Some(PathBuf::from("/tmp/h/s/n/d/S.md")));
    assert_eq!(resolve_path("//c/x.toml"), Some(PathBuf::from("/tmp/r/c/x.toml")));
    let roots = &[("//custom/", Path::new("/opt/c"))];
    assert_eq!(resolve_path_with_roots("//custom/a", roots), Some(PathBuf::from("/opt/c/a")));
    assert_eq!(resolve_path_with_roots("//other/b", roots), Some(PathBuf::from("/tmp/r/other/b")));

    let w = |f: &str, b: &str| {
        let p = tmp.path().join(f);
        std::fs::write(&p, b).unwrap();
        p
    };
    let s = |n: &str, r| Sample { name: n.into(), retries: r };
    assert_eq!(
        try_load_config_section::<Sample>(&tmp.path().join("m.toml"), "sample").unwrap(),
        Sample::default()
    );
    for (f, body, exp) in [
        ("c.toml", "[sample]\nname = \"a\"\nretries = 3\n", Ok(s("a", 3))),
        ("o.toml", "[other]\nname = \"x\"\n", Ok(Sample::default())),
        ("c.jsonc", "{ // c\n \"sample\": { \"name\": \"b\", \"retries\": 7, }, }", Ok(s("b", 7))),
        ("c.json", r#"{"sample":{"name":"g"}}"#, Ok(s("g", 0))),
        ("bad.toml", "[sample\nname = ", Err("invalid TOML")),
        ("bad.jsonc", "{bad", Err("invalid JSON5")),
        ("wrong.toml", "[sample]\nretries = \"x\"\n", Err("invalid [sample]")),
    ] {
        let got = try_load_config_section::<Sample>(&w(f, body), "sample");
        match exp {
            Ok(e) => assert_eq!(got.unwrap(), e, "{f}"),
            Err(sub) => assert!(got.unwrap_err().contains(sub), "{f}"),
        }
    }

    assert_eq!(
        (state_dir(), resolve_config_path(None)),
        (PathBuf::from("/tmp/st/impromptu"), None)
    );
    let exp = w("w.toml", "name = \"w\"\nretries = 5\n");
    assert_eq!(
        (resolve_config_path(Some(&exp)), try_load_config::<Sample>(&exp).unwrap()),
        (Some(exp), s("w", 5))
    );
    assert_eq!(
        try_load_config::<Sample>(&w("w.jsonc", "{//c\n\"name\":\"j\",\"retries\":2}")).unwrap(),
        s("j", 2)
    );
    assert!(try_load_config::<Sample>(&tmp.path().join("no.toml"))
        .unwrap_err()
        .contains("failed to read"));
    assert!(try_load_config::<Sample>(&w("b.toml", "name=["))
        .unwrap_err()
        .contains("invalid TOML"));
    let def = default_config_path();
    std::fs::create_dir_all(def.parent().unwrap()).unwrap();
    std::fs::write(&def, "name = \"d\"\n").unwrap();
    assert_eq!(resolve_config_path(None), Some(def));
    for (k, o) in saved {
        match o {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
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
    assert!(validate_json_schema(&json!({"type": "object", "required": ["a"], "properties": {"a": {"type": "integer"}}}), &json!({"a": 1})).is_ok());
    assert!(validate_json_schema(&json!({"type": "integer"}), &json!("bad")).is_err());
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

#[test]
fn load_render_and_save_config_preserves_redacted_secrets() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("nested").join("config.toml");

    // Missing file loads as empty object.
    assert_eq!(load_config_json(&cfg_path).unwrap(), json!({}));

    // Initial write creates parent dir and renders TOML, stripping nulls.
    let initial = json!({
        "ui": { "port": 7700, "auth_token": "super-secret-token", "unused": null },
        "store": { "path": "/tmp/s.db" }
    });
    let saved = save_config_json(&cfg_path, &initial, None).unwrap();
    assert_eq!(saved["ui"]["auth_token"], json!("super-secret-token"));
    assert!(saved["ui"].get("unused").is_none());

    // Round-trip redacted view + edit preserves disk secret when "[REDACTED]" is sent back.
    let loaded = load_config_json(&cfg_path).unwrap();
    let mut redacted = redact_json(&loaded);
    assert_eq!(redacted["ui"]["auth_token"], json!("[REDACTED]"));
    redacted["ui"]["port"] = json!(7788);
    let updated = save_config_json(&cfg_path, &redacted, None).unwrap();
    assert_eq!(updated["ui"]["port"], json!(7788));
    assert_eq!(updated["ui"]["auth_token"], json!("super-secret-token"));

    // Replacing the secret explicitly writes the new secret.
    redacted["ui"]["auth_token"] = json!("new-token-2");
    let updated2 = save_config_json(&cfg_path, &redacted, None).unwrap();
    assert_eq!(updated2["ui"]["auth_token"], json!("new-token-2"));

    // Parsing rejects non-object roots and invalid TOML.
    assert!(parse_config_str(Some("toml"), "[ui\nbad").is_err());
    assert!(parse_config_str(Some("json"), "[1, 2]").is_err());
    assert!(render_config_toml(&json!(["not", "an", "object"])).is_err());
    let restored = restore_redacted_secrets(
        &json!({"a": "[REDACTED]", "b": 2}),
        &json!({"a": "keep-me", "b": 1}),
    );
    assert_eq!(restored, json!({"a": "keep-me", "b": 2}));

    // Unresolved [REDACTED] placeholders with no disk backing are rejected rather than written.
    let err = save_config_json(
        &cfg_path,
        &json!({ "ui": { "port": 7788 }, "fresh": { "api_key": "[REDACTED]" } }),
        None,
    )
    .unwrap_err();
    assert!(err.contains("fresh.api_key"));
    assert_eq!(
        find_unresolved_redacted(&json!({"x": {"secret": "[REDACTED]"}}), ""),
        Some("x.secret".to_string())
    );
}

#[test]
fn discovers_assets_across_dirs_files_and_manifests_with_root_confinement() {
    use impromptu_core::stack::{asset_allowed, canonical_root_check, discover_assets_from_paths};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let root_dir = cfg_dir.join("assets");
    let sub_dir = root_dir.join("nested");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    std::fs::write(root_dir.join("alpha.json"), "{}").unwrap();
    std::fs::write(sub_dir.join("beta.json"), "{}").unwrap();
    std::fs::write(outside.join("secret.json"), "{}").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.join("secret.json"), root_dir.join("escape.json"))
            .unwrap();
        std::os::unix::fs::symlink(&outside, root_dir.join("escape_dir")).unwrap();
    }

    let base_manifest = cfg_dir.join("base.json");
    let main_manifest = cfg_dir.join("main.json");
    std::fs::write(&base_manifest, r#"{"entries": ["assets"], "exclude": ["beta"]}"#).unwrap();
    std::fs::write(
        &main_manifest,
        r#"{"inherits": ["base.json", "main.json"], "tools": [{"path": "assets", "include_only": ["alpha"]}]}"#,
    )
    .unwrap();

    let is_json = |p: &Path| p.extension().is_some_and(|e| e == "json");
    let discovered = discover_assets_from_paths(
        &["main.json".to_string()],
        Some(&cfg_dir),
        &[],
        "tools",
        &canonical_root_check,
        &is_json,
    )
    .unwrap();

    let kept: Vec<String> = discovered
        .iter()
        .filter(|d| canonical_root_check(&d.path, &d.root).is_ok())
        .filter(|d| {
            let id = d.path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            asset_allowed(&d.include_only, &d.exclude, id, &d.path)
        })
        .map(|d| d.path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(kept, vec!["alpha.json", "alpha.json"]);

    // Single-file targets must anchor `root` to the file itself rather than widening to its parent dir.
    let single = discover_assets_from_paths(
        &["assets/alpha.json".to_string()],
        Some(&cfg_dir),
        &[],
        "tools",
        &canonical_root_check,
        &is_json,
    )
    .unwrap();
    assert_eq!(single.len(), 1);
    assert_eq!(single[0].root, single[0].path);
}

#[test]
fn colocated_pane_and_window_helpers_parse_dedup_and_enforce_jail() {
    use impromptu_core::stack::{canonical_root_check, dedup_pane_decls, default_pane_kind, discover_colocated_panes, discover_colocated_windows, parse_pane_decl_file};
    use impromptu_core::plugin::{WidgetDecl, WidgetMode};

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("bundle");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(root.join("panes/gamma")).unwrap();
    std::fs::create_dir_all(root.join("widgets")).unwrap();
    std::fs::create_dir_all(root.join("windows")).unwrap();
    std::fs::create_dir_all(root.join("layouts")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    std::fs::write(root.join("panes/alpha.js"), "// mod").unwrap();
    std::fs::write(root.join("panes/beta.html"), "<p>hi</p>").unwrap();
    std::fs::write(
        root.join("panes/gamma/pane.json"),
        r#"{"title":"Gamma","entry":"entry.js","subscribes":["tick"]}"#,
    )
    .unwrap();
    std::fs::write(root.join("panes/gamma/entry.js"), "// gamma").unwrap();
    std::fs::write(
        root.join("widgets/delta.toml"),
        "title = \"Delta\"\nmode = \"spec\"\n",
    )
    .unwrap();
    std::fs::write(
        root.join("panes/widget.json"),
        r#"{"title":"Flat Widget","mode":"spec"}"#,
    )
    .unwrap();
    std::fs::write(root.join("panes/bad_mode.json"), r#"{"mode":"bogus","entry":"alpha.js"}"#)
        .unwrap();

    let jail = |p: &Path, base: Option<&Path>| {
        let joined = match base {
            Some(b) if !p.is_absolute() => b.join(p),
            _ => p.to_path_buf(),
        };
        canonical_root_check(&joined, &root)
    };

    // Wrong mode fails serde deserialization cleanly rather than silently defaulting.
    assert!(parse_pane_decl_file(&root.join("panes/bad_mode.json"), |p, b| jail(p, b).map(Some))
        .is_err());
    std::fs::remove_file(root.join("panes/bad_mode.json")).unwrap();

    assert_eq!(default_pane_kind(&root.join("panes/gamma/pane.json")), "gamma");
    assert_eq!(default_pane_kind(&root.join("panes/widget.json")), "widget");
    assert_eq!(default_pane_kind(&root.join("widgets/delta.toml")), "delta");

    let panes = discover_colocated_panes(&root, jail).unwrap();
    let kinds: Vec<&str> = panes.iter().map(|(d, _)| d.kind.as_str()).collect();
    assert_eq!(kinds, vec!["alpha", "beta", "gamma", "widget", "delta"]);
    assert_eq!(panes[0].0.infer_mode(), WidgetMode::Module);
    assert_eq!(panes[1].0.infer_mode(), WidgetMode::Iframe);
    assert_eq!(panes[2].0.title, "Gamma");
    assert_eq!(panes[3].0.title, "Flat Widget");
    assert!(panes[4].0.has_target());
    assert_eq!(panes[4].0.infer_mode(), WidgetMode::Spec);

    // Explicit decl wins over raw entry pointing to the same file.
    let deduped = dedup_pane_decls(
        vec![(
            WidgetDecl {
                kind: "custom_alpha".into(),
                entry: Some(
                    canonical_root_check(&root.join("panes/alpha.js"), &root)
                        .unwrap()
                        .display()
                        .to_string(),
                ),
                ..WidgetDecl::default()
            },
            None,
        )],
        panes.clone(),
    );
    let dedup_kinds: Vec<&str> = deduped.iter().map(|d| d.kind.as_str()).collect();
    assert_eq!(dedup_kinds, vec!["custom_alpha", "beta", "gamma", "widget", "delta"]);

    // Escaping entry inside pane.json is rejected by caller jail closure.
    std::fs::write(outside.join("leak.js"), "// leak").unwrap();
    std::fs::write(
        root.join("panes/escape.json"),
        r#"{"kind":"esc","entry":"../../outside/leak.js"}"#,
    )
    .unwrap();
    assert!(discover_colocated_panes(&root, jail).is_err());

    // Windows precede legacy layouts with the same stem, and escaping symlinks are filtered out.
    std::fs::write(root.join("windows/main.tmux"), "new-session -n win\n").unwrap();
    std::fs::write(root.join("layouts/main.tmux"), "new-session -n leg\n").unwrap();
    std::fs::write(root.join("windows/panel.json"), r#"{"title":"P","panes":[]}"#).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("leak.js"), root.join("windows/esc.json")).unwrap();

    let wins = discover_colocated_windows(&root, jail);
    let rels: Vec<&str> = wins.iter().map(|(_, rel, _)| rel.as_str()).collect();
    assert_eq!(rels, vec!["windows/main.tmux", "windows/panel.json", "layouts/main.tmux"]);
}

#[test] // allow_core_test
fn write_file_atomic_and_materialize_default_plugins_config() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let old_state = std::env::var("XDG_STATE_HOME").ok();
    std::env::set_var("XDG_STATE_HOME", tmp.path());

    let p = tmp.path().join("nested").join("atomic.txt");
    impromptu_core::config::write_file_atomic(&p, b"first").unwrap();
    impromptu_core::config::write_file_atomic(&p, b"second").unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "second");
    let leftovers: Vec<_> = std::fs::read_dir(p.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

    let ws_root = tmp.path().join("ws");
    std::fs::create_dir_all(ws_root.join("plugins/alpha")).unwrap();
    std::fs::write(ws_root.join("plugins/alpha/plugin.toml"), "name = \"alpha\"\n").unwrap();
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
    assert!(rendered.contains("plugins/alpha/plugin.toml"));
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
        let parsed = impromptu_core::config::load_config_json(&legacy_path).unwrap();
        let err = impromptu_core::config::reject_legacy_plugin_config_keys(
            parsed.as_object().unwrap(),
            Some(&legacy_path),
        )
        .expect_err(&format!("expected legacy {label} to fail closed"));
        assert!(err.contains("no longer supported"), "{label}: {err}");
    }
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("impromptu/plugins/beta/plugin.toml")).unwrap(),
        "name = \"beta\"\nversion = \"0.1.0\"\n"
    );

    if let Some(v) = old_state {
        std::env::set_var("XDG_STATE_HOME", v);
    } else {
        std::env::remove_var("XDG_STATE_HOME");
    }
}

#[test] // allow_core_test
fn is_store_backend_plugin_matches_canonical_suffixes() {
    assert!(impromptu_core::plugin::is_store_backend_plugin("store"));
    assert!(impromptu_core::plugin::is_store_backend_plugin("remote_store"));
    assert!(impromptu_core::plugin::is_store_backend_plugin("remote-store"));
    assert!(!impromptu_core::plugin::is_store_backend_plugin("skills"));
}

#[test] // allow_core_test
fn config_watch_reloads_debounces_and_retains_last_known_good() {
    use impromptu_core::watch::{combine_stat_keys, ConfigWatch, WatchEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("watch.toml");
    std::fs::write(&cfg_path, "v1").unwrap();

    let loads = Arc::new(AtomicUsize::new(0));
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let loads_c = Arc::clone(&loads);
    let events_c = Arc::clone(&events);

    let watch = ConfigWatch::from_file(cfg_path.clone(), String::from("init"), move |p| {
        loads_c.fetch_add(1, Ordering::SeqCst);
        let raw = std::fs::read_to_string(p).map_err(|e| e.to_string())?;
        if raw.contains("BROKEN") {
            return Err("invalid syntax".into());
        }
        Ok(raw.trim().to_string())
    })
    .with_debounce(Duration::from_secs(60))
    .with_on_event(move |ev| {
        let tag = match ev {
            WatchEvent::Reloaded(v) => format!("reloaded:{v}"),
            WatchEvent::Error(e) => format!("error:{e}"),
            WatchEvent::Missing => "missing".into(),
        };
        events_c.lock().unwrap().push(tag);
    });

    // 1. Initial get() loads once (no Reloaded event on initial hydration).
    assert_eq!(*watch.get(), "v1");
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    assert!(events.lock().unwrap().is_empty());

    // 2. Debounce fast-path: editing the file within the 60s window does 0 syscalls / 0 loads.
    std::fs::write(&cfg_path, "v2-updated").unwrap();
    assert_eq!(*watch.get(), "v1");
    assert_eq!(loads.load(Ordering::SeqCst), 1);

    // 3. Explicit refresh_now() bypasses debounce and reloads immediately.
    assert_eq!(*watch.refresh_now(), "v2-updated");
    assert_eq!(loads.load(Ordering::SeqCst), 2);
    assert_eq!(*events.lock().unwrap(), vec!["reloaded:v2-updated"]);

    // 4. Calling refresh_now() again with unchanged metadata does 0 extra loads.
    assert_eq!(*watch.refresh_now(), "v2-updated");
    assert_eq!(loads.load(Ordering::SeqCst), 2);

    // 5. Parse error retains last known-good snapshot and emits Error at most once per stat key.
    std::fs::write(&cfg_path, "BROKEN payload").unwrap();
    assert_eq!(*watch.refresh_now(), "v2-updated");
    assert_eq!(*watch.refresh_now(), "v2-updated");
    assert_eq!(loads.load(Ordering::SeqCst), 3);
    assert_eq!(
        *events.lock().unwrap(),
        vec!["reloaded:v2-updated", "error:invalid syntax"]
    );

    // 6. Missing file retains last known-good snapshot and emits Missing once; recovery reloads.
    std::fs::remove_file(&cfg_path).unwrap();
    assert_eq!(*watch.refresh_now(), "v2-updated");
    assert_eq!(*watch.refresh_now(), "v2-updated");
    assert_eq!(
        *events.lock().unwrap(),
        vec!["reloaded:v2-updated", "error:invalid syntax", "missing"]
    );

    // 7. Recreating file with atomic rename (even same length!) changes inode and reloads.
    let staged = tmp.path().join("watch.staged");
    std::fs::write(&staged, "v3-healed!").unwrap();
    std::fs::rename(&staged, &cfg_path).unwrap();
    assert_eq!(*watch.refresh_now(), "v3-healed!");
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            "reloaded:v2-updated",
            "error:invalid syntax",
            "missing",
            "reloaded:v3-healed!",
        ]
    );

    // 8. Static watch never touches disk, and combine_stat_keys merges multiple paths cleanly.
    let static_w = ConfigWatch::static_value(42u32);
    assert_eq!(*static_w.get(), 42);
    assert_eq!(*static_w.refresh_now(), 42);

    let extra = tmp.path().join("overlay.toml");
    let k_single = combine_stat_keys(&[cfg_path.clone(), extra.clone()]).unwrap();
    std::fs::write(&extra, "overlay = true\n").unwrap();
    let k_both = combine_stat_keys(&[cfg_path, extra]).unwrap();
    assert_ne!(k_single, k_both);
}

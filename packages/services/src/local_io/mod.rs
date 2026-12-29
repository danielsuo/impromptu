//! Crate-private filesystem, config, stat-watch, stack, plugin-discovery, and
//! process-group I/O helpers backing `impromptu_services` atop pure
//! `impromptu_core::pkg::runtime` and `impromptu_core::tool` contracts.

pub(crate) mod child;
pub(crate) mod config;
pub(crate) mod plugin_fs;
pub(crate) mod spill;
pub(crate) mod stack;
pub(crate) mod watch;

#[cfg(test)]
mod tests {
    use super::child::{
        is_forbidden_secret_env_name, is_valid_secret_env_name, run_command_pgid,
        scrub_std_child_env, CommandRunOutcome,
    };
    use super::config::{
        default_config_path, fold_lex_path, load_config_json, resolve_config_path, resolve_path,
        resolve_path_with_roots, save_config_json, state_dir, try_load_config,
        try_load_config_section, write_file_atomic, write_file_atomic_mode,
    };
    use super::plugin_fs::{
        is_store_backend_plugin, load_spec_from_path_with_overlay, merge_dynamic_config_schema,
    };
    use super::stack::{
        canonical_root_check, dedup_pane_decls, default_pane_kind, discover_colocated_panes,
        discover_colocated_windows, merge_config_leaf_keys, parse_pane_decl_file,
    };
    use super::watch::{combine_stat_keys, ConfigWatch, WatchEvent};
    use impromptu_core::plugin::{
        plugin_spec_from_manifest_toml, PluginPolicyConfig, WidgetDecl, WidgetMode,
    };
    use impromptu_core::redact::redact_json;
    use serde::Deserialize;
    use serde_json::json;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio_util::sync::CancellationToken;

    static LOCAL_IO_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[derive(Debug, Default, PartialEq, Eq, Deserialize)]
    #[serde(default)]
    struct Sample {
        name: String,
        retries: u32,
    }

    #[test]
    fn services_local_io_config_paths_load_save_and_atomic_modes() {
        let _g = LOCAL_IO_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
                let old = std::env::var(k).ok();
                std::env::set_var(k, v);
                (k, old)
            })
            .collect();

        assert_eq!((resolve_path(""), resolve_path("  \n")), (None, None));
        assert_eq!(
            resolve_path(" ~/s/$IMP_TEST_V/S.md "),
            Some(PathBuf::from("/tmp/h/s/n/d/S.md"))
        );
        assert_eq!(resolve_path("//c/x.toml"), Some(PathBuf::from("/tmp/r/c/x.toml")));
        let roots = &[("//custom/", Path::new("/opt/c"))];
        assert_eq!(resolve_path_with_roots("//custom/a", roots), Some(PathBuf::from("/opt/c/a")));
        assert_eq!(
            resolve_path_with_roots("//other/b", roots),
            Some(PathBuf::from("/tmp/r/other/b"))
        );

        let w = |f: &str, b: &str| {
            let p = tmp.path().join(f);
            std::fs::write(&p, b).unwrap();
            p
        };
        let s = |n: &str, r| Sample { name: n.into(), retries: r };
        assert_eq!(
            try_load_config_section::<Sample>(&tmp.path().join("missing.toml"), "sample").unwrap(),
            Sample::default()
        );
        for (f, body, exp) in [
            ("c.toml", "[sample]\nname = \"a\"\nretries = 3\n", Ok(s("a", 3))),
            ("o.toml", "[other]\nname = \"x\"\n", Ok(Sample::default())),
            (
                "c.JSONC",
                "{ // case-insensitive ext\n \"sample\": { \"name\": \"b\", \"retries\": 7, }, }",
                Ok(s("b", 7)),
            ),
            ("c.json", r#"{"sample":{"name":"g"}}"#, Ok(s("g", 0))),
            ("arr.json", "[1, 2, 3]", Err("config root")),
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
            try_load_config::<Sample>(&w("w.jsonc", "{//c\n\"name\":\"j\",\"retries\":2}"))
                .unwrap(),
            s("j", 2)
        );
        assert!(try_load_config::<Sample>(&tmp.path().join("no.toml"))
            .unwrap_err()
            .contains("failed to read"));
        let def = default_config_path();
        std::fs::create_dir_all(def.parent().unwrap()).unwrap();
        std::fs::write(&def, "name = \"d\"\n").unwrap();
        assert_eq!(resolve_config_path(None), Some(def));

        for (k, old) in saved {
            match old {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }

        // Load/save round-trip strips nulls, restores [REDACTED], rejects unresolved & bad [packages].
        let cfg_path = tmp.path().join("nested/config.toml");
        assert_eq!(load_config_json(&cfg_path).unwrap(), json!({}));
        let saved_cfg = save_config_json(
            &cfg_path,
            &json!({ "ui": { "port": 7700, "auth_token": "super-secret-token", "unused": null } }),
            None,
        )
        .unwrap();
        assert!(saved_cfg["ui"].get("unused").is_none());
        let mut red = redact_json(&load_config_json(&cfg_path).unwrap());
        assert_eq!(red["ui"]["auth_token"], json!("[REDACTED]"));
        red["ui"]["port"] = json!(7788);
        let updated = save_config_json(&cfg_path, &red, None).unwrap();
        assert_eq!(updated["ui"]["port"], json!(7788));
        assert_eq!(updated["ui"]["auth_token"], json!("super-secret-token"));
        assert!(save_config_json(
            &cfg_path,
            &json!({ "ui": { "port": 7788 }, "fresh": { "api_key": "[REDACTED]" } }),
            None,
        )
        .unwrap_err()
        .contains("fresh.api_key"));

        // Atomic write leaves 0 temp files, defaults to 0600, preserves existing mode, and forces 0600.
        let p = tmp.path().join("atomic/out.txt");
        write_file_atomic(&p, b"first").unwrap();
        write_file_atomic(&p, b"second").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "second");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
            write_file_atomic(&p, b"keep-640").unwrap();
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o640);
            write_file_atomic_mode(&p, b"force-600", true).unwrap();
            assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let leftovers: Vec<_> = std::fs::read_dir(p.parent().unwrap())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn services_local_io_colocated_assets_jail_and_leaf_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("bundle");
        let outside = tmp.path().join("outside");
        for sub in ["panes/gamma", "widgets", "windows", "layouts"] {
            std::fs::create_dir_all(root.join(sub)).unwrap();
        }
        std::fs::create_dir_all(&outside).unwrap();

        std::fs::write(root.join("panes/alpha.js"), "// mod").unwrap();
        std::fs::write(root.join("panes/beta.html"), "<p>hi</p>").unwrap();
        std::fs::write(
            root.join("panes/gamma/pane.json"),
            r#"{"title":"Gamma","entry":"entry.js","subscribes":["tick"]}"#,
        )
        .unwrap();
        std::fs::write(root.join("panes/gamma/entry.js"), "// gamma").unwrap();
        std::fs::write(root.join("widgets/delta.toml"), "title = \"Delta\"\nmode = \"spec\"\n")
            .unwrap();
        std::fs::write(
            root.join("panes/widget.json"),
            r#"{"title":"Flat Widget","mode":"spec"}"#,
        )
        .unwrap();
        std::fs::write(root.join("panes/bad_mode.json"), r#"{"mode":"bogus","entry":"alpha.js"}"#)
            .unwrap();

        assert!(
            parse_pane_decl_file(&root.join("panes/bad_mode.json"), |p, b| {
                fold_lex_path(p, b).map(Some)
            })
            .is_err()
        );
        std::fs::remove_file(root.join("panes/bad_mode.json")).unwrap();

        assert_eq!(default_pane_kind(&root.join("panes/gamma/pane.json")), "gamma");
        assert_eq!(default_pane_kind(&root.join("panes/widget.json")), "widget");
        assert_eq!(default_pane_kind(&root.join("widgets/delta.toml")), "delta");

        let panes = discover_colocated_panes(&root, fold_lex_path).unwrap();
        let kinds: Vec<&str> = panes.iter().map(|(d, _)| d.kind.as_str()).collect();
        assert_eq!(kinds, vec!["alpha", "beta", "gamma", "widget", "delta"]);
        assert_eq!(panes[0].0.infer_mode(), WidgetMode::Module);
        assert_eq!(panes[1].0.infer_mode(), WidgetMode::Iframe);
        assert_eq!(panes[4].0.infer_mode(), WidgetMode::Spec);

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
            panes,
        );
        let dedup_kinds: Vec<&str> = deduped.iter().map(|d| d.kind.as_str()).collect();
        assert_eq!(dedup_kinds, vec!["custom_alpha", "beta", "gamma", "widget", "delta"]);

        std::fs::write(outside.join("leak.js"), "// leak").unwrap();
        std::fs::write(
            root.join("panes/escape.json"),
            r#"{"kind":"esc","entry":"../../outside/leak.js"}"#,
        )
        .unwrap();
        assert!(discover_colocated_panes(&root, fold_lex_path).is_err());
        assert!(fold_lex_path(Path::new("../outside/leak.js"), Some(&root)).is_err());

        std::fs::write(root.join("windows/main.tmux"), "new-session -n win\n").unwrap();
        std::fs::write(root.join("layouts/main.tmux"), "new-session -n leg\n").unwrap();
        std::fs::write(root.join("windows/panel.json"), r#"{"title":"P","panes":[]}"#).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("leak.js"), root.join("windows/esc.json")).unwrap();
        let wins = discover_colocated_windows(&root, fold_lex_path);
        let rels: Vec<&str> = wins.iter().map(|(_, rel, _)| rel.as_str()).collect();
        assert_eq!(rels, vec!["windows/main.tmux", "windows/panel.json", "layouts/main.tmux"]);

        let mut base = json!({"a": {"x": 1, "arr": [1, 2]}, "keep": true});
        merge_config_leaf_keys(&mut base, &json!({"a": {"y": 2, "arr": [9]}}));
        assert_eq!(base, json!({"a": {"x": 1, "y": 2, "arr": [9]}, "keep": true}));
    }

    #[test]
    fn services_local_io_config_watch_and_schema_merge() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg_path = tmp.path().join("watch.toml");
        std::fs::write(&cfg_path, "v1").unwrap();

        let loads = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let (loads_c, events_c) = (Arc::clone(&loads), Arc::clone(&events));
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

        assert_eq!(*watch.get(), "v1");
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        std::fs::write(&cfg_path, "v2-updated").unwrap();
        assert_eq!(*watch.get(), "v1");
        assert_eq!(*watch.refresh_now(), "v2-updated");
        assert_eq!(*watch.refresh_now(), "v2-updated");
        assert_eq!(loads.load(Ordering::SeqCst), 2);
        std::fs::write(&cfg_path, "BROKEN payload").unwrap();
        assert_eq!(*watch.refresh_now(), "v2-updated");
        assert_eq!(*watch.refresh_now(), "v2-updated");
        std::fs::remove_file(&cfg_path).unwrap();
        assert_eq!(*watch.refresh_now(), "v2-updated");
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
        assert_eq!(*ConfigWatch::static_value(42u32).get(), 42);
        let extra = tmp.path().join("overlay.toml");
        let k1 = combine_stat_keys(&[cfg_path.clone(), extra.clone()]).unwrap();
        std::fs::write(&extra, "overlay = true\n").unwrap();
        assert_ne!(k1, combine_stat_keys(&[cfg_path, extra]).unwrap());

        assert!(is_store_backend_plugin("store"));
        assert!(is_store_backend_plugin("remote_store"));
        assert!(is_store_backend_plugin("remote-store"));
        assert!(!is_store_backend_plugin("skills"));

        let open = PluginPolicyConfig { grant_manifest: true, ..Default::default() };
        let mut mcp = plugin_spec_from_manifest_toml(
            "mcp",
            "name = \"mcp\"\n[config_schema]\ntype = \"object\"\n[config_schema.properties]\nconnect_timeout_ms = { type = \"integer\", default = 5000 }\n",
            PathBuf::new(),
            &open,
        )
        .unwrap();
        merge_dynamic_config_schema(
            &mut mcp,
            &json!({"type": "object", "properties": {"connect_timeout_ms": {"type": "integer", "default": 99}, "dynamic_extra": {"type": "boolean"}}}),
        );
        let props = mcp.config_schema.unwrap()["properties"].as_object().unwrap().clone();
        assert_eq!(props["connect_timeout_ms"]["default"], json!(5000));
        assert!(props.contains_key("dynamic_extra"));

        let mut grouped = plugin_spec_from_manifest_toml(
            "shell",
            "name = \"shell\"\n[[groups]]\nname = \"safe_shell\"\n[groups.config_schema]\ntype = \"object\"\n",
            PathBuf::new(),
            &open,
        )
        .unwrap();
        merge_dynamic_config_schema(
            &mut grouped,
            &json!({"section": "shell", "fields": [{"key": "timeout_secs"}]}),
        );
        assert!(grouped.config_schema.is_none());
    }

    #[tokio::test]
    async fn services_local_io_env_scrub_secret_guards_and_pgid_reap() {
        assert!(is_valid_secret_env_name("OPENAI_API_KEY"));
        assert!(!is_valid_secret_env_name("1BAD"));
        assert!(!is_valid_secret_env_name("lower_case"));
        for bad in [
            "PATH",
            "LD_PRELOAD",
            "DYLD_INSERT_LIBRARIES",
            "BASH_FUNC_x",
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
            "IMP_DIE_WITH_PARENT",
            "IMP_AGENT_ID",
            &format!("IMP_{}", "PLUGIN_NAME"),
            &format!("IMP_{}", "PLUGIN_ROOT"),
            &format!("IMP_{}", "SECRET_FOO"),
            &format!("IMP_{}", "VAULT_KEY"),
        ] {
            assert!(is_forbidden_secret_env_name(bad), "expected forbidden: {bad}");
        }
        assert!(!is_forbidden_secret_env_name("OPENAI_API_KEY"));

        {
            let _g = LOCAL_IO_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            std::env::set_var("IMP_STORE_ADMIN_TOKEN", "never-leak");
            std::env::set_var("TEST_SVC_CUSTOM_TOKEN", "pass-me");
            std::env::set_var("TEST_SVC_OTHER_SECRET", "scrub-me");
            let mut cmd = Command::new("/bin/sh");
            cmd.args([
                "-c",
                "printf '%s|%s|%s' \"${IMP_STORE_ADMIN_TOKEN-}\" \"${TEST_SVC_CUSTOM_TOKEN-}\" \"${TEST_SVC_OTHER_SECRET-}\"",
            ]);
            scrub_std_child_env(&mut cmd, &["IMP_STORE_*".into(), "TEST_SVC_CUSTOM_*".into()]);
            let out = cmd.output().unwrap();
            std::env::remove_var("IMP_STORE_ADMIN_TOKEN");
            std::env::remove_var("TEST_SVC_CUSTOM_TOKEN");
            std::env::remove_var("TEST_SVC_OTHER_SECRET");
            assert_eq!(String::from_utf8_lossy(&out.stdout), "|pass-me|");
        }

        let mut timed = Command::new("/bin/sh");
        timed.args(["-c", "sleep 30"]);
        assert!(matches!(
            run_command_pgid(timed, None, Duration::from_millis(40), None).await.unwrap(),
            CommandRunOutcome::TimedOut
        ));

        let tok = CancellationToken::new();
        tok.cancel();
        let mut canc = Command::new("/bin/sh");
        canc.args(["-c", "sleep 30"]);
        assert!(matches!(
            run_command_pgid(canc, None, Duration::from_secs(5), Some(&tok)).await.unwrap(),
            CommandRunOutcome::Cancelled
        ));

        let mut echo = Command::new("/bin/sh");
        echo.args(["-c", "cat"]);
        match run_command_pgid(echo, Some(b"hello"), Duration::from_secs(5), None).await.unwrap() {
            CommandRunOutcome::Exited { code, stdout, .. } => {
                assert_eq!(code, 0);
                assert_eq!(stdout, b"hello");
            }
            _ => panic!("expected clean exit"),
        }
    }

    #[test]
    fn services_local_io_plugin_fs_symlink_jail_and_overlay() {
        let tmp = tempfile::tempdir().unwrap();
        let plug = tmp.path().join("alpha");
        std::fs::create_dir_all(&plug).unwrap();

        #[cfg(unix)]
        {
            let outside = tempfile::tempdir().unwrap();
            std::fs::write(outside.path().join("SKILL.md"), "secret").unwrap();
            std::os::unix::fs::symlink(outside.path(), plug.join("escape_link")).unwrap();

            for manifest in [
                "name = \"alpha\"\nskills = [\"escape_link/SKILL.md\"]\n",
                "name = \"alpha\"\n[[skills]]\nname = \"s\"\npath = \"escape_link/SKILL.md\"\n",
                "name = \"alpha\"\ncwd = \"escape_link\"\n",
            ] {
                std::fs::write(plug.join("plugin.toml"), manifest).unwrap();
                assert!(
                    load_spec_from_path_with_overlay(&plug, None, None, true).is_err(),
                    "expected symlink escape rejection for:\n{manifest}"
                );
            }
        }

        std::fs::write(
            plug.join("plugin.toml"),
            "name = \"alpha\"\n[[groups]]\nname = \"g1\"\n",
        )
        .unwrap();
        let base_cfg = tmp.path().join("base.toml");
        let overlay_cfg = tmp.path().join("overlay.toml");
        std::fs::write(
            &base_cfg,
            "[plugins.alpha]\nenabled = true\nenv = { A = \"1\", B = \"2\" }\n",
        )
        .unwrap();
        std::fs::write(&overlay_cfg, "[plugins.alpha]\nenv = { B = \"9\" }\n").unwrap();
        let ov_spec =
            load_spec_from_path_with_overlay(&plug, Some(&base_cfg), Some(&overlay_cfg), true)
                .unwrap();
        assert_eq!(ov_spec.env.get("A").map(String::as_str), Some("1"));
        assert_eq!(ov_spec.env.get("B").map(String::as_str), Some("9"));
        std::fs::write(&base_cfg, "[plugins.oop.alpha]\nenabled = true\n").unwrap();
        assert!(load_spec_from_path_with_overlay(&plug, Some(&base_cfg), None, true).is_err());
        std::fs::write(&base_cfg, "[store.plugins]\npaths = []\n").unwrap();
        assert!(load_spec_from_path_with_overlay(&plug, Some(&base_cfg), None, true).is_err());
        assert!(!is_store_backend_plugin("store-http"));
        assert!(!is_store_backend_plugin("restore"));
    }
}

//! Behavioral & integration tests for Packages W4.1a-1:
//! pure `impromptu_core::pkg::runtime` contracts and host `impromptu::runtime`
//! (`FsConfigProvider`, `HostExecPlugins`, `MarkdownProtocol`, `InboxBinder`).

use impromptu::runtime::{
    combine_stat_keys, file_stat_key, filter_mounted_with_config, fold_lex_path,
    format_channel_topic, format_events_sse_path, is_bundle_default_config_path,
    is_child_agent_process, is_sensitive_env_var, load_config_json, merge_config_overlay,
    normalize_physical_path,
    plugin_fs, resolve_path, resolve_path_with_roots, resolve_symlink_target, run_command_pgid,
    save_config_json, should_scrub_env_var, sibling_db_path_for_store, stack,
    store_event_to_protocol_event, traces_db_path_for_store, try_load_config,
    try_load_config_section, write_file_atomic, write_file_atomic_mode, BindOptions,
    CommandRunOutcome, ConfigWatch, FsConfigProvider, HostChildSpawner, HostExecPlugins,
    InboxBinder, MarkdownProtocol, SubscriptionTopic, WatchEvent, MAX_DIRECT_INBOX_FANOUT,
    MAX_TOPIC_LEN, PROTOCOL_SNAPSHOT_ID_PREFIX,
};
use impromptu_core::agent::{InboxDisposition, InboxError, InboxItem, InboxItemKind, InboxQueue};
use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::{
    config_path, fold_lexical_path, is_loopback_addr, is_loopback_host,
    manifest_declares_store_scope, match_role_entry, parse_config_str, parse_toml_str,
    resolve_role_and_swarm_models, timeout_secs, trace_id, ConfigFormat, ConfigProvider,
    ConfigProviderExt, ConfigSnapshot, ExecPlugins, ExecPluginsConfig, MountedSlotSpec,
    RuntimeConfigProvider, RuntimeExecPlugins, RuntimePaths, SlotLifecycleState, SpawnLineage,
    DEFAULT_TIMEOUT_SECS, TRUSTED_CONFIG_PATH, TRUSTED_TIMEOUT_SECS, TRUSTED_TRACE_ID,
};
use impromptu_core::pkg::{
    parse_package_manifest_str, sha256_hex_bytes, PkgErrorCode, SlotKind, TrustRing,
    MAX_PROTOCOL_INSTRUCTIONS_BYTES,
};
use impromptu_core::plugin::inproc::{register_builtin_plugin, BuiltinEntry};
use impromptu_core::plugin::lifecycle::{
    ConfigReloadParams, ConfigReloadResult, GroupConfigEntry,
};
use impromptu_core::plugin::manifest::PluginGroupDecl;
use impromptu_core::plugin::{DefaultRuntimeBridge, PluginBuilder, PluginSpec};
use impromptu_core::protocol::{Action, Binding, Event, Protocol, MAX_PROTOCOL_TARGET_BYTES};
use impromptu_core::state::wire::{CommitOp, StoreEvent};
use impromptu_core::tool::{
    require_child_spawner, ChildErrorKind, ChildExit, ChildSpawner, ChildSpec, ChildStdio,
    DoorClass, ToolSpec,
};
use impromptu_core::types::AgentId;
use impromptu_core::{CancellationToken, Context, RefFut};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use tempfile::TempDir;

fn find_file_under(dir: &Path, suffix: &Path, depth: usize) -> Option<PathBuf> {
    let candidate = dir.join(suffix);
    if candidate.is_file() {
        return Some(candidate);
    }
    if depth == 0 {
        return None;
    }
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(found) = find_file_under(&p, suffix, depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

fn locate_core_runtime_rs() -> PathBuf {
    let rel = Path::new("core/src/pkg/runtime.rs");
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        if let Some(parent) = Path::new(manifest).parent() {
            let p = parent.join(rel);
            if p.is_file() {
                return p;
            }
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_file_under(Path::new(&srcdir), rel, 8) {
            return found;
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_file_under(&cwd, rel, 6) {
            return found;
        }
    }
    panic!("could not locate core/src/pkg/runtime.rs");
}

fn paths_in(tmp: &TempDir, file_name: &str) -> RuntimePaths {
    let mut paths = RuntimePaths::from_config_and_state(
        tmp.path().join("cfg").join(file_name),
        tmp.path().join("state"),
    );
    paths.repo_root = Some(tmp.path().join("repo"));
    paths
}

fn accept_all_config_provider_aliases(
    a: &dyn impromptu_core::pkg::ConfigProvider,
    b: &dyn impromptu_core::pkg::hooks::ConfigProvider,
    c: &dyn impromptu_core::pkg::runtime::ConfigProvider,
) {
    assert_eq!(a.provider_for("store"), b.provider_for("store"));
    assert_eq!(b.provider_for("store"), c.provider_for("store"));
}

fn accept_all_exec_plugins_aliases(
    a: &dyn impromptu_core::pkg::ExecPlugins,
    b: &dyn impromptu_core::pkg::hooks::ExecPlugins,
    c: &dyn impromptu_core::pkg::runtime::ExecPlugins,
) {
    assert_eq!(a.specs().len(), b.specs().len());
    assert_eq!(b.specs().len(), c.specs().len());
}

#[test] // allow_core_test
fn core_pkg_runtime_strict_zero_io_and_pure_helpers() {
    let src = fs::read_to_string(locate_core_runtime_rs()).unwrap();
    for forbidden in [
        "std::fs",
        "std::net",
        "std::process",
        "std::env",
        "tokio::fs",
        "tokio::net",
        "tokio::process",
        "tokio::io",
        "crate::config",
        "crate::child",
        "crate::watch",
        "crate::stack",
        "crate::state",
        "crate::protocol",
        "crate::plugin::discovery",
        "crate::plugin::exec",
        "crate::plugin::peer",
        "crate::plugin::prepare",
        "crate::plugin::reload",
        "crate::plugin::supervisor",
        "async_trait",
        "unsafe ",
        "ac_proto:",
        "#[allow(",
    ] {
        assert!(
            !src.contains(forbidden),
            "core/src/pkg/runtime.rs must not contain '{forbidden}'"
        );
    }

    assert_eq!(ConfigFormat::parse_label(None).unwrap(), ConfigFormat::Toml);
    assert_eq!(ConfigFormat::parse_label(Some("JSONC")).unwrap(), ConfigFormat::Jsonc);
    assert!(ConfigFormat::parse_label(Some("yaml")).is_err());
    assert!(parse_config_str(Some("yaml"), "a: 1").is_err());
    assert_eq!(parse_toml_str::<Value>("x = 7").unwrap(), json!({"x": 7}));

    let mut trusted = BTreeMap::new();
    assert_eq!(timeout_secs(&trusted), DEFAULT_TIMEOUT_SECS);
    assert!(!SpawnLineage::default().is_child(&trusted));
    assert!(SpawnLineage {
        parent_agent_id: Some("lead".into()),
        spawn_depth: 0,
    }
    .is_child(&trusted));
    assert!(SpawnLineage {
        parent_agent_id: None,
        spawn_depth: 1,
    }
    .is_child(&trusted));
    trusted.insert(TRUSTED_CONFIG_PATH.into(), json!("/tmp/cfg.toml"));
    trusted.insert(TRUSTED_TIMEOUT_SECS.into(), json!(45));
    trusted.insert(TRUSTED_TRACE_ID.into(), json!("tr-1"));
    trusted.insert("spawn_id".into(), json!("sp-1"));
    assert_eq!(config_path(&trusted), Some(PathBuf::from("/tmp/cfg.toml")));
    assert_eq!(timeout_secs(&trusted), 45);
    assert_eq!(trace_id(&trusted), Some("tr-1"));
    assert!(SpawnLineage::default().is_child(&trusted));

    let mut roles = BTreeMap::new();
    roles.insert("Worker".to_string(), 1);
    roles.insert("worker".to_string(), 2);
    assert_eq!(match_role_entry(&roles, Some("worker")), Some(&2));
    assert_eq!(match_role_entry(&roles, Some("WORKER")), Some(&1));

    let models_root = json!({
        "swarm": {"model": " m-swarm "},
        "roles": {"Lead": {"model": "m-lead"}}
    });
    assert_eq!(
        resolve_role_and_swarm_models(&models_root, Path::new("c.toml"), Some("lead")).unwrap(),
        (Some("m-lead".into()), Some("m-swarm".into()))
    );
    assert!(resolve_role_and_swarm_models(
        &json!({"swarm": {"model": "  "}}),
        Path::new("c.toml"),
        None
    )
    .is_err());

    assert!(manifest_declares_store_scope("scope = \"store\"\n"));
    assert!(manifest_declares_store_scope("[[groups]]\nname = \"g\"\nscope = \"STORE\"\n"));
    assert!(!manifest_declares_store_scope("scope = \"agent\"\n"));
    assert_eq!(fold_lexical_path(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
    assert!(is_loopback_host("127.0.0.1"));
    assert!(is_loopback_host("[::1]"));
    assert!(is_loopback_addr("localhost:8080"));
    assert!(!is_loopback_addr("10.0.0.1:8080"));

    let tmp = TempDir::new().unwrap();
    let snap = ConfigSnapshot::empty(paths_in(&tmp, "config.toml"));
    let prov: &dyn ConfigProvider = &snap;
    accept_all_config_provider_aliases(prov, prov, prov);

    let host = HostExecPlugins::from_specs(
        Vec::new(),
        TrustRing::Ring2,
        ExecPluginsConfig::default(),
        Arc::new(DefaultRuntimeBridge),
    )
    .unwrap();
    let ep: &dyn ExecPlugins = &host;
    accept_all_exec_plugins_aliases(ep, ep, ep);
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
struct DemoSection {
    retries: u32,
}

#[test]
fn fs_config_provider_toml_jsonc_missing_and_fail_closed() {
    let tmp = TempDir::new().unwrap();
    let paths = paths_in(&tmp, "config.toml");
    let cfg_path = paths.config_path.clone().unwrap();

    // Missing config file yields exists=false empty snapshot.
    let missing = FsConfigProvider::load_with_paths(paths.clone()).unwrap();
    assert!(!missing.snapshot().exists());
    assert_eq!(missing.provider_for("store"), None);
    assert_eq!(
        missing.config_section::<DemoSection>("demo").unwrap(),
        DemoSection::default()
    );
    assert_eq!(
        missing.resolve_path("//pkg/a"),
        Some(tmp.path().join("repo/pkg/a"))
    );

    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        r#"
[demo]
retries = 3

[packages.providers]
store = "store"
protocol = "swarm"
agent_runtime = "agent"

[packages.race]
enabled = true

[packages.race.slots]
ui = false
protocol = true
"tool/bench" = true

[packages.offpkg]
enabled = false

[packages.offpkg.slots]
"tool/x" = true
"#,
    )
    .unwrap();

    let mut provider = FsConfigProvider::load_with_paths(paths.clone()).unwrap();
    assert!(provider.snapshot().exists());
    assert_eq!(provider.snapshot().format(), ConfigFormat::Toml);
    assert_eq!(provider.provider_for("store"), Some("store"));
    assert_eq!(provider.provider_for("protocol"), Some("swarm"));
    assert_eq!(provider.package_enabled("race"), Some(true));
    assert_eq!(provider.package_enabled("providers"), None);
    assert_eq!(provider.slot_enabled("providers", "store"), None);
    assert_eq!(provider.slot_enabled("race", "ui"), Some(false));
    assert_eq!(provider.slot_enabled("race", "tool/bench"), Some(true));
    assert_eq!(provider.slot_enabled("race", "race/tool/bench"), Some(true));
    assert_eq!(provider.slot_enabled("race", "offpkg/tool/bench"), None);
    assert!(!provider.effective_slot_enabled("offpkg", "tool/x", true, true));
    assert!(provider.effective_slot_enabled("race", "tool/bench", true, false));
    assert_eq!(
        provider.config_section::<DemoSection>("demo").unwrap(),
        DemoSection { retries: 3 }
    );
    assert!(provider.config_section::<DemoSection>("packages.race").is_err());

    // Corrupting disk fails reload() and preserves the prior valid snapshot intact.
    fs::write(&cfg_path, "[broken = ").unwrap();
    assert!(provider.reload().is_err());
    assert_eq!(provider.provider_for("store"), Some("store"));
    assert_eq!(provider.config_value("demo.retries"), Some(json!(3)));

    // JSONC with comments and trailing comma loads cleanly.
    let jsonc_paths = paths_in(&tmp, "config.jsonc");
    let jsonc_path = jsonc_paths.config_path.clone().unwrap();
    fs::write(
        &jsonc_path,
        "{\n  // comment\n  \"packages\": { \"providers\": { \"store\": \"postgres-store\" }, },\n}\n",
    )
    .unwrap();
    let jsonc = FsConfigProvider::load_with_paths(jsonc_paths.clone()).unwrap();
    assert_eq!(jsonc.snapshot().format(), ConfigFormat::Jsonc);
    assert_eq!(jsonc.provider_for("store"), Some("postgres-store"));

    // Fail-closed malformed documents.
    for bad in [
        "[]",
        r#"{"packages": 123}"#,
        r#"{"packages": {"providers": {"store": "   "}}}"#,
        r#"{"packages": {"providers": {"prototype": "store"}}}"#,
        r#"{"packages": {"__proto__": {"enabled": true}}}"#,
        r#"{"packages": {"race": {"enabled": "true"}}}"#,
        r#"{"packages": {"race": {"extra_field": true}}}"#,
        r#"{"packages": {"race": {"slots": {"ui": 1}}}}"#,
        r#"{"packages": {"race": {"slots": {"tool/constructor": true}}}}"#,
        r#"{"packages": {"race": {"slots": {"/ui": true}}}}"#,
    ] {
        fs::write(&jsonc_path, bad).unwrap();
        assert!(
            FsConfigProvider::load_with_paths(jsonc_paths.clone()).is_err(),
            "expected fail-closed error for {bad}"
        );
    }
}

#[tokio::test]
async fn fs_config_provider_save_redaction_corrupt_disk_and_atomic_mode() {
    let tmp = TempDir::new().unwrap();
    let paths = paths_in(&tmp, "config.toml");
    let cfg_path = paths.config_path.clone().unwrap();
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        r#"
api_token = "tok-alpha"
priv_key = "key-beta"

[packages.providers]
store = "store"
"#,
    )
    .unwrap();

    let mut provider = FsConfigProvider::load_with_paths(paths.clone()).unwrap();
    let rt: &dyn RuntimeConfigProvider = &provider;
    let next = json!({
        "api_token": "[REDACTED]",
        "priv_key": "[REDACTED_PRIVATE_KEY]",
        "removed": null,
        "packages": { "providers": { "store": "postgres-store" } }
    });
    let saved = rt.save_config(&next, None).await.unwrap();
    assert_eq!(saved.config_value("api_token"), Some(json!("tok-alpha")));
    assert_eq!(saved.config_value("priv_key"), Some(json!("key-beta")));
    assert_eq!(saved.config_value("removed"), None);
    assert_eq!(saved.provider_for("store"), Some("postgres-store"));

    // Existing &FsConfigProvider stays mutually consistent (zero torn read) until reloaded.
    assert_eq!(rt.provider_for("store"), Some("store"));
    assert_eq!(
        rt.config_value("packages.providers.store"),
        Some(json!("store"))
    );
    let reloaded_snap = rt.reload_snapshot().await.unwrap();
    assert_eq!(reloaded_snap, saved);

    // Unresolved [REDACTED] and malformed [packages] fail closed without touching disk.
    let before = fs::read_to_string(&cfg_path).unwrap();
    assert!(rt
        .save_config(&json!({"brand_new": "[REDACTED]"}), None)
        .await
        .is_err());
    assert!(rt
        .save_config(&json!({"packages": {"race": {"enabled": "nope"}}}), None)
        .await
        .is_err());
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), before);

    // Atomic write enforces 0o600 when requested.
    let secret_file = tmp.path().join("nested/secret.txt");
    fs::create_dir_all(secret_file.parent().unwrap()).unwrap();
    fs::write(&secret_file, "old").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&secret_file, fs::Permissions::from_mode(0o644)).unwrap();
    }
    rt.write_atomic(&secret_file, b"new-secret", true)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&secret_file).unwrap(), "new-secret");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&secret_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    provider.reload().unwrap();
    assert_eq!(provider.provider_for("store"), Some("postgres-store"));

    // Corrupt existing disk config fails closed when existing=None.
    fs::write(&cfg_path, "not valid = [toml").unwrap();
    assert!(provider
        .save_config(&json!({"api_token": "override"}), None)
        .await
        .is_err());
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), "not valid = [toml");

    // Missing config_path fails closed on save.
    let no_path = FsConfigProvider::load_with_paths(RuntimePaths::from_roots(
        tmp.path().join("cfg"),
        tmp.path().join("state"),
    ))
    .unwrap();
    assert!(no_path.save_config(&json!({}), None).await.is_err());
}

#[tokio::test]
async fn host_exec_plugins_validation_and_config_filtering() {
    let bridge = Arc::new(DefaultRuntimeBridge);
    let exec_spec = |name: &str| PluginSpec {
        name: name.into(),
        cmd: vec![format!("{name}-bin")],
        rpc_version: 1,
        ..Default::default()
    };

    // Ring0, Ring3b+cmd (even disabled!), ui+cmd, skill+cmd all fail closed.
    assert!(HostExecPlugins::from_specs(
        vec![exec_spec("a")],
        TrustRing::Ring0,
        ExecPluginsConfig::default(),
        bridge.clone(),
    )
    .is_err());

    let mut disabled_r3b = MountedSlotSpec::from_plugin_spec(exec_spec("a"), TrustRing::Ring3b);
    disabled_r3b.enabled = false;
    assert!(HostExecPlugins::from_mounted(
        vec![disabled_r3b],
        ExecPluginsConfig::default(),
        bridge.clone(),
    )
    .is_err());

    assert_eq!(
        MountedSlotSpec::for_package_slot(
            "race",
            SlotKind::Ui,
            "ui",
            TrustRing::Ring2,
            exec_spec("ui"),
        )
        .unwrap_err()
        .code,
        PkgErrorCode::SlotViolation
    );
    assert_eq!(
        MountedSlotSpec::for_package_slot(
            "race",
            SlotKind::Skill,
            "skill/race",
            TrustRing::Ring2,
            exec_spec("sk"),
        )
        .unwrap_err()
        .code,
        PkgErrorCode::SlotViolation
    );

    // Duplicate slot_name and duplicate spec.name fail closed.
    let s1 = MountedSlotSpec::for_package_slot(
        "race",
        SlotKind::Tool,
        "tool/a",
        TrustRing::Ring2,
        exec_spec("same"),
    )
    .unwrap();
    let s2 = MountedSlotSpec::for_package_slot(
        "race",
        SlotKind::Tool,
        "tool/b",
        TrustRing::Ring2,
        exec_spec("same"),
    )
    .unwrap();
    assert!(HostExecPlugins::from_mounted(
        vec![s1.clone(), s1.clone()],
        ExecPluginsConfig::default(),
        bridge.clone(),
    )
    .is_err());
    assert!(HostExecPlugins::from_mounted(
        vec![s1, s2],
        ExecPluginsConfig::default(),
        bridge.clone(),
    )
    .is_err());

    // Invalid ExecPluginsConfig rejected.
    assert!(HostExecPlugins::from_specs(
        Vec::new(),
        TrustRing::Ring2,
        ExecPluginsConfig {
            reload_timeout_ms: 0,
            ..Default::default()
        },
        bridge.clone(),
    )
    .is_err());
    assert!(HostExecPlugins::from_specs(
        Vec::new(),
        TrustRing::Ring2,
        ExecPluginsConfig {
            agent_id: "  ".into(),
            ..Default::default()
        },
        bridge.clone(),
    )
    .is_err());

    // Per-slot config toggle keeps sibling slots enabled; Ring3b asset-only UI is allowed.
    let tmp = TempDir::new().unwrap();
    let snap = ConfigSnapshot::parse_str(
        "[packages.race]\nenabled = true\n[packages.race.slots]\nprotocol = false\n\"tool/bench\" = true\n",
        ConfigFormat::Toml,
        paths_in(&tmp, "config.toml"),
    )
    .unwrap();
    let proto_slot = MountedSlotSpec::for_package_slot(
        "race",
        SlotKind::Protocol,
        "protocol",
        TrustRing::Ring2,
        exec_spec("race_coord"),
    )
    .unwrap();
    let bench_slot = MountedSlotSpec::for_package_slot(
        "race",
        SlotKind::Tool,
        "tool/bench",
        TrustRing::Ring2,
        exec_spec("race_bench"),
    )
    .unwrap();
    let ui_asset = MountedSlotSpec::for_package_slot(
        "race",
        SlotKind::Ui,
        "ui",
        TrustRing::Ring3b,
        PluginSpec {
            name: "race_ui".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let filtered = filter_mounted_with_config(vec![proto_slot, bench_slot, ui_asset], &snap);
    let mut host = HostExecPlugins::from_mounted(
        filtered,
        ExecPluginsConfig {
            skip_spawn: true,
            ..Default::default()
        },
        bridge.clone(),
    )
    .unwrap();
    let names: Vec<&str> = host
        .mounted_slots()
        .iter()
        .map(|s| s.slot_name.as_str())
        .collect();
    assert_eq!(names, vec!["race/tool/bench", "race/ui"]);
    assert!(host.reload_slot("missing").await.is_err());
    assert!(host.shutdown_slot("missing").await.is_err());
    assert!(host.reload_slot("race/ui").await.is_err());

    // Shutting down before prepare prevents prepare from spawning a shut-down slot.
    host.shutdown_slot("race/tool/bench").await.unwrap();
    host.shutdown_slot("race/tool/bench").await.unwrap();
    assert!(host.prepare().await.is_err());
}

static REGISTER_W4_BUILTINS: Once = Once::new();
static ALPHA_RELOADS: Mutex<Vec<Value>> = Mutex::new(Vec::new());
static BETA_RELOADS: AtomicUsize = AtomicUsize::new(0);

fn ensure_w4_test_builtins() {
    REGISTER_W4_BUILTINS.call_once(|| {
        register_builtin_plugin(BuiltinEntry::new(
            "w4_slot_alpha",
            "w4-slot-alpha",
            None,
            |_launch, r, w| async move {
                PluginBuilder::new("w4_slot_alpha")
                    .version("0.1.0")
                    .has_background_source(true)
                    .config_schema(json!({"type": "object", "properties": {"tag": {"type": "string"}}}))
                    .on_config_reload(|params| async move {
                        lock_or_recover(&ALPHA_RELOADS).push(params.config);
                        Ok(ConfigReloadResult {
                            ok: true,
                            active_groups: vec!["guard".into()],
                            ..Default::default()
                        })
                    })
                    .serve_io(r, w)
                    .await
            },
        ));
        register_builtin_plugin(BuiltinEntry::new(
            "w4_slot_beta",
            "w4-slot-beta",
            None,
            |_launch, r, w| async move {
                PluginBuilder::new("w4_slot_beta")
                    .version("0.1.0")
                    .on_config_reload(|_params| async move {
                        BETA_RELOADS.fetch_add(1, Ordering::SeqCst);
                        Ok(ConfigReloadResult {
                            ok: true,
                            ..Default::default()
                        })
                    })
                    .serve_io(r, w)
                    .await
            },
        ));
        register_builtin_plugin(BuiltinEntry::new(
            "w4_slot_reject",
            "w4-slot-reject",
            None,
            |_launch, r, w| async move {
                PluginBuilder::new("w4_slot_reject")
                    .version("0.1.0")
                    .on_config_reload(|_params| async move {
                        Ok(ConfigReloadResult {
                            ok: false,
                            ..Default::default()
                        })
                    })
                    .serve_io(r, w)
                    .await
            },
        ));
        register_builtin_plugin(BuiltinEntry::new(
            "w4_slot_noreload",
            "w4-slot-noreload",
            None,
            |_launch, r, w| async move {
                PluginBuilder::new("w4_slot_noreload")
                    .version("0.1.0")
                    .serve_io(r, w)
                    .await
            },
        ));
    });
}

#[tokio::test]
async fn host_exec_plugins_live_inproc_reload_and_single_slot_shutdown_isolation() {
    ensure_w4_test_builtins();
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "[w4_slot_alpha]\ntag = \"v1\"\n").unwrap();

    let mk_spec = |name: &str, bin: &str| PluginSpec {
        name: name.into(),
        cmd: vec![bin.into()],
        rpc_version: 1,
        handshake: Some(true),
        ..Default::default()
    };
    let mut alpha = mk_spec("w4_slot_alpha", "w4-slot-alpha");
    alpha.groups.push(PluginGroupDecl {
        name: "guard".into(),
        pinned: true,
        default_enabled: Some(true),
        ..Default::default()
    });
    let specs = vec![
        alpha,
        mk_spec("w4_slot_beta", "w4-slot-beta"),
        mk_spec("w4_slot_reject", "w4-slot-reject"),
        mk_spec("w4_slot_noreload", "w4-slot-noreload"),
    ];

    let mut host = HostExecPlugins::from_specs(
        specs,
        TrustRing::Ring1a,
        ExecPluginsConfig {
            agent_id: "worker1".into(),
            config_path: Some(cfg_path.clone()),
            reload_timeout_ms: 5_000,
            ..Default::default()
        },
        Arc::new(DefaultRuntimeBridge),
    )
    .unwrap();

    host.prepare().await.unwrap();
    assert!(host.prepare().await.is_err(), "double prepare must fail");

    let alpha_st = host.slot_status("w4_slot_alpha").unwrap();
    assert_eq!(alpha_st.state, SlotLifecycleState::Prepared);
    assert!(alpha_st.alive);
    assert_eq!(alpha_st.inproc, Some(true));
    assert!(alpha_st.supports_config_reload);

    // Pinned group cannot be disabled even before register_onto.
    let mut bad_groups = BTreeMap::new();
    bad_groups.insert(
        "guard".into(),
        GroupConfigEntry {
            enabled: false,
            config: Value::Null,
        },
    );
    assert!(host
        .reload_slot_with(
            "w4_slot_alpha",
            ConfigReloadParams {
                config: json!({"tag": "bad"}),
                group_configs: bad_groups,
            },
        )
        .await
        .is_err());

    let pre_res = host
        .reload_slot_with(
            "w4_slot_alpha",
            ConfigReloadParams {
                config: json!({"tag": "pre"}),
                group_configs: BTreeMap::new(),
            },
        )
        .await
        .unwrap();
    assert!(pre_res.ok);

    let mut ctx = Context::default();
    let rt: &dyn RuntimeExecPlugins = &host;
    rt.register_onto(&mut ctx).unwrap();
    assert!(rt.register_onto(&mut ctx).is_err(), "double register must fail");

    // Cached hello metadata survives register_onto draining inner.prepared.
    assert!(rt.has_background_sources());
    assert!(rt
        .plugin_config_schemas()
        .iter()
        .any(|(name, _)| name == "w4_slot_alpha"));
    assert_eq!(
        rt.slot_status("w4_slot_alpha").unwrap().state,
        SlotLifecycleState::Registered
    );

    // Single-slot reload reads updated config.toml and does not touch beta.
    let beta_before = BETA_RELOADS.load(Ordering::SeqCst);
    fs::write(&cfg_path, "[w4_slot_alpha]\ntag = \"v2\"\n").unwrap();
    rt.reload_slot("w4_slot_alpha").await.unwrap();
    assert_eq!(BETA_RELOADS.load(Ordering::SeqCst), beta_before);
    {
        let seen = lock_or_recover(&ALPHA_RELOADS);
        assert!(seen.iter().any(|v| v.get("tag") == Some(&json!("pre"))));
        assert_eq!(seen.last().and_then(|v| v.get("tag")), Some(&json!("v2")));
    }

    // ok=false and unsupported config/reload fail closed.
    assert!(rt.reload_slot("w4_slot_reject").await.is_err());
    assert!(rt.reload_slot("w4_slot_noreload").await.is_err());

    // Shutting down alpha is idempotent and leaves sibling beta alive and reloadable.
    rt.shutdown_slot("w4_slot_alpha").await.unwrap();
    rt.shutdown_slot("w4_slot_alpha").await.unwrap();
    let alpha_after = rt.slot_status("w4_slot_alpha").unwrap();
    assert_eq!(alpha_after.state, SlotLifecycleState::Shutdown);
    assert!(!alpha_after.alive);
    assert!(rt.reload_slot("w4_slot_alpha").await.is_err());

    let beta_st = rt.slot_status("w4_slot_beta").unwrap();
    assert_eq!(beta_st.state, SlotLifecycleState::Registered);
    assert!(beta_st.alive);
    assert!(rt.has_persistent_children());
    rt.reload_slot("w4_slot_beta").await.unwrap();
    assert_eq!(BETA_RELOADS.load(Ordering::SeqCst), beta_before + 1);

    rt.shutdown_all().await;
    assert!(!rt.has_persistent_children());
    assert_eq!(
        rt.slot_status("w4_slot_beta").unwrap().state,
        SlotLifecycleState::Shutdown
    );
}

#[test]
fn markdown_protocol_bind_on_bounds_and_filesystem_safety() {
    let tmp = TempDir::new().unwrap();
    let body = "# Sprint Protocol\n1. Claim one task.\n2. Post proof.\n";
    let aid = AgentId::new("worker1").unwrap();

    let md_path = tmp.path().join("PROTOCOL.md");
    fs::write(&md_path, body).unwrap();
    let proto = MarkdownProtocol::load_file("sprint", &md_path, aid.clone()).unwrap();
    assert_eq!(proto.namespace(), "sprint");
    assert_eq!(proto.trust_ring(), TrustRing::Ring3a);
    assert!(!proto.exceeds_soft_target());
    let expected_sha = sha256_hex_bytes(body.as_bytes());
    assert_eq!(proto.instructions_sha256(), expected_sha);
    assert_eq!(
        proto.snapshot_id(),
        format!("{PROTOCOL_SNAPSHOT_ID_PREFIX}{expected_sha}")
    );
    assert_eq!(proto.snapshot_id().len(), 80);

    let binding = proto.bind();
    assert_eq!(binding.agent_id, aid);
    assert_eq!(binding.pinned_instructions, body);
    assert!(binding.tools.is_empty());
    let ev = Event {
        topic: "inbox:sprint:worker1".into(),
        kind: "wake".into(),
        seq: 1,
        sender: Some("lead".into()),
        payload: json!({"ref": "n1"}),
    };
    assert!(proto.on(&ev).is_empty());

    // Sequential minting produces distinct valid AgentIds and rejects overly long prefixes.
    let minting = MarkdownProtocol::with_minting_prefix("sprint", body, "worker").unwrap();
    assert_eq!(minting.bind().agent_id.as_str(), "worker1");
    assert_eq!(minting.bind().agent_id.as_str(), "worker2");
    assert_eq!(minting.bind().agent_id.as_str(), "worker3");
    let too_long = "a".repeat(AgentId::MAX_LEN - 19);
    assert!(MarkdownProtocol::with_minting_prefix("sprint", body, &too_long).is_err());
    assert!(MarkdownProtocol::with_minting_prefix("sprint", body, "bad:pfx").is_err());

    // Soft target (8 KiB) and hard cap (16 KiB, fail loud, never truncate).
    let at_soft = "a".repeat(MAX_PROTOCOL_TARGET_BYTES);
    assert!(!MarkdownProtocol::new("sprint", at_soft, aid.clone())
        .unwrap()
        .exceeds_soft_target());
    let over_soft = "a".repeat(MAX_PROTOCOL_TARGET_BYTES + 1);
    assert!(MarkdownProtocol::new("sprint", over_soft, aid.clone())
        .unwrap()
        .exceeds_soft_target());
    let at_hard = "a".repeat(MAX_PROTOCOL_INSTRUCTIONS_BYTES);
    let hard_path = tmp.path().join("hard.md");
    fs::write(&hard_path, &at_hard).unwrap();
    assert_eq!(
        MarkdownProtocol::load_file("sprint", &hard_path, aid.clone())
            .unwrap()
            .bind()
            .pinned_instructions
            .len(),
        MAX_PROTOCOL_INSTRUCTIONS_BYTES
    );
    fs::write(&hard_path, "a".repeat(MAX_PROTOCOL_INSTRUCTIONS_BYTES + 1)).unwrap();
    assert_eq!(
        MarkdownProtocol::load_file("sprint", &hard_path, aid.clone())
            .unwrap_err()
            .code,
        PkgErrorCode::SchemaInvalid
    );

    // Invalid UTF-8 and NUL bytes rejected.
    let bad_utf8 = tmp.path().join("bad_utf8.md");
    fs::write(&bad_utf8, [0xff, 0xfe, 0x01]).unwrap();
    assert_eq!(
        MarkdownProtocol::load_file("sprint", &bad_utf8, aid.clone())
            .unwrap_err()
            .code,
        PkgErrorCode::SchemaInvalid
    );
    let nul_file = tmp.path().join("nul.md");
    fs::write(&nul_file, b"hello\0world").unwrap();
    assert_eq!(
        MarkdownProtocol::load_file("sprint", &nul_file, aid.clone())
            .unwrap_err()
            .code,
        PkgErrorCode::SchemaInvalid
    );

    // Directory, FIFO, leaf symlink, and symlinked intermediate ancestor rejected.
    let dir_path = tmp.path().join("adir");
    fs::create_dir(&dir_path).unwrap();
    assert_eq!(
        MarkdownProtocol::load_file("sprint", &dir_path, aid.clone())
            .unwrap_err()
            .code,
        PkgErrorCode::ArchiveUnsafe
    );

    let pkg_dir = tmp.path().join("pkg");
    fs::create_dir_all(pkg_dir.join("protocol")).unwrap();
    fs::write(pkg_dir.join("protocol/PROTOCOL.md"), body).unwrap();
    let mut manifest = parse_package_manifest_str(
        r#"
schema_version = 2
name = "race"
version = "1.0.0"
kind = "package"
namespace = "race"
description = "Race test"

[slots.protocol]
instructions = "protocol/PROTOCOL.md"
"#,
    )
    .unwrap();
    let from_pkg =
        MarkdownProtocol::load_from_package_dir(&pkg_dir, &manifest, TrustRing::Ring2, aid.clone())
            .unwrap();
    assert_eq!(from_pkg.namespace(), "race");
    assert_eq!(from_pkg.trust_ring(), TrustRing::Ring2);

    manifest.slots.protocol.as_mut().unwrap().instructions = Some("../PROTOCOL.md".into());
    assert!(MarkdownProtocol::load_from_package_dir(
        &pkg_dir,
        &manifest,
        TrustRing::Ring2,
        aid.clone()
    )
    .is_err());

    #[cfg(unix)]
    {
        let fifo = tmp.path().join("pipe.md");
        nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
        assert_eq!(
            MarkdownProtocol::load_file("sprint", &fifo, aid.clone())
                .unwrap_err()
                .code,
            PkgErrorCode::ArchiveUnsafe
        );

        let leaf_link = tmp.path().join("link.md");
        std::os::unix::fs::symlink(&md_path, &leaf_link).unwrap();
        assert_eq!(
            MarkdownProtocol::load_file("sprint", &leaf_link, aid.clone())
                .unwrap_err()
                .code,
            PkgErrorCode::ArchiveUnsafe
        );

        let outside = tmp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("PROTOCOL.md"), body).unwrap();
        std::os::unix::fs::symlink(&outside, pkg_dir.join("symdir")).unwrap();
        manifest.slots.protocol.as_mut().unwrap().instructions = Some("symdir/PROTOCOL.md".into());
        assert_eq!(
            MarkdownProtocol::load_from_package_dir(
                &pkg_dir,
                &manifest,
                TrustRing::Ring2,
                aid.clone()
            )
            .unwrap_err()
            .code,
            PkgErrorCode::ArchiveUnsafe
        );
    }

    // Bare protocols/*.md drop-in sugar & reserved namespace rejection.
    let drop_dir = tmp.path().join("protocols");
    fs::create_dir(&drop_dir).unwrap();
    fs::write(drop_dir.join("sprint.md"), body).unwrap();
    let drop_in = MarkdownProtocol::load_drop_in(&drop_dir, "sprint.md", aid.clone()).unwrap();
    assert_eq!(drop_in.namespace(), "sprint");
    assert_eq!(drop_in.trust_ring(), TrustRing::Ring3a);
    for bad_name in [
        "sprint.txt",
        "sub/sprint.md",
        "../PROTOCOL.md",
        "store.md",
        "imp.md",
        "core.md",
        "inbox.md",
        "channel.md",
        "policy.md",
    ] {
        assert!(
            MarkdownProtocol::load_drop_in(&drop_dir, bad_name, aid.clone()).is_err(),
            "expected drop-in rejection for {bad_name}"
        );
    }

    assert!(MarkdownProtocol::with_ring("sprint", TrustRing::Ring0, body, aid.clone()).is_err());
    assert!(MarkdownProtocol::with_ring("imp", TrustRing::Ring2, body, aid.clone()).is_err());
    assert!(MarkdownProtocol::with_ring("imp", TrustRing::Ring1a, body, aid).is_ok());
}

type EventHandlerFn = Arc<dyn Fn(&Event) -> Vec<Action> + Send + Sync>;

struct FnProtocol {
    agent_id: AgentId,
    instructions: String,
    tools: Vec<ToolSpec>,
    handler: EventHandlerFn,
}

impl Protocol for FnProtocol {
    fn bind(&self) -> Binding {
        Binding {
            agent_id: self.agent_id.clone(),
            pinned_instructions: self.instructions.clone(),
            tools: self.tools.clone(),
        }
    }

    fn on(&self, event: &Event) -> Vec<Action> {
        (self.handler)(event)
    }
}

fn mk_event(topic: &str, kind: &str, seq: u64) -> Event {
    Event {
        topic: topic.into(),
        kind: kind.into(),
        seq,
        sender: Some("sender1".into()),
        payload: json!({"seq": seq}),
    }
}

#[test]
fn inbox_binder_topic_validation_exact_matching_and_cursors() {
    for good in [
        "inbox:swarm:worker1",
        "channel:general",
        "channel:team:ops",
        "race.*",
    ] {
        let parsed = SubscriptionTopic::parse(good).unwrap();
        assert_eq!(parsed.as_topic_string(), good);
    }
    let oversized = format!("channel:{}", "a".repeat(MAX_TOPIC_LEN));
    for bad in [
        "",
        "*",
        ".*",
        "channel:*",
        "channel:",
        "channel:a::b",
        "channel:a..b",
        "channel:a:",
        "channel:a.",
        "inbox:swarm:*",
        "inbox:swarm:",
        "inbox:swarm:w:1",
        "inbox.* ",
        "inbox.*",
        "channel.*",
        "race..*",
        " race.*",
        "race.*\n",
        "plain_topic",
        oversized.as_str(),
    ] {
        assert!(
            SubscriptionTopic::parse(bad).is_err(),
            "expected topic rejection for '{bad}'"
        );
    }
    assert_eq!(format_channel_topic("ops").unwrap(), "channel:ops");
    assert!(format_events_sse_path(&[], 0).is_err());

    let mut binder = InboxBinder::new();
    let swarm_proto = Arc::new(FnProtocol {
        agent_id: AgentId::new("worker1").unwrap(),
        instructions: "Swarm rules.".into(),
        tools: vec![
            ToolSpec::new("swarm_post", "Post", json!({"type": "object"}))
                .with_door(DoorClass::TwoWay),
        ],
        handler: Arc::new(|_| Vec::new()),
    });
    let swarm_bound = binder
        .bind(
            BindOptions::new("swarm", TrustRing::Ring1a)
                .with_channel_id("general")
                .unwrap()
                .with_initial_since_seq(10),
            swarm_proto.clone(),
        )
        .unwrap();
    assert_eq!(swarm_bound.qualified_agent_id, "swarm:worker1");
    assert_eq!(swarm_bound.inbox_topic, "inbox:swarm:worker1");

    // Duplicate namespace, Ring2 spoofing Ring1a namespace, and Ring3b coordinator rejected.
    assert!(binder
        .bind(BindOptions::new("swarm", TrustRing::Ring1a), swarm_proto.clone())
        .is_err());
    assert!(binder
        .bind(BindOptions::new("store", TrustRing::Ring2), swarm_proto.clone())
        .is_err());
    assert!(binder
        .bind(
            BindOptions::new("untrusted", TrustRing::Ring3b).with_coordinator(true),
            swarm_proto.clone(),
        )
        .is_err());
    assert!(binder
        .bind(
            BindOptions::new("untrusted", TrustRing::Ring3b)
                .with_allowed_emit_channel("channel:general"),
            swarm_proto,
        )
        .is_err());

    let race_proto = Arc::new(FnProtocol {
        agent_id: AgentId::new("coord1").unwrap(),
        instructions: "Race rules.".into(),
        tools: Vec::new(),
        handler: Arc::new(|_| Vec::new()),
    });
    binder
        .bind(
            BindOptions::new("race", TrustRing::Ring2)
                .with_channel_topic("channel:general")
                .with_coordinator(true),
            race_proto,
        )
        .unwrap();

    // Epoch-frozen prefix preserves bind order.
    let prefix = binder.frozen_epoch_prefix();
    assert_eq!(prefix.pinned_instructions, "Swarm rules.\n\nRace rules.");
    assert_eq!(prefix.tools.len(), 1);
    assert_eq!(
        prefix.qualified_agent_ids,
        vec!["swarm:worker1", "race:coord1"]
    );

    // Exact inbox & channel isolation.
    assert!(binder
        .route_event(&mk_event("inbox:swarm:worker10", "wake", 11))
        .unwrap()
        .matched_namespaces
        .is_empty());
    assert!(binder
        .route_event(&mk_event("inbox:swarm:worker2", "wake", 11))
        .unwrap()
        .matched_namespaces
        .is_empty());
    assert!(binder
        .route_event(&mk_event("channel:general2", "msg", 11))
        .unwrap()
        .matched_namespaces
        .is_empty());

    let hit = binder
        .route_event(&mk_event("inbox:swarm:worker1", "wake", 11))
        .unwrap();
    assert_eq!(hit.matched_namespaces, vec!["swarm"]);
    assert_eq!(hit.inbox_deliveries.len(), 1);
    assert_eq!(
        binder.sse_path_for_topic("inbox:swarm:worker1").unwrap(),
        "/api/v1/events?topic=inbox:swarm:worker1&since=11"
    );
    // Duplicate seq is skipped as stale.
    let dup = binder
        .route_event(&mk_event("inbox:swarm:worker1", "wake", 11))
        .unwrap();
    assert!(dup.skipped_stale);
    assert!(dup.matched_namespaces.is_empty());

    // Shared channel cursor is replay-safe min (0 vs 10); seq=5 goes only to race.
    assert_eq!(binder.cursor("channel:general"), 0);
    let ch5 = binder
        .route_event(&mk_event("channel:general", "msg", 5))
        .unwrap();
    assert_eq!(ch5.matched_namespaces, vec!["race"]);
    assert!(!ch5.skipped_stale);
    assert_eq!(binder.cursor("channel:general"), 5);
    let ch12 = binder
        .route_event(&mk_event("channel:general", "msg", 12))
        .unwrap();
    assert_eq!(ch12.matched_namespaces, vec!["swarm", "race"]);
    assert_eq!(binder.cursor("channel:general"), 12);

    // Bounded <ns>.* wildcard & sharded per-topic cursors.
    for non_match in ["race2.move", "race", "race."] {
        assert!(binder
            .route_event(&mk_event(non_match, "ev", 1))
            .unwrap()
            .matched_namespaces
            .is_empty());
    }
    let ra = binder.route_event(&mk_event("race.a", "ev", 5)).unwrap();
    assert_eq!(ra.matched_namespaces, vec!["race"]);
    assert!(ra.inbox_deliveries.is_empty(), "coordinator-only match");
    // race.a seq=5 must not clobber race.b seq=3.
    let rb = binder.route_event(&mk_event("race.b", "ev", 3)).unwrap();
    assert_eq!(rb.matched_namespaces, vec!["race"]);
    // Explicit set_cursor on race.* applies to both seen (race.a) and unseen (race.c) subtopics,
    // and supports rewind without disturbing inbox:/channel: cursors.
    binder.set_cursor("race.*", 10).unwrap();
    assert!(binder
        .route_event(&mk_event("race.a", "ev", 8))
        .unwrap()
        .skipped_stale);
    assert!(binder
        .route_event(&mk_event("race.c", "ev", 8))
        .unwrap()
        .skipped_stale);
    assert_eq!(
        binder
            .route_event(&mk_event("race.c", "ev", 11))
            .unwrap()
            .matched_namespaces,
        vec!["race"]
    );
    binder.set_cursor("race.*", 0).unwrap();
    assert_eq!(
        binder
            .route_event(&mk_event("race.a", "ev", 2))
            .unwrap()
            .matched_namespaces,
        vec!["race"]
    );
    assert_eq!(binder.cursor("channel:general"), 12);

    // attach_channel / detach_channel leaves Binding unchanged.
    binder.attach_channel("swarm", "channel:alerts").unwrap();
    assert_eq!(binder.binding("swarm").unwrap().binding, swarm_bound.binding);
    assert!(binder.subscriptions().contains(&"channel:alerts".to_string()));
    assert!(binder.detach_channel("swarm", "channel:alerts").unwrap());
    assert!(!binder.detach_channel("swarm", "channel:alerts").unwrap());
    assert!(binder.route_event(&mk_event("inbox:swarm:*", "ev", 1)).is_err());
}

struct MemInboxQueue {
    topic: String,
    fail_next: AtomicBool,
    items: Mutex<VecDeque<InboxItem>>,
}

impl MemInboxQueue {
    fn new(topic: impl Into<String>) -> Self {
        Self {
            topic: topic.into(),
            fail_next: AtomicBool::new(false),
            items: Mutex::new(VecDeque::new()),
        }
    }
}

impl InboxQueue for MemInboxQueue {
    fn topic(&self) -> &str {
        &self.topic
    }

    fn enqueue(&self, item: InboxItem) -> RefFut<'_, Result<u64, InboxError>> {
        Box::pin(async move {
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err(InboxError::new("E_TEMP", "injected failure"));
            }
            let seq = item.seq;
            lock_or_recover(&self.items).push_back(item);
            Ok(seq)
        })
    }

    fn claim_next<'a>(
        &'a self,
        owner: &'a AgentId,
        after_seq: u64,
    ) -> RefFut<'a, Result<Option<InboxItem>, InboxError>> {
        Box::pin(async move {
            let mut q = lock_or_recover(&self.items);
            let pos = q
                .iter()
                .position(|it| it.target_agent == *owner && it.seq > after_seq);
            Ok(pos.and_then(|i| q.remove(i)))
        })
    }

    fn resolve<'a>(
        &'a self,
        _item_id: &'a str,
        _disposition: InboxDisposition,
    ) -> RefFut<'a, Result<(), InboxError>> {
        Box::pin(async { Ok(()) })
    }

    fn pending_count(&self) -> RefFut<'_, Result<usize, InboxError>> {
        Box::pin(async move { Ok(lock_or_recover(&self.items).len()) })
    }
}

#[tokio::test]
async fn inbox_binder_action_scoping_fanout_and_queue_e2e() {
    let tmp = TempDir::new().unwrap();
    let md_path = tmp.path().join("PROTOCOL.md");
    fs::write(&md_path, "# Zero-code sprint\n").unwrap();

    let mut binder = InboxBinder::new();
    let sprint_agent = AgentId::new("agent1").unwrap();
    let sprint_bound = binder
        .bind_markdown_file(
            BindOptions::new("sprint", TrustRing::Ring3a),
            &md_path,
            sprint_agent.clone(),
        )
        .unwrap();
    assert_eq!(sprint_bound.inbox_topic, "inbox:sprint:agent1");

    let queue = MemInboxQueue::new("inbox:sprint:agent1");
    let store_ev = StoreEvent {
        seq: 7,
        kind: "post.created".into(),
        actor: "human:alice".into(),
        target: " inbox:sprint:agent1 ".into(),
        payload: json!({"node_id": "post:1"}),
        created_at: 1_700_000_000_000,
        client_op_id: None,
    };
    let proto_ev = store_event_to_protocol_event(&store_ev);

    // Failed enqueue must not advance cursor so retry succeeds.
    queue.fail_next.store(true, Ordering::SeqCst);
    assert!(binder
        .route_into_queue(&proto_ev, &queue, 1_700_000_000_000)
        .await
        .is_err());
    assert_eq!(binder.cursor("inbox:sprint:agent1"), 0);

    let out = binder
        .route_into_queue(&proto_ev, &queue, 1_700_000_000_000)
        .await
        .unwrap();
    assert!(out.actions.is_empty());
    assert_eq!(binder.cursor("inbox:sprint:agent1"), 7);
    let claimed = queue.claim_next(&sprint_agent, 0).await.unwrap().unwrap();
    assert_eq!(claimed.kind, InboxItemKind::WakeSignal);
    assert_eq!(claimed.sender_principal, "human:alice");
    assert_eq!(claimed.payload, json!({"node_id": "post:1"}));

    // Ring2 emit scoping + fan-out guard + sibling isolation.
    let foo_proto = Arc::new(FnProtocol {
        agent_id: AgentId::new("coord1").unwrap(),
        instructions: "Foo".into(),
        tools: Vec::new(),
        handler: Arc::new(|ev| match ev.kind.as_str() {
            "scope_probe" => vec![
                // 5 valid actions
                Action::Send {
                    to: AgentId::new("worker2").unwrap(),
                    kind: "wake".into(),
                    payload: json!({"ok": 1}),
                },
                Action::Emit {
                    topic: "foo".into(),
                    kind: "tick".into(),
                    payload: json!({}),
                },
                Action::Emit {
                    topic: "foo.round".into(),
                    kind: "tick".into(),
                    payload: json!({}),
                },
                Action::Emit {
                    topic: "inbox:foo:worker3".into(),
                    kind: "wake".into(),
                    payload: json!({}),
                },
                Action::Emit {
                    topic: "channel:foo_pub".into(),
                    kind: "announce".into(),
                    payload: json!({}),
                },
                // 11 invalid actions
                Action::Emit { topic: "foobar".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "foobar.x".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "inbox:bar:worker1".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "inbox:foo:*".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "inbox:foo:".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "foo.*".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "foo.".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "foo..x".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "node:foo.x".into(), kind: "k".into(), payload: json!({}) },
                Action::Schedule {
                    timer_id: "t1".into(),
                    at_ms: 100,
                    topic: "channel:secret".into(),
                    payload: json!({}),
                },
                Action::Emit { topic: "foo.ok".into(), kind: "  ".into(), payload: json!({}) },
            ],
            "fanout_32" => (0..MAX_DIRECT_INBOX_FANOUT)
                .map(|i| Action::Send {
                    to: AgentId::new(format!("w{i}")).unwrap(),
                    kind: "wake".into(),
                    payload: json!({}),
                })
                .collect(),
            "fanout_33" => {
                let mut v: Vec<Action> = (0..MAX_DIRECT_INBOX_FANOUT)
                    .map(|i| Action::Send {
                        to: AgentId::new(format!("w{i}")).unwrap(),
                        kind: "wake".into(),
                        payload: json!({}),
                    })
                    .collect();
                v.push(Action::Emit {
                    topic: "inbox:foo:w33".into(),
                    kind: "wake".into(),
                    payload: json!({}),
                });
                v.push(Action::Emit {
                    topic: "foo.done".into(),
                    kind: "done".into(),
                    payload: json!({}),
                });
                v
            }
            _ => Vec::new(),
        }),
    });
    binder
        .bind_async(
            BindOptions::new("foo", TrustRing::Ring2)
                .with_coordinator(true)
                .with_channel_topic("channel:shared")
                .with_allowed_emit_channel("channel:foo_pub"),
            foo_proto,
        )
        .await
        .unwrap();

    let bar_proto = Arc::new(FnProtocol {
        agent_id: AgentId::new("b1").unwrap(),
        instructions: "Bar".into(),
        tools: Vec::new(),
        handler: Arc::new(|_| {
            vec![Action::Emit {
                topic: "bar.ack".into(),
                kind: "ack".into(),
                payload: json!({}),
            }]
        }),
    });
    binder
        .bind_async(
            BindOptions::new("bar", TrustRing::Ring2).with_channel_topic("channel:shared"),
            bar_proto,
        )
        .await
        .unwrap();

    let probe = binder
        .route_event_async(&mk_event("foo.in", "scope_probe", 1))
        .await
        .unwrap();
    assert_eq!(probe.actions.len(), 5);
    assert_eq!(probe.rejected_actions.len(), 11);
    assert_eq!(
        probe.actions[0].to_commit_op(),
        Some(CommitOp::EmitEvent {
            kind: "wake".into(),
            actor: "foo:coord1".into(),
            target: "inbox:foo:worker2".into(),
            payload: json!({"ok": 1}),
        })
    );

    let ok32 = binder
        .route_event_async(&mk_event("foo.in", "fanout_32", 2))
        .await
        .unwrap();
    assert_eq!(ok32.actions.len(), MAX_DIRECT_INBOX_FANOUT);
    assert!(ok32.rejected_actions.is_empty());

    // 33 direct inbox emits rejects foo's entire 34-action batch while bar's action survives.
    let over33 = binder
        .route_event_async(&mk_event("channel:shared", "fanout_33", 1))
        .await
        .unwrap();
    assert_eq!(over33.actions.len(), 1);
    assert_eq!(over33.actions[0].namespace, "bar");
    assert_eq!(over33.rejected_actions.len(), 34);
    assert!(over33
        .rejected_actions
        .iter()
        .all(|r| r.namespace == "foo"));

    // Narrower emit_allow restricts Ring3a even inside its own namespace.
    let narrow_proto = Arc::new(FnProtocol {
        agent_id: AgentId::new("n1").unwrap(),
        instructions: "Narrow".into(),
        tools: Vec::new(),
        handler: Arc::new(|_| {
            vec![
                Action::Emit { topic: "narrow.round".into(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "narrow.other".into(), kind: "k".into(), payload: json!({}) },
                Action::Send {
                    to: AgentId::new("n2").unwrap(),
                    kind: "k".into(),
                    payload: json!({}),
                },
            ]
        }),
    });
    assert!(binder
        .bind(
            BindOptions::new("narrow", TrustRing::Ring3a)
                .with_emit_allow(vec!["other.*".into()]),
            narrow_proto.clone(),
        )
        .is_err());
    binder
        .bind(
            BindOptions::new("narrow", TrustRing::Ring3a)
                .with_emit_allow(vec!["narrow.round".into()]),
            narrow_proto,
        )
        .unwrap();
    let narrow_out = binder
        .route_event(&mk_event("inbox:narrow:n1", "go", 1))
        .unwrap();
    assert_eq!(narrow_out.actions.len(), 1);
    assert_eq!(
        narrow_out.actions[0].target_topic.as_deref(),
        Some("narrow.round")
    );
    assert_eq!(narrow_out.rejected_actions.len(), 2);

    // Ring3b is strictly read-only: all 5 Action variants are rejected.
    let r3b_proto = Arc::new(FnProtocol {
        agent_id: AgentId::new("ro1").unwrap(),
        instructions: "Read only".into(),
        tools: Vec::new(),
        handler: Arc::new(|_| {
            vec![
                Action::Send { to: AgentId::new("ro2").unwrap(), kind: "k".into(), payload: json!({}) },
                Action::Emit { topic: "ro.ev".into(), kind: "k".into(), payload: json!({}) },
                Action::Spawn { scope_id: "s1".into(), spec: json!({}) },
                Action::Cancel { target: "s1".into(), reason: "r".into() },
                Action::Schedule { timer_id: "t1".into(), at_ms: 1, topic: "ro.t".into(), payload: json!({}) },
            ]
        }),
    });
    binder
        .bind(BindOptions::new("ro", TrustRing::Ring3b), r3b_proto)
        .unwrap();
    let r3b_out = binder
        .route_event(&mk_event("inbox:ro:ro1", "go", 1))
        .unwrap();
    assert!(r3b_out.actions.is_empty());
    assert_eq!(r3b_out.rejected_actions.len(), 5);
}

// ── W4.1a-host-spawner: HostChildSpawner, fs_io, watch, stack, plugin_fs ──────────────────────

fn locate_imp_runtime_dir() -> PathBuf {
    let rel = Path::new("imp/src/runtime/mod.rs");
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        let p = Path::new(manifest).join("src/runtime/mod.rs");
        if p.is_file() {
            return p.parent().unwrap().to_path_buf();
        }
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        if let Some(found) = find_file_under(Path::new(&srcdir), rel, 8) {
            return found.parent().unwrap().to_path_buf();
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = find_file_under(&cwd, rel, 6) {
            return found.parent().unwrap().to_path_buf();
        }
    }
    panic!("could not locate imp/src/runtime/mod.rs");
}

fn collect_rs_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_rs_recursive(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

fn write_test_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
}

#[cfg(unix)]
fn is_pid_live_non_zombie(pid: i32) -> bool {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    if pid <= 0 {
        return false;
    }
    if let Err(Errno::ESRCH) = kill(Pid::from_raw(pid), None) {
        return false;
    }
    #[cfg(target_os = "linux")]
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some((_, rest)) = stat.rsplit_once(')') {
            if let Some(state) = rest.split_ascii_whitespace().next().and_then(|s| s.chars().next())
            {
                if matches!(state, 'Z' | 'X' | 'x') {
                    return false;
                }
            }
        }
    }
    true
}

#[cfg(unix)]
async fn wait_for_pid_file(path: &Path) -> i32 {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Ok(raw) = fs::read_to_string(path) {
            if let Ok(pid) = raw.trim().parse::<i32>() {
                return pid;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for pid file {}",
            path.display()
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
async fn wait_until_pid_gone(pid: i32) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while is_pid_live_non_zombie(pid) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "process {pid} remained alive after expected PGID termination"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
fn cleanup_pgid(pid: i32) {
    use nix::sys::signal::{killpg, Signal};
    use nix::sys::wait::waitpid;
    use nix::unistd::Pid;
    let p = Pid::from_raw(pid);
    let _ = killpg(p, Signal::SIGKILL);
    let _ = waitpid(p, None);
}

#[test] // allow_core_test
fn imp_runtime_has_zero_legacy_core_io_unsafe_or_package_imports() {
    let rt_dir = locate_imp_runtime_dir();
    let mut files = Vec::new();
    collect_rs_recursive(&rt_dir, &mut files);
    files.sort();
    let names: Vec<String> = files
        .iter()
        .map(|p| p.strip_prefix(&rt_dir).unwrap().display().to_string())
        .collect();
    for expected in [
        "child_spawner.rs",
        "config_provider.rs",
        "exec_plugins.rs",
        "fs_io.rs",
        "inbox_binder.rs",
        "markdown_protocol.rs",
        "mod.rs",
        "plugin_fs.rs",
        "stack.rs",
        "watch.rs",
    ] {
        assert!(
            names.iter().any(|n| n == expected),
            "missing expected runtime module {expected} in {names:?}"
        );
    }

    for path in &files {
        let rel = path.strip_prefix(&rt_dir).unwrap().display().to_string();
        let raw = fs::read_to_string(path).unwrap();
        for (idx, line) in raw.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }
            for forbidden in [
                "impromptu_core::child",
                "impromptu_core::config",
                "impromptu_core::watch",
                "impromptu_core::stack",
                "impromptu_core::plugin::discovery",
                "#[allow(",
                "unsafe ",
                "unsafe{",
            ] {
                assert!(
                    !line.contains(forbidden),
                    "imp/src/runtime/{rel}:{}: forbidden '{forbidden}'",
                    idx + 1
                );
            }
            // Reject grouped `use impromptu_core::{..., child/config/watch/stack, ...}`.
            if trimmed.starts_with("use impromptu_core::{") {
                for mod_name in ["child", "config", "watch", "stack"] {
                    let hit = trimmed
                        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                        .any(|tok| tok == mod_name);
                    assert!(
                        !hit,
                        "imp/src/runtime/{rel}:{}: forbidden grouped import of impromptu_core::{mod_name}",
                        idx + 1
                    );
                }
            }
            // Reject any `impromptu_*` crate import other than `impromptu_core`.
            for tok in trimmed.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                if tok.starts_with("impromptu_") && tok != "impromptu_core" {
                    panic!(
                        "imp/src/runtime/{rel}:{}: forbidden sibling/package crate token '{tok}'",
                        idx + 1
                    );
                }
            }
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn host_child_spawner_run_stdio_truncation_and_errors() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let spawner = HostChildSpawner::new();
    let dyn_spawner = require_child_spawner(Some(&spawner)).unwrap();

    // Exit code, cwd, stdin_bytes, stdout, stderr, and Duration::MAX (no overflow).
    let spec = ChildSpec::new("/bin/sh")
        .with_args([
            "-c",
            "printf 'cwd=%s:' \"$(pwd -P)\"; cat; printf 'err-msg' >&2; exit 7",
        ])
        .with_cwd(tmp.path())
        .with_stdin_bytes(b"hello-in".to_vec())
        .with_timeout(Duration::MAX);
    let out = dyn_spawner.run(&spec, None).await.unwrap();
    assert_eq!(out.exit, ChildExit::Exited { code: 7 });
    assert!(!out.success());
    assert!(!out.is_truncated());
    let expected_cwd = fs::canonicalize(tmp.path()).unwrap();
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("cwd={}:hello-in", expected_cwd.display())
    );
    assert_eq!(out.stderr, b"err-msg");

    // Piped stdin without stdin_bytes delivers immediate EOF (no hang).
    let eof_spec = ChildSpec::new("/bin/cat")
        .with_stdio(ChildStdio::Piped, ChildStdio::Piped, ChildStdio::Piped)
        .with_timeout(Duration::from_secs(2));
    let eof_out = spawner.run(&eof_spec, None).await.unwrap();
    assert!(eof_out.success());
    assert!(eof_out.stdout.is_empty());

    // Null stdout/stderr produce empty non-truncated buffers.
    let null_spec = ChildSpec::new("/bin/sh")
        .with_args(["-c", "printf 'out'; printf 'err' >&2"])
        .with_stdio(ChildStdio::Null, ChildStdio::Null, ChildStdio::Null);
    let null_out = spawner.run(&null_spec, None).await.unwrap();
    assert!(null_out.success());
    assert!(null_out.stdout.is_empty());
    assert!(null_out.stderr.is_empty());
    assert!(!null_out.is_truncated());

    // Signal termination is reported as ChildExit::Signaled.
    let sig_spec = ChildSpec::new("/bin/sh").with_args(["-c", "kill -TERM $$"]);
    let sig_out = spawner.run(&sig_spec, None).await.unwrap();
    assert_eq!(sig_out.exit, ChildExit::Signaled { signal: 15 });

    // Truncation boundaries: exact cap, cap + 1, cap = 0 (non-empty and empty).
    let exact = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args(["-c", "printf 'abcde'; printf '12345' >&2"])
                .with_max_stdout_bytes(5)
                .with_max_stderr_bytes(5),
            None,
        )
        .await
        .unwrap();
    assert_eq!(exact.stdout, b"abcde");
    assert_eq!(exact.stderr, b"12345");
    assert!(!exact.stdout_truncated && !exact.stderr_truncated);

    let over = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args(["-c", "printf 'abcdef'; printf '123456' >&2"])
                .with_max_stdout_bytes(5)
                .with_max_stderr_bytes(4),
            None,
        )
        .await
        .unwrap();
    assert_eq!(over.stdout, b"abcde");
    assert_eq!(over.stderr, b"1234");
    assert!(over.stdout_truncated && over.stderr_truncated);

    let zero_nonempty = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args(["-c", "printf 'x'"])
                .with_max_stdout_bytes(0)
                .with_max_stderr_bytes(0),
            None,
        )
        .await
        .unwrap();
    assert!(zero_nonempty.stdout.is_empty() && zero_nonempty.stdout_truncated);
    assert!(zero_nonempty.stderr.is_empty() && !zero_nonempty.stderr_truncated);

    // 128 KiB stdout + 128 KiB stderr with tiny caps drains cleanly without pipe deadlock.
    let large = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args([
                    "-c",
                    "dd if=/dev/zero bs=1024 count=128 2>/dev/null; dd if=/dev/zero bs=1024 count=128 >&2 2>/dev/null",
                ])
                .with_max_stdout_bytes(64)
                .with_max_stderr_bytes(32)
                .with_timeout(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(large.success(), "unexpected exit: {:?}", large.exit);
    assert_eq!(large.stdout.len(), 64);
    assert_eq!(large.stderr.len(), 32);
    assert!(large.stdout_truncated && large.stderr_truncated);

    // Invalid specs rejected on BOTH `run` and `spawn` (without echoing KEY=VALUE payloads).
    let mut bad_stdin = ChildSpec::new("/bin/true");
    bad_stdin.stdin = ChildStdio::Null;
    bad_stdin.stdin_bytes = Some(b"nope".to_vec());
    let invalid_specs = [
        ChildSpec::new("   "),
        ChildSpec::new("/bin/tr\0ue"),
        ChildSpec::new("/bin/echo").with_arg("a\0b"),
        ChildSpec::new("/bin/true").with_cwd(""),
        ChildSpec::new("/bin/true").with_env("BAD=supersecret", "1"),
        ChildSpec::new("/bin/true").with_env("OK", "v\0"),
        ChildSpec::new("/bin/true").with_env_remove("BAD=supersecret"),
        ChildSpec::new("/bin/true").with_env_passthrough(["BAD=supersecret"]),
        ChildSpec::new("/bin/true").with_timeout(Duration::ZERO),
        bad_stdin,
    ];
    for bad in &invalid_specs {
        let run_err = spawner.run(bad, None).await.unwrap_err();
        assert_eq!(run_err.kind, ChildErrorKind::InvalidSpec, "{run_err}");
        assert!(!run_err.message.contains("supersecret"), "{run_err}");
        let spawn_err = spawner.spawn(bad).await.err().expect("spawn must fail");
        assert_eq!(spawn_err.kind, ChildErrorKind::InvalidSpec, "{spawn_err}");
        assert!(!spawn_err.message.contains("supersecret"), "{spawn_err}");
    }

    // NotFound and PermissionDenied error mapping.
    let missing = tmp.path().join("does-not-exist-bin");
    let nf = spawner
        .run(&ChildSpec::new(missing.to_string_lossy()), None)
        .await
        .unwrap_err();
    assert_eq!(nf.kind, ChildErrorKind::NotFound);

    let non_exec = tmp.path().join("not-exec.sh");
    fs::write(&non_exec, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();
    let pd = spawner
        .run(&ChildSpec::new(non_exec.to_string_lossy()), None)
        .await
        .unwrap_err();
    assert_eq!(pd.kind, ChildErrorKind::PermissionDenied);
}

#[cfg(unix)]
#[tokio::test]
async fn host_child_spawner_run_timeout_cancel_and_pgid_grandchild_reap() {
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let spawner = HostChildSpawner::new();

    // Pre-cancelled token returns Cancelled without spawning the child.
    let marker = tmp.path().join("should-not-exist");
    let pre_cancel = CancellationToken::new();
    pre_cancel.cancel();
    let pre_out = spawner
        .run(
            &ChildSpec::new("/bin/sh").with_args([
                "-c",
                "touch \"$1\"",
                "sh",
                &marker.to_string_lossy(),
            ]),
            Some(&pre_cancel),
        )
        .await
        .unwrap();
    assert_eq!(pre_out.exit, ChildExit::Cancelled);
    assert!(!marker.exists());

    // Leader spawns a detached grandchild and exits 0; `run` kills the full PGID.
    let pid_exit = tmp.path().join("gc_exit.pid");
    let exit_out = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args([
                    "-c",
                    "sleep 60 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; printf 'done'; exit 0",
                    "sh",
                    &pid_exit.to_string_lossy(),
                ])
                .with_timeout(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert!(exit_out.success());
    assert_eq!(exit_out.stdout, b"done");
    let gc_exit: i32 = fs::read_to_string(&pid_exit).unwrap().trim().parse().unwrap();
    wait_until_pid_gone(gc_exit).await;

    // Timeout retains partial stdout/stderr and kills the detached grandchild.
    let pid_to = tmp.path().join("gc_to.pid");
    let to_out = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args([
                    "-c",
                    "sleep 60 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; printf 'partial-out'; printf 'partial-err' >&2; sleep 60",
                    "sh",
                    &pid_to.to_string_lossy(),
                ])
                .with_timeout(Duration::from_millis(250)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(to_out.exit, ChildExit::TimedOut);
    assert_eq!(to_out.stdout, b"partial-out");
    assert_eq!(to_out.stderr, b"partial-err");
    let gc_to: i32 = fs::read_to_string(&pid_to).unwrap().trim().parse().unwrap();
    wait_until_pid_gone(gc_to).await;

    // Mid-flight cancellation retains partial output and kills the detached grandchild.
    let pid_cancel = tmp.path().join("gc_cancel.pid");
    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    let pid_cancel_clone = pid_cancel.clone();
    let canceller = tokio::spawn(async move {
        let pid = wait_for_pid_file(&pid_cancel_clone).await;
        cancel_clone.cancel();
        pid
    });
    let cancel_out = spawner
        .run(
            &ChildSpec::new("/bin/sh")
                .with_args([
                    "-c",
                    "printf 'before-cancel'; sleep 60 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; sleep 60",
                    "sh",
                    &pid_cancel.to_string_lossy(),
                ])
                .with_timeout(Duration::from_secs(10)),
            Some(&cancel),
        )
        .await
        .unwrap();
    let gc_cancel = canceller.await.unwrap();
    assert_eq!(cancel_out.exit, ChildExit::Cancelled);
    assert_eq!(cancel_out.stdout, b"before-cancel");
    wait_until_pid_gone(gc_cancel).await;

    // `run_command_pgid` compatibility helper.
    let mut cmd = std::process::Command::new("/bin/cat");
    match run_command_pgid(
        std::mem::replace(&mut cmd, std::process::Command::new("/bin/true")),
        Some(b"pgid-ok"),
        Duration::from_secs(2),
        None,
    )
    .await
    .unwrap()
    {
        CommandRunOutcome::Exited { code, stdout, stderr } => {
            assert_eq!(code, 0);
            assert_eq!(stdout, b"pgid-ok");
            assert!(stderr.is_empty());
        }
        _ => panic!("expected Exited"),
    }
    assert!(matches!(
        run_command_pgid(cmd, None, Duration::from_secs(2), Some(&pre_cancel))
            .await
            .unwrap(),
        CommandRunOutcome::Cancelled
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn host_child_spawner_spawn_pipes_lifecycle_and_drop() {
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let spawner = HostChildSpawner::new();

    // Streaming stdin/stdout/stderr, take_pipes once, try_wait, wait, AlreadyReaped.
    let mut handle = spawner
        .spawn(
            &ChildSpec::new("/bin/sh")
                .with_args(["-c", "printf 'boot-err' >&2; exec /bin/cat"])
                .with_stdio(ChildStdio::Piped, ChildStdio::Piped, ChildStdio::Piped),
        )
        .await
        .unwrap();
    assert!(handle.id() > 0);
    let pipes = handle.take_pipes();
    let second = handle.take_pipes();
    assert!(second.stdin.is_none() && second.stdout.is_none() && second.stderr.is_none());

    let stdin_tx = pipes.stdin.unwrap();
    let mut stdout_rx = pipes.stdout.unwrap();
    let mut stderr_rx = pipes.stderr.unwrap();
    stdin_tx.send(b"chunk-1:".to_vec()).await.unwrap();
    stdin_tx.send(b"chunk-2".to_vec()).await.unwrap();
    drop(stdin_tx);

    let mut collected_out = Vec::new();
    while let Some(chunk) = stdout_rx.recv().await {
        collected_out.extend_from_slice(&chunk);
    }
    let mut collected_err = Vec::new();
    while let Some(chunk) = stderr_rx.recv().await {
        collected_err.extend_from_slice(&chunk);
    }
    assert_eq!(collected_out, b"chunk-1:chunk-2");
    assert_eq!(collected_err, b"boot-err");
    assert_eq!(handle.wait().await.unwrap(), ChildExit::Exited { code: 0 });
    assert_eq!(handle.try_wait().unwrap(), None);
    assert_eq!(
        handle.wait().await.unwrap_err().kind,
        ChildErrorKind::AlreadyReaped
    );
    handle.disarm();

    // `spawn` with `stdin_bytes` writes & closes stdin and leaves `pipes.stdin = None`.
    let mut pre_in = spawner
        .spawn(&ChildSpec::new("/bin/cat").with_stdin_bytes(b"seeded".to_vec()))
        .await
        .unwrap();
    let pre_pipes = pre_in.take_pipes();
    assert!(pre_pipes.stdin.is_none());
    let mut rx = pre_pipes.stdout.unwrap();
    let mut buf = Vec::new();
    while let Some(c) = rx.recv().await {
        buf.extend_from_slice(&c);
    }
    assert_eq!(buf, b"seeded");
    assert_eq!(pre_in.wait().await.unwrap(), ChildExit::Exited { code: 0 });

    // `spawn` with `max_stdout_bytes` caps delivered bytes and drains remaining 128 KiB.
    let mut capped = spawner
        .spawn(
            &ChildSpec::new("/bin/sh")
                .with_args(["-c", "dd if=/dev/zero bs=1024 count=128 2>/dev/null"])
                .with_max_stdout_bytes(16)
                .with_timeout(Duration::from_secs(5)),
        )
        .await
        .unwrap();
    let mut cap_rx = capped.take_pipes().stdout.unwrap();
    let mut cap_buf = Vec::new();
    while let Some(c) = cap_rx.recv().await {
        cap_buf.extend_from_slice(&c);
    }
    assert_eq!(cap_buf.len(), 16);
    assert_eq!(capped.wait().await.unwrap(), ChildExit::Exited { code: 0 });

    // `signal_term` delivers SIGTERM, then returns AlreadyReaped once gone.
    let mut term_h = spawner
        .spawn(&ChildSpec::new("/bin/sleep").with_arg("60"))
        .await
        .unwrap();
    assert!(term_h.is_group_alive());
    term_h.signal_term().unwrap();
    assert_eq!(
        term_h.wait().await.unwrap(),
        ChildExit::Signaled { signal: 15 }
    );
    assert_eq!(
        term_h.signal_term().unwrap_err().kind,
        ChildErrorKind::AlreadyReaped
    );

    // `kill_group` before `wait` yields Signaled(9) once, then AlreadyReaped.
    let mut kill_h = spawner
        .spawn(&ChildSpec::new("/bin/sleep").with_arg("60"))
        .await
        .unwrap();
    let kill_pid = kill_h.id() as i32;
    kill_h.kill_group().unwrap();
    assert_eq!(
        kill_h.wait().await.unwrap(),
        ChildExit::Signaled { signal: 9 }
    );
    assert_eq!(
        kill_h.wait().await.unwrap_err().kind,
        ChildErrorKind::AlreadyReaped
    );
    wait_until_pid_gone(kill_pid).await;
    assert!(!kill_h.is_group_alive());
    // Idempotent kill_group on already-dead PGID returns Ok.
    kill_h.kill_group().unwrap();

    // `spawn` timeout enforced by `wait()`.
    let mut to_h = spawner
        .spawn(
            &ChildSpec::new("/bin/sleep")
                .with_arg("60")
                .with_timeout(Duration::from_millis(80)),
        )
        .await
        .unwrap();
    let to_pid = to_h.id() as i32;
    assert_eq!(to_h.wait().await.unwrap(), ChildExit::TimedOut);
    wait_until_pid_gone(to_pid).await;

    // Detached grandchild after leader exit: `is_group_alive` is true (Linux), then false after `kill_group`.
    let gc_file = tmp.path().join("spawn_gc.pid");
    let mut gc_h = spawner
        .spawn(
            &ChildSpec::new("/bin/sh")
                .with_args([
                    "-c",
                    "sleep 60 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; exit 0",
                    "sh",
                    &gc_file.to_string_lossy(),
                ])
                .with_stdio(ChildStdio::Null, ChildStdio::Null, ChildStdio::Null),
        )
        .await
        .unwrap();
    let gc_pid = wait_for_pid_file(&gc_file).await;
    assert_eq!(gc_h.wait().await.unwrap(), ChildExit::Exited { code: 0 });
    #[cfg(target_os = "linux")]
    assert!(
        gc_h.is_group_alive(),
        "expected live detached grandchild {gc_pid} to keep group alive"
    );
    gc_h.kill_group().unwrap();
    wait_until_pid_gone(gc_pid).await;
    assert!(!gc_h.is_group_alive());

    // Armed `kill_on_drop = true` kills both leader and grandchild on drop.
    let drop_gc_file = tmp.path().join("drop_gc.pid");
    let drop_h = spawner
        .spawn(
            &ChildSpec::new("/bin/sh")
                .with_args([
                    "-c",
                    "sleep 60 </dev/null >/dev/null 2>&1 & printf '%s\\n' \"$!\" > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"; sleep 60",
                    "sh",
                    &drop_gc_file.to_string_lossy(),
                ])
                .with_stdio(ChildStdio::Null, ChildStdio::Null, ChildStdio::Null),
        )
        .await
        .unwrap();
    let drop_leader = drop_h.id() as i32;
    let drop_gc = wait_for_pid_file(&drop_gc_file).await;
    drop(drop_h);
    wait_until_pid_gone(drop_leader).await;
    wait_until_pid_gone(drop_gc).await;

    // `disarm()` and `kill_on_drop = false` both leave the child alive on drop.
    for use_disarm in [true, false] {
        let mut h = spawner
            .spawn(
                &ChildSpec::new("/bin/sleep")
                    .with_arg("60")
                    .with_stdio(ChildStdio::Null, ChildStdio::Null, ChildStdio::Null)
                    .with_kill_on_drop(use_disarm),
            )
            .await
            .unwrap();
        let pid = h.id() as i32;
        if use_disarm {
            h.disarm();
        }
        drop(h);
        tokio::time::sleep(Duration::from_millis(40)).await;
        let alive = is_pid_live_non_zombie(pid);
        cleanup_pgid(pid);
        assert!(alive, "expected pid {pid} to survive drop (use_disarm={use_disarm})");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn host_child_spawner_env_scrub_and_path_expansion() {
    // Re-exec in an isolated child process so we never call `std::env::set_var` concurrently
    // with sibling test threads.
    if std::env::var("IMP_W4_ENV_SCRUB_INNER").as_deref() != Ok("1") {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let repo = tmp.path().join("repo");
        let state_home = tmp.path().join("xdg_state");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(state_home.join("impromptu")).unwrap();

        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "host_child_spawner_env_scrub_and_path_expansion",
                "--nocapture",
            ])
            .env_remove("XML_OUTPUT_FILE")
            .env_remove("TESTBRIDGE_TEST_ONLY")
            .env("IMP_W4_ENV_SCRUB_INNER", "1")
            .env("OPENAI_API_KEY", "sk-scrub-me")
            .env("IMP_W4_ALLOW_TOKEN", "allow-star")
            .env("IMP_W4_Q1_KEY", "allow-qmark")
            .env("IMP_W4_Q12_KEY", "drop-qmark")
            .env("IMP_W4_DROP_SECRET", "drop-me")
            .env("IMP_STORE_ADMIN_TOKEN", "never-pass-admin")
            .env("IMP_STORE_AUTH_TOKEN", "never-pass-auth")
            .env("IMP_W4_PLAIN", "keep-plain")
            .env("IMP_W4_REMOVE_ME", "remove-me")
            .env("IMP_W4_OVERRIDE_ME", "old-val")
            .env("IMP_W4_PATH_VAR", "sub/dir")
            .env("HOME", &home)
            .env("IMP_REPO_ROOT", &repo)
            .env("XDG_STATE_HOME", &state_home)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "inner subprocess failed ({}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let parse_env = |bytes: &[u8]| -> BTreeMap<String, String> {
        bytes
            .split(|&b| b == 0)
            .filter(|entry| !entry.is_empty())
            .filter_map(|entry| {
                let s = std::str::from_utf8(entry).ok()?;
                let (k, v) = s.split_once('=')?;
                Some((k.to_string(), v.to_string()))
            })
            .collect()
    };

    let spawner = HostChildSpawner::new();

    // 1. Default scrub + wildcard passthrough + env_remove + explicit env override.
    let out = spawner
        .run(
            &ChildSpec::new("/usr/bin/env")
                .with_arg("-0")
                .with_env_passthrough([
                    "IMP_W4_ALLOW_*",
                    "IMP_W4_Q?_KEY",
                    "IMP_STORE_ADMIN_TOKEN",
                ])
                .with_env_remove("IMP_W4_REMOVE_ME")
                .with_env_remove("IMP_W4_OVERRIDE_ME")
                .with_env("IMP_W4_OVERRIDE_ME", "new-val")
                .with_env("IMP_W4_ADDED", "added-val"),
            None,
        )
        .await
        .unwrap();
    assert!(out.success());
    let env = parse_env(&out.stdout);
    assert!(!env.contains_key("OPENAI_API_KEY"));
    assert!(!env.contains_key("IMP_W4_DROP_SECRET"));
    assert!(!env.contains_key("IMP_W4_Q12_KEY"));
    assert!(!env.contains_key("IMP_STORE_ADMIN_TOKEN"));
    assert!(!env.contains_key("IMP_STORE_AUTH_TOKEN"));
    assert!(!env.contains_key("IMP_W4_REMOVE_ME"));
    assert_eq!(env.get("IMP_W4_ALLOW_TOKEN").map(String::as_str), Some("allow-star"));
    assert_eq!(env.get("IMP_W4_Q1_KEY").map(String::as_str), Some("allow-qmark"));
    assert_eq!(env.get("IMP_W4_PLAIN").map(String::as_str), Some("keep-plain"));
    assert_eq!(env.get("IMP_W4_OVERRIDE_ME").map(String::as_str), Some("new-val"));
    assert_eq!(env.get("IMP_W4_ADDED").map(String::as_str), Some("added-val"));

    // 2. Non-passthrough denylist wins even under `"*"`.
    let star_out = spawner
        .run(
            &ChildSpec::new("/usr/bin/env")
                .with_arg("-0")
                .with_env_passthrough(["*"]),
            None,
        )
        .await
        .unwrap();
    let star_env = parse_env(&star_out.stdout);
    assert_eq!(star_env.get("OPENAI_API_KEY").map(String::as_str), Some("sk-scrub-me"));
    assert!(!star_env.contains_key("IMP_STORE_ADMIN_TOKEN"));
    assert!(!star_env.contains_key("IMP_STORE_AUTH_TOKEN"));

    // 3. `env_clear = true` starts strictly empty, then applies explicit `env`.
    let clear_out = spawner
        .run(
            &ChildSpec::new("/usr/bin/env")
                .with_arg("-0")
                .with_env_clear(true)
                .with_env("ONLY_ONE", "42"),
            None,
        )
        .await
        .unwrap();
    let clear_env = parse_env(&clear_out.stdout);
    assert_eq!(clear_env.len(), 1, "unexpected env: {clear_env:?}");
    assert_eq!(clear_env.get("ONLY_ONE").map(String::as_str), Some("42"));

    // 4. `scrub_env = false` preserves inherited sensitive vars.
    let noscrub_out = spawner
        .run(
            &ChildSpec::new("/usr/bin/env")
                .with_arg("-0")
                .with_scrub_env(false),
            None,
        )
        .await
        .unwrap();
    let noscrub_env = parse_env(&noscrub_out.stdout);
    assert_eq!(noscrub_env.get("IMP_W4_DROP_SECRET").map(String::as_str), Some("drop-me"));

    // 5. Env-name predicates.
    assert!(is_sensitive_env_var("MY_CREDENTIAL_FILE"));
    assert!(!is_sensitive_env_var("PATH"));
    assert!(should_scrub_env_var("IMP_STORE_AUTH_TOKEN", &["*".into()]));

    // 6. Self-contained `resolve_path_with_roots` + `FsConfigProvider::resolve_path` + bundle default.
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let repo = PathBuf::from(std::env::var("IMP_REPO_ROOT").unwrap());
    let state_dir = PathBuf::from(std::env::var("XDG_STATE_HOME").unwrap()).join("impromptu");
    assert_eq!(resolve_path("   "), None);
    assert_eq!(
        resolve_path("~/${IMP_W4_PATH_VAR}/file.toml"),
        Some(home.join("sub/dir/file.toml"))
    );
    assert_eq!(resolve_path("//pkg/a"), Some(repo.join("pkg/a")));
    let custom_root = home.join("override_repo");
    assert_eq!(
        resolve_path_with_roots("//pkg/a", &[("//", &custom_root)]),
        Some(custom_root.join("pkg/a"))
    );

    let mut paths = RuntimePaths::from_config_and_state(home.join("cfg.toml"), state_dir.clone());
    paths.repo_root = Some(custom_root.clone());
    let provider = FsConfigProvider::load_with_paths(paths).unwrap();
    assert_eq!(provider.resolve_path("//x/y"), Some(custom_root.join("x/y")));
    assert_eq!(provider.resolve_path("~/z"), Some(home.join("z")));

    let bundle_default = state_dir.join("imp.default.toml");
    let link = home.join("alias.toml");
    std::os::unix::fs::symlink(&bundle_default, &link).unwrap();
    assert!(is_bundle_default_config_path(&bundle_default, &[]));
    assert!(is_bundle_default_config_path(&link, &[]));
    assert!(!is_bundle_default_config_path(&state_dir.join("user.toml"), &[]));
    assert!(!is_bundle_default_config_path(&home.join("imp.default.toml"), &[]));
    assert!(is_bundle_default_config_path(
        &home.join("imp.default.toml"),
        &[home.join("imp.default.toml")]
    ));
}

#[test]
fn runtime_fs_io_atomic_save_paths_and_symlinks() {
    #[derive(Debug, Default, PartialEq, Deserialize)]
    struct UiSec {
        theme: String,
    }

    let tmp = TempDir::new().unwrap();

    // Atomic write modes, missing filename rejection, and temp-file cleanup on rename error.
    assert!(write_file_atomic(Path::new(""), b"x").is_err());
    assert!(write_file_atomic(Path::new("/"), b"x").is_err());

    let target = tmp.path().join("nested/cfg.toml");
    write_file_atomic(&target, b"a = 1\n").unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "a = 1\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644)).unwrap();
        write_file_atomic_mode(&target, b"a = 2\n", false).unwrap();
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o644);
        write_file_atomic_mode(&target, b"a = 3\n", true).unwrap();
        assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o600);
    }

    let dir_parent = tmp.path().join("cleanup");
    let dir_target = dir_parent.join("is_a_dir");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(write_file_atomic(&dir_target, b"boom").is_err());
    let leftovers: Vec<_> = fs::read_dir(&dir_parent)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, vec!["is_a_dir"]);

    // load_config_json, save_config_json (redaction restore + fail-closed corrupt disk), sections.
    assert_eq!(load_config_json(&tmp.path().join("missing.toml")).unwrap(), json!({}));
    let empty_cfg = tmp.path().join("empty.toml");
    fs::write(&empty_cfg, "   \n").unwrap();
    assert_eq!(load_config_json(&empty_cfg).unwrap(), json!({}));

    let jsonc_cfg = tmp.path().join("app.jsonc");
    fs::write(&jsonc_cfg, "// comment\n{ ui: { theme: 'dark', }, token: 's3cr3t' }\n").unwrap();
    let sec: UiSec = try_load_config_section(&jsonc_cfg, "ui").unwrap();
    assert_eq!(sec, UiSec { theme: "dark".into() });
    let dotted: String = try_load_config_section(&jsonc_cfg, "ui.theme").unwrap();
    assert_eq!(dotted, "dark");
    let absent: UiSec = try_load_config_section(&jsonc_cfg, "nope").unwrap();
    assert_eq!(absent, UiSec::default());
    let full: Value = try_load_config(&jsonc_cfg).unwrap();
    assert_eq!(full["token"], "s3cr3t");

    let saved = save_config_json(
        &jsonc_cfg,
        &json!({ "ui": { "theme": "light" }, "token": "[REDACTED]", "drop": null }),
        None,
    )
    .unwrap();
    assert_eq!(saved, json!({ "ui": { "theme": "light" }, "token": "s3cr3t" }));
    assert!(save_config_json(&jsonc_cfg, &json!({ "new_tok": "[REDACTED]" }), None).is_err());

    let corrupt = tmp.path().join("corrupt.toml");
    fs::write(&corrupt, "not = [valid\n").unwrap();
    assert!(save_config_json(&corrupt, &json!({ "ok": true }), None).is_err());
    assert_eq!(fs::read_to_string(&corrupt).unwrap(), "not = [valid\n");

    // fold_lex_path jail confinement, symlink escape, and 16-hop loop bound.
    let jail = tmp.path().join("jail");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(jail.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let canon_jail = fs::canonicalize(&jail).unwrap();
    assert_eq!(
        fold_lex_path(Path::new("sub/../sub/new.txt"), Some(&jail)).unwrap(),
        canon_jail.join("sub/new.txt")
    );
    assert!(fold_lex_path(Path::new("../outside"), Some(&jail)).is_err());
    assert!(fold_lex_path(Path::new("missing/../ok"), Some(&jail)).is_err());
    assert!(fold_lex_path(&outside.join("x"), Some(&jail)).is_err());
    assert_eq!(
        normalize_physical_path(&jail.join("sub/future/file.toml")),
        canon_jail.join("sub/future/file.toml")
    );
    #[cfg(unix)]
    {
        let esc = jail.join("esc");
        std::os::unix::fs::symlink(&outside, &esc).unwrap();
        assert!(fold_lex_path(Path::new("esc/secret"), Some(&jail)).is_err());

        let dangling = tmp.path().join("dangling");
        std::os::unix::fs::symlink("no_such_target", &dangling).unwrap();
        assert_eq!(
            resolve_symlink_target(&dangling).unwrap(),
            tmp.path().join("no_such_target")
        );

        let loop_a = tmp.path().join("loop_a");
        let loop_b = tmp.path().join("loop_b");
        std::os::unix::fs::symlink(&loop_b, &loop_a).unwrap();
        std::os::unix::fs::symlink(&loop_a, &loop_b).unwrap();
        assert!(resolve_symlink_target(&loop_a)
            .unwrap_err()
            .contains("too many symlink levels"));
    }

    // Sibling DB paths, merge_config_overlay, and is_child_agent_process.
    assert_eq!(
        traces_db_path_for_store(Path::new("/var/imp/store.db")),
        PathBuf::from("/var/imp/traces.db")
    );
    assert_eq!(
        sibling_db_path_for_store(Path::new("store.db"), "aux.db"),
        PathBuf::from("aux.db")
    );
    let mut base = json!({ "a": { "x": 1, "y": 2 }, "list": [1] });
    merge_config_overlay(&mut base, json!({ "a": { "y": 9 }, "list": [2, 3] }));
    assert_eq!(base, json!({ "a": { "x": 1, "y": 9 }, "list": [2, 3] }));
    let mut trusted = BTreeMap::new();
    trusted.insert("spawn_id".into(), json!("sp-1"));
    assert!(is_child_agent_process(&trusted));
}

#[test]
fn runtime_config_watch_debounce_error_dedup_and_missing() {
    use std::time::Duration;

    let tmp = TempDir::new().unwrap();
    let f1 = tmp.path().join("a.txt");
    let f2 = tmp.path().join("b.txt");
    assert_eq!(combine_stat_keys(&[f1.clone(), f2.clone()]), None);
    fs::write(&f1, "10").unwrap();
    fs::write(&f2, "2000").unwrap();
    assert!(file_stat_key(&f1).is_some());
    assert_ne!(
        combine_stat_keys(&[f1.clone(), f2.clone()]),
        combine_stat_keys(&[f2.clone(), f1.clone()])
    );

    let events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let ev_sink = Arc::clone(&events);
    let watch = ConfigWatch::from_file(f1.clone(), 0i64, |p| {
        let raw = fs::read_to_string(p).map_err(|e| e.to_string())?;
        raw.trim().parse::<i64>().map_err(|e| format!("bad int: {e}"))
    })
    .with_debounce(Duration::from_secs(60))
    .with_on_event(move |ev| {
        let tag = match ev {
            WatchEvent::Reloaded(v) => format!("reloaded:{v}"),
            WatchEvent::Error(_) => "error".into(),
            WatchEvent::Missing => "missing".into(),
        };
        lock_or_recover(&ev_sink).push(tag);
    });

    // Initial load does not emit Reloaded.
    assert_eq!(*watch.get(), 10);
    assert!(lock_or_recover(&events).is_empty());

    // Within debounce window, `get()` stays cached; `refresh_now()` reloads.
    fs::write(&f1, "420").unwrap();
    assert_eq!(*watch.get(), 10);
    assert_eq!(*watch.refresh_now(), 420);

    // Invalid content retains last-known-good and emits Error once per distinct stat key.
    fs::write(&f1, "not-a-number").unwrap();
    assert_eq!(*watch.refresh_now(), 420);
    assert_eq!(*watch.refresh_now(), 420);

    // Missing file retains last-known-good and emits Missing once.
    fs::remove_file(&f1).unwrap();
    assert_eq!(*watch.refresh_now(), 420);
    assert_eq!(*watch.refresh_now(), 420);

    // Recovery emits Reloaded.
    fs::write(&f1, "9999").unwrap();
    assert_eq!(*watch.refresh_now(), 9999);
    assert_eq!(
        *lock_or_recover(&events),
        vec!["reloaded:420", "error", "missing", "reloaded:9999"]
    );

    let fixed = ConfigWatch::static_value(7usize);
    assert_eq!(*fixed.get(), 7);
    assert_eq!(*fixed.refresh_now(), 7);
}

#[test]
fn runtime_stack_and_plugin_fs_end_to_end() {
    let tmp = TempDir::new().unwrap();
    assert!(stack::validate_stack_label("base-1_ok").is_ok());
    assert!(stack::validate_stack_label("Bad").is_err());
    assert!(stack::validate_stack_entries(&[
        stack::StackEntry::on_disk("dup", tmp.path().join("a")),
        stack::StackEntry::on_disk("dup", tmp.path().join("b")),
    ])
    .is_err());

    let parsed = stack::parse_stack_entries(
        &json!({ "stack": [{ "label": "local", "path": "./layer" }] }),
        Some(tmp.path()),
    )
    .unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].label, "local");

    let base = tmp.path().join("base");
    let org = tmp.path().join("org");
    write_test_file(
        &base.join("config.toml"),
        "timeout = 30\n[ui]\ntheme = \"light\"\nfont = \"mono\"\n",
    );
    write_test_file(
        &base.join("plugins/alpha/plugin.toml"),
        "name = \"alpha\"\ncmd = [\"impromptu-alpha\"]\n",
    );
    write_test_file(
        &base.join("plugins/alpha/skills/demo/SKILL.md"),
        "# Demo skill\n",
    );
    write_test_file(&base.join("plugins/helper-skill/SKILL.md"), "# Skill\n");
    write_test_file(&org.join("config.toml"), "[ui]\ntheme = \"dark\"\n");
    write_test_file(&org.join("plugins/alpha/plugin.toml"), "name = \"alpha\"\n");
    write_test_file(&org.join("plugins/org-theme/ui/theme.css"), ":root {}\n");

    let entries = [
        stack::StackEntry::embedded("core-emb", Some("r0".into())),
        stack::StackEntry::on_disk("base", &base),
        stack::StackEntry::on_disk("org", &org),
    ];
    let embedded = [stack::EmbeddedBaseManifest {
        name: "beta".into(),
        manifest_toml: "name = \"beta\"\n",
        base_rev: Some("r0".into()),
    }];
    let resolved = stack::resolve_stack(&entries, &embedded).unwrap();
    assert_eq!(resolved.config["timeout"], 30);
    assert_eq!(resolved.config["ui"]["theme"], "dark");
    assert_eq!(resolved.config["ui"]["font"], "mono");
    let alpha = &resolved.plugins["alpha"];
    assert_eq!(alpha.provenance.winning_label, "org");
    assert_eq!(alpha.provenance.shadowed_labels, vec!["base"]);
    assert_eq!(resolved.plugins["helper-skill"].kind, stack::InferredPluginKind::Skill);
    assert_eq!(resolved.plugins["org-theme"].kind, stack::InferredPluginKind::Theme);
    assert_eq!(resolved.plugins["beta"].provenance.winning_label, "core-emb");

    // TS cache key & asset passthrough / traversal rejection.
    assert_eq!(stack::ts_cache_key("const x = 1;"), stack::ts_cache_key("const x = 1;"));
    assert_ne!(stack::ts_cache_key("const x = 1;"), stack::ts_cache_key("const x = 2;"));
    let cache_dir = tmp.path().join("cache");
    let js_file = tmp.path().join("mod.js");
    fs::write(&js_file, "export const x = 1;\n").unwrap();
    assert_eq!(
        stack::strip_typescript_cached(&js_file, &cache_dir, None).unwrap(),
        js_file
    );
    assert!(stack::strip_typescript_cached(Path::new("../escape.ts"), &cache_dir, None).is_err());
    assert!(stack::strip_typescript_cached(&tmp.path().join("bad.txt"), &cache_dir, None).is_err());

    // plugin_fs loaders: colocated skill discovery, path/cwd escape rejection, tolerant discovery.
    let no_cfg = tmp.path().join("nonexistent-config.toml");
    let alpha_dir = base.join("plugins/alpha");
    let spec = plugin_fs::validate_and_load_plugin_path(
        &alpha_dir.to_string_lossy(),
        Some(&no_cfg),
    )
    .unwrap();
    assert_eq!(spec.name, "alpha");
    assert_eq!(spec.skill_paths.len(), 1);
    assert!(spec.skill_paths[0].ends_with("skills/demo/SKILL.md"));
    assert!(plugin_fs::validate_and_load_plugin_path("", Some(&no_cfg)).is_err());
    assert!(plugin_fs::validate_and_load_plugin_path("a\0b", Some(&no_cfg)).is_err());

    let bad_dir = tmp.path().join("bad_plugin");
    write_test_file(
        &bad_dir.join("plugin.toml"),
        "name = \"bad\"\ncwd = \"../escape\"\n",
    );
    assert!(plugin_fs::validate_and_load_plugin_path(
        &bad_dir.to_string_lossy(),
        Some(&no_cfg),
    )
    .is_err());

    let (specs, issues) = plugin_fs::load_specs_from_paths_tolerant(
        &[
            alpha_dir.clone(),
            alpha_dir.clone(),
            tmp.path().join("missing_plugin"),
            bad_dir,
        ],
        Some(&no_cfg),
    );
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "alpha");
    assert_eq!(issues.len(), 2);
    assert_eq!(issues[0].code, "plugin_manifest_missing");
    assert_eq!(issues[1].code, "plugin_manifest_invalid");

    let from_roots = plugin_fs::load_plugins_from_roots(&[alpha_dir]).unwrap();
    assert_eq!(from_roots.len(), 1);
    write_test_file(&base.join("packages/alpha/plugin.toml"), "name = \"alpha\"\n");
    assert_eq!(
        plugin_fs::find_builtin_plugin_dir_in("alpha", None, Some(&base)),
        Some(base.join("packages/alpha"))
    );

    // `discover_stack_plugins_tolerant` surfaces invalid `[plugins]` config instead of swallowing it.
    let bad_cfg = tmp.path().join("bad_cfg.toml");
    fs::write(&bad_cfg, "[plugins]\nalpha = \"not-a-table\"\n").unwrap();
    let (res_stack, report) =
        plugin_fs::discover_stack_plugins_tolerant(&entries, &embedded, Some(&bad_cfg)).unwrap();
    assert!(report.issues.iter().any(|i| i.code == "plugins_config_invalid"));
    let prov = plugin_fs::stack_provenance_map(&res_stack);
    assert_eq!(prov["alpha"].winning_label, "org");
    assert!(report.plugins.iter().any(|(s, _, lbl)| s.name == "alpha" && lbl == "org"));
    assert!(report.plugins.iter().any(|(s, _, lbl)| s.name == "beta" && lbl == "core-emb"));
}

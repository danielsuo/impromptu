//! Feature-toggle & plugin-disable modularity regression tests (`post-090805`).

use impromptu::{resolve_effective_oop_specs, AgentServices, AgentServicesInitOpts};
use impromptu_host::plugin::{CapabilitySet, PluginSpec};
use impromptu_services::check_plugin_contracts_with_producers;
use std::collections::BTreeSet;
use std::path::PathBuf;

fn dummy_spec(name: &str) -> PluginSpec {
    PluginSpec {
        name: name.to_string(),
        root_dir: PathBuf::from(format!("/tmp/{name}")),
        allowed: CapabilitySet::default(),
        ..Default::default()
    }
}

#[test]
fn disabling_models_and_extra_plugins_in_config_prevents_reinjection() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_path = tmp.path().join("store.db");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[store]
path = "{}"

[models]
default = "test-model"

[plugins]
paths = []

[plugins.models]
enabled = false

[plugins.quota_guard]
enabled = false

[plugins.fs]
enabled = false

[plugins.tags]
enabled = false

[plugins.cron]
enabled = false
"#,
            store_path.display()
        ),
    )
    .expect("write config.toml");

    let opts = AgentServicesInitOpts {
        cfg_path: Some(cfg_path),
        store_override: Some(store_path),
        open_store: false,
        builtin_plugin_roots: Vec::new(),
        ..Default::default()
    };
    let services = AgentServices::init(opts).expect("AgentServices::init must succeed");

    let extra = vec![
        dummy_spec("fs"),
        dummy_spec("tags"),
        dummy_spec("cron"),
        dummy_spec("shell"),
    ];
    let effective = resolve_effective_oop_specs(&services, extra, false, true);
    let names: BTreeSet<&str> = effective.iter().map(|s| s.name.as_str()).collect();

    assert!(
        !names.contains("models"),
        "explicitly disabled models plugin must NOT be re-injected by fallback: {names:?}"
    );
    assert!(
        !names.contains("fs"),
        "explicitly disabled fs plugin must NOT be re-injected via extra_plugins: {names:?}"
    );
    assert!(
        !names.contains("tags"),
        "explicitly disabled tags plugin must NOT be re-injected via extra_plugins: {names:?}"
    );
    assert!(
        !names.contains("cron"),
        "explicitly disabled cron plugin must NOT be re-injected via extra_plugins: {names:?}"
    );
    assert!(
        names.contains("shell"),
        "enabled extra plugin 'shell' should remain active: {names:?}"
    );
}

#[test]
fn disabling_event_producer_plugin_degrades_with_warning_not_startup_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let consumer_dir = tmp.path().join("watcher_consumer");
    std::fs::create_dir_all(&consumer_dir).expect("mkdir");
    std::fs::write(
        consumer_dir.join("plugin.toml"),
        r#"
name = "watcher_consumer"
version = "0.1.0"
consumes = ["fs.changed"]
"#,
    )
    .expect("write plugin.toml");

    let mut spec = dummy_spec("watcher_consumer");
    spec.root_dir = consumer_dir;

    // Producer plugin (`fs`) is disabled/absent from active specs and built-in producers.
    let report = check_plugin_contracts_with_producers(&[spec], &[])
        .expect("missing producer for consumes topic must degrade with warning, not hard error");
    assert!(
        report.warnings.iter().any(|w| w.contains("fs.changed")),
        "expected startup warning for unmatched consumes topic 'fs.changed', got {:?}",
        report.warnings
    );
}

//! End-to-end behavioral tests for `imp`'s thin `packages/cos` startup, live
//! `config.reload`, and `disable_target_with_store` pause sweeps (`EC-7`).

use impromptu::pkg::{
    disable_target_with_store, install_package, InstallOpts, PkgPaths, ToggleOpts,
};
use impromptu::runtime::HostExecPlugins;
use impromptu::{
    recover_host_swarm_store, sync_cos_for_config, wire_store_agent_context, StoreWiringOpts,
};
use impromptu_core::pkg::runtime::{ExecPluginsConfig, RuntimeExecPlugins, TRUSTED_CONFIG_PATH};
use impromptu_core::plugin::DefaultRuntimeBridge;
use impromptu_core::state::{
    CommitMeta, CommitOp, CommitProvenance, StoreBackend, STORE_PRINCIPAL,
};
use impromptu_core::tool::ContextToolExt as _;
use impromptu_core::{Context, Event};
use impromptu_cos::{
    CosManagedTriggerMeta, CosTimerSpec, CosTimerStore, TimerKind, TimerStatus,
    COS_MANAGED_CONFIG_KEY, TAG_COS_MANAGED, TAG_STATUS_PAUSED,
};
use impromptu_automations::trigger::{
    decode_trigger_node, encode_trigger_body, trigger_node_id, CronJobConfig, ListenerKind,
    TriggerStatus, CRON_TRIGGER_KIND,
};
use impromptu_store::{Caller, MemoryBackend, Store};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

fn seed_canonical_cos_trigger(store: &Store, pkg: &str, suffix: &str) -> String {
    let name = format!("cos.proj.{pkg}.{suffix}");
    let id = trigger_node_id("default", &name);
    let mut meta = CosManagedTriggerMeta::new(pkg);
    meta.binding_id = Some(format!("cos:binding:proj:{pkg}:{suffix}"));
    let job = CronJobConfig {
        name,
        tenant_id: Some("default".into()),
        source_kind: Some(ListenerKind::Schedule),
        source_config: BTreeMap::from([(
            COS_MANAGED_CONFIG_KEY.into(),
            serde_json::to_value(&meta).expect("meta json"),
        )]),
        status: Some(TriggerStatus::Active),
        every_secs: 60,
        cmd: None,
        prompt: None,
        ..Default::default()
    };
    let body = encode_trigger_body(&job).expect("encode trigger body");
    let caller = if store.hooks().is_some() {
        Caller::store()
    } else {
        Caller::new("agent:lead")
    };
    store
        .commit_with_meta(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some(id.clone()),
                tags: vec![
                    CRON_TRIGGER_KIND.into(),
                    "tenant:default".into(),
                    "source:schedule".into(),
                    "status:active".into(),
                    TAG_COS_MANAGED.into(),
                    format!("cos:pkg:{pkg}"),
                ],
                owner: caller.principal.clone(),
                body,
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Request),
                ..Default::default()
            },
        )
        .expect("seed cron_trigger");
    id
}

fn assert_decoded_status(store: &Store, id: &str, want: TriggerStatus, sleep_reason: Option<&str>) {
    let node = store.node_get(id).expect("read").expect("trigger exists");
    let decoded = decode_trigger_node(&node).expect("decode canonical cron_trigger");
    assert_eq!(decoded.status, want, "id={id} body={}", node.body);
    assert!(decoded.job.cmd.is_none());
    assert!(decoded.job.prompt.is_none());
    match want {
        TriggerStatus::Paused => {
            assert!(node.has_tag(TAG_STATUS_PAUSED), "tags={:?}", node.tags);
            assert!(!node.has_tag("status:active"), "tags={:?}", node.tags);
        }
        TriggerStatus::Active => {
            assert!(node.has_tag("status:active"), "tags={:?}", node.tags);
            assert!(!node.has_tag(TAG_STATUS_PAUSED), "tags={:?}", node.tags);
        }
    }
    if let Some(reason) = sleep_reason {
        assert_eq!(
            decoded
                .job
                .source_config
                .get(COS_MANAGED_CONFIG_KEY)
                .and_then(|v| v.get("sleep_reason"))
                .and_then(serde_json::Value::as_str),
            Some(reason)
        );
    }
}

fn write_contributor_pkg(dir: &Path, name: &str) {
    let skill_dir = dir.join("skill").join(name);
    fs::create_dir_all(&skill_dir).expect("mkdir skill");
    fs::write(
        dir.join("package.toml"),
        format!(
            r#"schema_version = 2
name = "{name}"
version = "0.1.0"
kind = "package"
namespace = "{name}"
description = "Test CoS contributor package."
license = "Apache-2.0"
min_imp_version = "0.0.1"

[[requires.entries]]
target = "protocol:cos@1"
optional = true

[[slots.skill]]
id = "{name}"
path = "skill/{name}/SKILL.md"
"#
        ),
    )
    .expect("package.toml");
    fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Fixture.\n---\n\n# {name}\n"),
    )
    .expect("SKILL.md");
    fs::write(
        dir.join("cos.toml"),
        format!(
            r#"schema_version = 1
provider = "{name}"

[[triggers]]
id = "ping"
title = "Ping"
listener_kind = "signal"
event_kinds = ["{name}.ping"]
dedupe_key_template = "{name}:{{seq}}"

[[loops]]
id = "watch"
title = "Watch"
cardinality = "singleton_per_scope"
default_enabled = false
entry = "check"
start_triggers = ["{name}.ping"]
acting_mode = "agent_self"
max_iterations = 2

[loops.budget]
tokens = 500
cost_micros = 500
steps = 2
agents = 0
global_repairs = 0
ttl_ms = 60000
max_depth = 0

[[loops.steps]]
kind = "probe"
id = "check"
tool = "{name}_status"
door = "read"
timeout_ms = 5000
allowed_next = []
allow_done = true
"#
        ),
    )
    .expect("cos.toml");
}

#[tokio::test]
async fn offline_disable_and_restart_pauses_cos_managed_triggers_on_sqlite() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db = tmp.path().join("store.db");
    let cfg = tmp.path().join("config.toml");

    // Boot 1: cos enabled, github and tasks enabled.
    fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[packages.cos]\nenabled = true\n",
            db.display()
        ),
    )
    .unwrap();
    let (gh_id, tk_id) = {
        let mut ctx = Context::default();
        ctx.set_trusted(TRUSTED_CONFIG_PATH, cfg.to_string_lossy().as_ref());
        let w = wire_store_agent_context(
            &mut ctx,
            Some(&cfg),
            None,
            Some("lead"),
            Some("lead"),
            StoreWiringOpts {
                cfg_path: Some(&cfg),
                principal: Some("lead"),
                role: Some("lead"),
                auto_shared_store: false,
                ..Default::default()
            },
        )
        .expect("boot 1");
        let st = recover_host_swarm_store(w.store.as_ref().expect("store"));
        let gh = seed_canonical_cos_trigger(&st, "github", "daily");
        let tk = seed_canonical_cos_trigger(&st, "tasks", "daily");
        let timers = CosTimerStore::new(Arc::new(st.clone()), "agent:lead");
        timers.ensure_table().unwrap();
        for (tid, pkg) in [("tm-gh", "github"), ("tm-tk", "tasks")] {
            timers
                .arm(
                    &CosTimerSpec {
                        timer_id: tid.into(),
                        scope_id: "proj".into(),
                        provider_pkg: pkg.into(),
                        run_id: format!("cos:run:proj:{pkg}:daily:1"),
                        epoch: 1,
                        step_seq: 1,
                        kind: TimerKind::GotoDelay,
                        due_at_ms: 1_000,
                    },
                    100,
                )
                .unwrap();
        }
        (gh, tk)
    };

    // Offline edit 1: disable contributor `github` via `[plugins.github]`, restart.
    fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[packages.cos]\nenabled = true\n\n[plugins.github]\nenabled = false\n",
            db.display()
        ),
    )
    .unwrap();
    {
        let mut ctx = Context::default();
        ctx.set_trusted(TRUSTED_CONFIG_PATH, cfg.to_string_lossy().as_ref());
        let w = wire_store_agent_context(
            &mut ctx,
            Some(&cfg),
            None,
            Some("lead"),
            Some("lead"),
            StoreWiringOpts {
                cfg_path: Some(&cfg),
                principal: Some("lead"),
                role: Some("lead"),
                auto_shared_store: false,
                ..Default::default()
            },
        )
        .expect("boot 2");
        let st = recover_host_swarm_store(w.store.as_ref().expect("store"));
        assert_decoded_status(&st, &gh_id, TriggerStatus::Paused, Some("provider_disabled"));
        assert_decoded_status(&st, &tk_id, TriggerStatus::Active, None);
        let timers = CosTimerStore::new(Arc::new(st), "agent:lead");
        assert_eq!(timers.get("tm-gh").unwrap().unwrap().status, TimerStatus::Paused);
        assert_eq!(timers.get("tm-tk").unwrap().unwrap().status, TimerStatus::Armed);
    }

    // Offline edit 2: disable `packages/cos` while stopped, restart -> ALL paused, 0 due timers.
    fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[packages.cos]\nenabled = false\n",
            db.display()
        ),
    )
    .unwrap();
    {
        let mut ctx = Context::default();
        ctx.set_trusted(TRUSTED_CONFIG_PATH, cfg.to_string_lossy().as_ref());
        let w = wire_store_agent_context(
            &mut ctx,
            Some(&cfg),
            None,
            Some("lead"),
            Some("lead"),
            StoreWiringOpts {
                cfg_path: Some(&cfg),
                principal: Some("lead"),
                role: Some("lead"),
                auto_shared_store: false,
                ..Default::default()
            },
        )
        .expect("boot 3");
        let st = recover_host_swarm_store(w.store.as_ref().expect("store"));
        assert_decoded_status(&st, &gh_id, TriggerStatus::Paused, Some("cos_disabled"));
        assert_decoded_status(&st, &tk_id, TriggerStatus::Paused, Some("cos_disabled"));
        let timers = CosTimerStore::new(Arc::new(st), "agent:lead");
        assert!(timers.claim_due(10_000, 10, true).unwrap().is_empty());
    }
}

#[tokio::test]
async fn online_config_reload_and_host_exec_hook_pause_triggers() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("config.toml");
    fs::write(&cfg, "[packages.cos]\nenabled = true\n").unwrap();

    let mut ctx = Context::default();
    ctx.set_trusted(TRUSTED_CONFIG_PATH, cfg.to_string_lossy().as_ref());
    let w = wire_store_agent_context(
        &mut ctx,
        Some(&cfg),
        None,
        Some("lead"),
        Some("lead"),
        StoreWiringOpts {
            cfg_path: Some(&cfg),
            principal: Some("lead"),
            role: Some("lead"),
            auto_shared_store: false,
            ephemeral_when_unconfigured: Some(impromptu_swarm::EphemeralStoreMode::Memory),
            ..Default::default()
        },
    )
    .expect("wire memory store");
    let st = recover_host_swarm_store(w.store.as_ref().expect("store"));
    let gh_id = seed_canonical_cos_trigger(&st, "github", "poll");
    let tk_id = seed_canonical_cos_trigger(&st, "tasks", "poll");

    // 1. Live `config.reload` event disables `github` while keeping `tasks` active.
    fs::write(
        &cfg,
        "[packages.cos]\nenabled = true\n\n[packages.github]\nenabled = false\n",
    )
    .unwrap();
    ctx.source(|sink, _| async move {
        sink.push(Event::new("config.reload", json!({})));
        sink.push(Event::new("shutdown", serde_json::Value::Null));
    });
    ctx.run().await.expect("run config.reload");
    assert_decoded_status(&st, &gh_id, TriggerStatus::Paused, Some("provider_disabled"));
    assert_decoded_status(&st, &tk_id, TriggerStatus::Active, None);

    // 2. Live `HostExecPlugins::reload_from_config` hook disables `cos` (protocol slot off).
    let st_for_hook = st.clone();
    let host_exec = HostExecPlugins::from_mounted(
        Vec::new(),
        ExecPluginsConfig::default(),
        Arc::new(DefaultRuntimeBridge),
    )
    .unwrap()
    .with_on_config_reload(Arc::new(move |p| {
        let _ = sync_cos_for_config(&st_for_hook, p, STORE_PRINCIPAL)?;
        Ok(())
    }));
    fs::write(
        &cfg,
        "[packages.cos]\nenabled = true\n[packages.cos.slots]\nprotocol = false\n",
    )
    .unwrap();
    let empty_cfgs = BTreeMap::new();
    let empty_groups = BTreeMap::new();
    host_exec
        .reload_from_config(Some(&cfg), &empty_cfgs, &empty_groups)
        .await
        .expect("reload_from_config");
    assert_decoded_status(&st, &gh_id, TriggerStatus::Paused, Some("cos_disabled"));
    assert_decoded_status(&st, &tk_id, TriggerStatus::Paused, Some("cos_disabled"));
}

#[tokio::test]
async fn installed_package_reconcile_tamper_isolation_and_disable_target_with_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("config.toml");
    fs::write(&cfg, "[packages.cos]\nenabled = true\n").unwrap();
    let paths = PkgPaths::resolve(Some(&cfg));

    let src_dir = tmp.path().join("src_notifier");
    write_contributor_pkg(&src_dir, "notifier");
    install_package(
        &paths,
        &InstallOpts {
            source: src_dir.display().to_string(),
            yes: true,
            local: true,
            ..Default::default()
        },
        None,
        None,
    )
    .await
    .expect("install notifier");

    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let backend: &dyn StoreBackend = &store;
    let sum1 = sync_cos_for_config(backend, Some(&cfg), STORE_PRINCIPAL).expect("sync 1");
    assert!(sum1.cos_enabled);
    assert!(sum1.diagnostics.is_empty(), "{:?}", sum1.diagnostics);
    assert_eq!(sum1.upserted_loops, 1);
    assert_eq!(sum1.upserted_triggers, 1);
    assert!(store
        .node_get("cos:loop_def:notifier:watch")
        .unwrap()
        .unwrap()
        .has_tag("status:pending_approval"));

    // Idempotent second sync: 0 writes.
    let sum2 = sync_cos_for_config(backend, Some(&cfg), STORE_PRINCIPAL).expect("sync 2");
    assert_eq!(sum2.writes_performed, 0);

    // Seed a managed trigger for `notifier`, then disable via `disable_target_with_store`.
    let trig_id = seed_canonical_cos_trigger(&store, "notifier", "watch");
    let (dry_rep, dry_sum) = disable_target_with_store(
        &paths,
        "notifier",
        &ToggleOpts {
            cascade: false,
            force: false,
            dry_run: true,
        },
        backend,
        STORE_PRINCIPAL,
    )
    .expect("dry run");
    assert!(dry_rep.dry_run);
    assert_eq!(dry_sum.writes_performed, 0);
    assert_decoded_status(&store, &trig_id, TriggerStatus::Active, None);

    let (rep, sum3) = disable_target_with_store(
        &paths,
        "notifier",
        &ToggleOpts {
            cascade: false,
            force: false,
            dry_run: false,
        },
        backend,
        STORE_PRINCIPAL,
    )
    .expect("disable notifier");
    assert!(!rep.enabled);
    assert_eq!(sum3.paused_triggers, vec![trig_id.clone()]);
    assert_decoded_status(&store, &trig_id, TriggerStatus::Paused, Some("provider_disabled"));
    assert!(store
        .node_get("cos:loop_def:notifier:watch")
        .unwrap()
        .unwrap()
        .has_tag("status:provider_disabled"));

    // Re-enable and tamper with installed cos.toml on disk -> fails closed with E_COS_SEAL_MISMATCH.
    impromptu::pkg::enable_target(
        &paths,
        "notifier",
        &ToggleOpts {
            cascade: false,
            force: false,
            dry_run: false,
        },
    )
    .expect("re-enable");
    fs::write(
        paths.package_dir("notifier").join("cos.toml"),
        "# tampered\n",
    )
    .unwrap();
    let sum4 = sync_cos_for_config(backend, Some(&cfg), STORE_PRINCIPAL).expect("sync tampered");
    assert_eq!(sum4.diagnostics.len(), 1);
    assert!(
        sum4.diagnostics[0].contains("E_COS_SEAL_MISMATCH"),
        "{:?}",
        sum4.diagnostics
    );
    assert_decoded_status(&store, &trig_id, TriggerStatus::Paused, Some("provider_invalid"));
}

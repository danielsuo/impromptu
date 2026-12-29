//! Behavioral verification of Store-free `HostPlacement` and `Spawn`'s `spawn.target.*`
//! target-URI rewrite + topology re-resolution seam (zero `impromptu_store` dependency).

use async_trait::async_trait;
use impromptu_core::{Context, Event, Func, Input, Output, Plugin};
use impromptu_swarm::host_placement::{
    evaluate_runner_task_eligibility, parse_execution_affinity, validate_human_principal_strict,
    ExecutionAffinity, OwnerExecutionReceiptVerifier, RunnerExecutionProfile, RunnerRejectionReason,
    TaskExecutionClaimCheck,
};
use impromptu_swarm::{
    validate_host_uri, AgentReloadArgs, AgentSpawnArgs, AgentStopArgs, BeforeSpawnPatch, ChildSpec,
    HostAffinity, HostPlacement, HostPlacementConfig, HostPlacementState, HostSpec, InprocOptions,
    PlacementError, PlacementRequest, PreferredUnavailablePolicy, RemoteHandle, RemoteTransport,
    Spawn, SpawnConfig, SpawnExtension, SpawnLimits, EVENT_SPAWN_BEFORE, EVENT_SPAWN_STARTED,
    HOST_PLACEMENT_NAME, INPROC_SCHEME, PROC_SCHEME, STATE_HOST_PLACEMENT,
    STATE_SPAWN_TARGET_PREFIX,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn write_exec_script(path: &Path, body: &str) {
    std::fs::write(path, body.as_bytes()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

struct RecordingRemote {
    schemes: &'static [&'static str],
    spawned: Mutex<Vec<(String, String)>>,
    stopped: Mutex<Vec<String>>,
    fail_next: AtomicBool,
    /// When true, return only the base host URI (without `/<principal>`) as `RemoteHandle.endpoint`.
    bare_host_endpoint: bool,
    delay: Duration,
}

impl RecordingRemote {
    fn new(schemes: &'static [&'static str]) -> Arc<Self> {
        Arc::new(Self {
            schemes,
            spawned: Mutex::new(Vec::new()),
            stopped: Mutex::new(Vec::new()),
            fail_next: AtomicBool::new(false),
            bare_host_endpoint: false,
            delay: Duration::ZERO,
        })
    }

    fn with_delay(schemes: &'static [&'static str], delay: Duration) -> Arc<Self> {
        Arc::new(Self {
            schemes,
            spawned: Mutex::new(Vec::new()),
            stopped: Mutex::new(Vec::new()),
            fail_next: AtomicBool::new(false),
            bare_host_endpoint: true,
            delay,
        })
    }
}

#[async_trait]
impl RemoteTransport for RecordingRemote {
    fn schemes(&self) -> &[&str] {
        self.schemes
    }

    async fn spawn(&self, _parent: &str, spec: &ChildSpec) -> Result<RemoteHandle, String> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err("injected remote launch failure".into());
        }
        self.spawned.lock().unwrap().push((spec.principal.clone(), spec.target.clone()));
        let endpoint = if self.bare_host_endpoint {
            spec.target
                .rsplit_once('/')
                .map(|(base, _)| base.to_string())
                .unwrap_or_else(|| spec.target.clone())
        } else {
            spec.target.clone()
        };
        Ok(RemoteHandle { endpoint, metadata: json!({}) })
    }

    async fn send(
        &self,
        _principal: &str,
        _handle: &RemoteHandle,
        _event: Event,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn stop(
        &self,
        principal: &str,
        _handle: &RemoteHandle,
        _grace: Duration,
    ) -> Result<(), String> {
        self.stopped.lock().unwrap().push(principal.to_string());
        Ok(())
    }
}

struct RecordingExtension {
    seen_targets: Mutex<Vec<String>>,
    rewrite_to: Mutex<Option<String>>,
    rollbacks: Mutex<Vec<(String, String)>>,
}

impl RecordingExtension {
    fn new(rewrite_to: Option<&str>) -> Arc<Self> {
        Arc::new(Self {
            seen_targets: Mutex::new(Vec::new()),
            rewrite_to: Mutex::new(rewrite_to.map(str::to_string)),
            rollbacks: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl SpawnExtension for RecordingExtension {
    async fn before_spawn(
        &self,
        _parent: &str,
        spec: &ChildSpec,
        _child_depth: u32,
        _is_reload: bool,
    ) -> Result<BeforeSpawnPatch, String> {
        self.seen_targets.lock().unwrap().push(spec.target.clone());
        let resolved_spec = self.rewrite_to.lock().unwrap().clone().map(|target| {
            let mut next = spec.clone();
            next.target = target;
            next
        });
        Ok(BeforeSpawnPatch { resolved_spec, ..Default::default() })
    }

    async fn rollback_failed_spawn(&self, _parent: &str, spec: &ChildSpec, error: &str) {
        self.rollbacks.lock().unwrap().push((spec.principal.clone(), error.to_string()));
    }
}

fn sample_hosts() -> Vec<HostSpec> {
    vec![
        HostSpec { id: "local".into(), uri: "proc://".into(), max_active: Some(1) },
        HostSpec { id: "host-b".into(), uri: "ssh://host-b".into(), max_active: None },
        HostSpec { id: "host-a".into(), uri: "ssh://host-a".into(), max_active: None },
        HostSpec { id: "gpu-1".into(), uri: "remote://gpu-1".into(), max_active: Some(1) },
    ]
}

fn placement_state(handle: &impromptu_swarm::SpawnHandle) -> HostPlacementState {
    handle
        .hook_state_get(STATE_HOST_PLACEMENT)
        .map(|v| serde_json::from_value(v).unwrap())
        .unwrap_or_default()
}

#[test]
fn validate_host_uri_and_config_fail_closed() {
    assert_eq!(validate_host_uri("proc://").unwrap(), "proc://");
    assert_eq!(validate_host_uri("proc://localhost").unwrap(), "proc://");
    assert_eq!(validate_host_uri("PROC://LOCALHOST/").unwrap(), "proc://");
    assert_eq!(validate_host_uri("SSH://HOST-A/").unwrap(), "ssh://host-a");
    assert_eq!(validate_host_uri("ssh://Alice@HOST-A:2222/pool/").unwrap(), "ssh://Alice@host-a:2222/pool");

    for bad_uri in [
        "",
        " proc://",
        "proc:// ",
        "proc:///",
        "proc://other-host",
        "proc://localhost/sub",
        "proc://?x=1",
        "not-a-uri",
        "1bad://host",
        "ssh://",
        "ssh://-bad",
        "ssh://host:0",
        "ssh://host:99999",
        "ssh://host name",
        "ssh://host?a=1",
        "ssh://host#frag",
        "ssh://host//pool",
        "ssh://host/../escape",
        "ssh://host/./dot",
        "inproc://",
        "inproc://local",
        "stdio://cat",
        "unix:///tmp/a.sock",
        "agent://w1",
        "human://alice",
        "store://default",
        "ui://dash",
    ] {
        assert!(validate_host_uri(bad_uri).is_err(), "expected error for host URI {bad_uri:?}");
    }

    let invalid_configs = vec![
        ("null when enabled default", Value::Null),
        ("empty hosts when enabled", json!({})),
        ("unknown top-level key", json!({"hosts": [{"id": "a", "uri": "proc://"}], "extra": 1})),
        ("unknown host key", json!({"hosts": [{"id": "a", "uri": "proc://", "bogus": true}]})),
        (
            "unknown affinity key",
            json!({
                "hosts": [{"id": "a", "uri": "proc://"}],
                "affinity": [{"tag": "rust", "hosts": ["a"], "tags": ["x"]}]
            }),
        ),
        ("zero default cap", json!({"max_active_per_host": 0, "hosts": [{"id": "a", "uri": "proc://"}]})),
        ("zero host cap", json!({"hosts": [{"id": "a", "uri": "proc://", "max_active": 0}]})),
        (
            "invalid unavailable policy",
            json!({"when_preferred_unavailable": "ignore", "hosts": [{"id": "a", "uri": "proc://"}]}),
        ),
        (
            "duplicate host id",
            json!({"hosts": [{"id": "a", "uri": "proc://"}, {"id": "a", "uri": "ssh://b"}]}),
        ),
        (
            "duplicate canonical proc uri",
            json!({"hosts": [{"id": "a", "uri": "proc://"}, {"id": "b", "uri": "proc://localhost/"}]}),
        ),
        (
            "duplicate canonical remote uri",
            json!({"hosts": [{"id": "a", "uri": "ssh://Host-A"}, {"id": "b", "uri": "SSH://host-a/"}]}),
        ),
        ("whitespace host id", json!({"hosts": [{"id": " a", "uri": "proc://"}]})),
        ("bad host id", json!({"hosts": [{"id": "-bad", "uri": "proc://"}]})),
        (
            "empty affinity selector",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"hosts": ["a"]}]}),
        ),
        (
            "empty affinity hosts",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"tag": "rust", "hosts": []}]}),
        ),
        (
            "unknown affinity host ref",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"tag": "rust", "hosts": ["missing"]}]}),
        ),
        (
            "duplicate affinity host ref",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"tag": "rust", "hosts": ["a", "a"]}]}),
        ),
        (
            "blank channel",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"channel": "  ", "hosts": ["a"]}]}),
        ),
        (
            "whitespace tag",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"tag": "a b", "hosts": ["a"]}]}),
        ),
        (
            "bare wildcard model",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"model": "*", "hosts": ["a"]}]}),
        ),
        (
            "embedded wildcard model",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"model": "m*1", "hosts": ["a"]}]}),
        ),
        (
            "double wildcard model",
            json!({"hosts": [{"id": "a", "uri": "proc://"}], "affinity": [{"model": "m**", "hosts": ["a"]}]}),
        ),
        (
            "malformed uri even when disabled",
            json!({"enabled": false, "hosts": [{"id": "a", "uri": "bad"}]}),
        ),
        ("zero cap even when disabled", json!({"enabled": false, "max_active_per_host": 0})),
    ];
    for (label, cfg) in invalid_configs {
        assert!(
            HostPlacement::from_config_value(&cfg).is_err(),
            "expected config rejection for: {label}"
        );
    }

    // Disabled config with empty hosts is valid so operators can write `enabled = false`.
    let disabled = HostPlacement::from_config_value(&json!({"enabled": false})).unwrap();
    assert_eq!(disabled.name(), HOST_PLACEMENT_NAME);
    assert!(!disabled.config().enabled);
    assert_eq!(
        disabled.select(&PlacementRequest { principal: "w1", ..Default::default() }, &HostPlacementState::default()),
        Err(PlacementError::NoHostsConfigured)
    );
}

#[test]
fn affinity_specificity_and_deterministic_tie_break() {
    let hp = HostPlacement::new(HostPlacementConfig {
        enabled: true,
        max_active_per_host: 2,
        when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
        hosts: sample_hosts(),
        affinity: vec![
            HostAffinity {
                channel: Some("eng".into()),
                hosts: vec!["host-b".into(), "host-a".into()],
                ..Default::default()
            },
            HostAffinity {
                tag: Some("rust".into()),
                hosts: vec!["host-a".into()],
                ..Default::default()
            },
            HostAffinity {
                model: Some("fast-*".into()),
                hosts: vec!["host-b".into()],
                ..Default::default()
            },
            HostAffinity {
                model: Some("fast-pro-*".into()),
                hosts: vec!["host-a".into()],
                ..Default::default()
            },
            HostAffinity {
                model: Some("fast-pro-1".into()),
                hosts: vec!["local".into()],
                ..Default::default()
            },
            HostAffinity {
                channel: Some("eng".into()),
                tag: Some("gpu".into()),
                hosts: vec!["gpu-1".into()],
                ..Default::default()
            },
            HostAffinity {
                channel: Some("eng".into()),
                tag: Some("gpu".into()),
                model: Some("fast-pro-1".into()),
                hosts: vec!["local".into()],
            },
        ],
    })
    .unwrap();

    let empty = BTreeMap::new();

    // No affinity match: least-loaded across all hosts, lexicographic host_id tie-break ("gpu-1").
    let d = hp
        .select_with_counts(&PlacementRequest { principal: "w0", ..Default::default() }, &empty)
        .unwrap();
    assert_eq!(d.host_id, "gpu-1");
    assert_eq!(d.target, "remote://gpu-1/w0");
    assert!(!d.fallback_used);

    // Equal-specificity (1 exact dim each): earliest declared entry (`channel = "eng"`) wins over
    // `tag = "rust"`, and tie-breaks within preferred list by declaration order ("host-b" first).
    let rust = vec!["RUST".to_string()];
    let d = hp
        .select_with_counts(
            &PlacementRequest {
                principal: "w1",
                channel: Some("ENG"),
                tags: &rust,
                model: None,
            },
            &empty,
        )
        .unwrap();
    assert_eq!(d.host_id, "host-b");
    assert_eq!(d.target, "ssh://host-b/w1");

    // Once host-b has 1 active, least-loaded within preferred pool picks host-a.
    let mut counts = BTreeMap::from([("host-b".to_string(), 1)]);
    let d = hp
        .select_with_counts(
            &PlacementRequest {
                principal: "w2",
                channel: Some("eng"),
                tags: &[],
                model: None,
            },
            &counts,
        )
        .unwrap();
    assert_eq!(d.host_id, "host-a");

    // Once both have 1 active (cap 2), preference order breaks tie back to host-b.
    counts.insert("host-a".into(), 1);
    let d = hp
        .select_with_counts(
            &PlacementRequest {
                principal: "w3",
                channel: Some("eng"),
                tags: &[],
                model: None,
            },
            &counts,
        )
        .unwrap();
    assert_eq!(d.host_id, "host-b");

    // Model specificity: exact > longer prefix > shorter prefix.
    assert_eq!(
        hp.select_with_counts(
            &PlacementRequest { principal: "w4", model: Some("fast-lite"), ..Default::default() },
            &empty,
        )
        .unwrap()
        .host_id,
        "host-b"
    );
    assert_eq!(
        hp.select_with_counts(
            &PlacementRequest { principal: "w5", model: Some("fast-pro-2"), ..Default::default() },
            &empty,
        )
        .unwrap()
        .host_id,
        "host-a"
    );
    let exact = hp
        .select_with_counts(
            &PlacementRequest { principal: "w6", model: Some("FAST-PRO-1"), ..Default::default() },
            &empty,
        )
        .unwrap();
    assert_eq!(exact.host_id, "local");
    assert_eq!(exact.target, "proc://w6");

    // 2-dim beats 1-dim; 3-dim beats 2-dim.
    let gpu = vec!["gpu".to_string()];
    assert_eq!(
        hp.select_with_counts(
            &PlacementRequest {
                principal: "w7",
                channel: Some("eng"),
                tags: &gpu,
                model: None,
            },
            &empty,
        )
        .unwrap()
        .host_id,
        "gpu-1"
    );
    assert_eq!(
        hp.select_with_counts(
            &PlacementRequest {
                principal: "w8",
                channel: Some("eng"),
                tags: &gpu,
                model: Some("fast-pro-1"),
            },
            &empty,
        )
        .unwrap()
        .host_id,
        "local"
    );

    // Path-segment boundary matching prevents prefix collision ("host-a" != "host-ab").
    assert_eq!(hp.host_id_for_target("ssh://host-a/w1"), Some("host-a"));
    assert_eq!(hp.host_id_for_target("ssh://HOST-A"), Some("host-a"));
    assert_eq!(hp.host_id_for_target("ssh://host-ab/w1"), None);
    assert_eq!(hp.host_id_for_target("proc://w1"), Some("local"));
    assert_eq!(hp.host_id_for_target("proc://localhost/w1"), Some("local"));
}

#[test]
fn refuse_vs_least_loaded_fallback_and_all_full_fail_closed() {
    let base_cfg = |policy| HostPlacementConfig {
        enabled: true,
        max_active_per_host: 1,
        when_preferred_unavailable: policy,
        hosts: vec![
            HostSpec { id: "pref".into(), uri: "ssh://pref".into(), max_active: Some(1) },
            HostSpec { id: "spill-b".into(), uri: "ssh://spill-b".into(), max_active: Some(2) },
            HostSpec { id: "spill-a".into(), uri: "ssh://spill-a".into(), max_active: Some(2) },
        ],
        affinity: vec![HostAffinity {
            tag: Some("special".into()),
            hosts: vec!["pref".into()],
            ..Default::default()
        }],
    };
    let tags = vec!["special".to_string()];
    let req = PlacementRequest { principal: "w2", tags: &tags, ..Default::default() };

    let mut counts = BTreeMap::from([("pref".to_string(), 1)]);
    let refuse = HostPlacement::new(base_cfg(PreferredUnavailablePolicy::Refuse)).unwrap();
    assert_eq!(
        refuse.select_with_counts(&req, &counts),
        Err(PlacementError::PreferredHostsAtCapacity { preferred: vec!["pref".into()] })
    );

    let spill = HostPlacement::new(base_cfg(PreferredUnavailablePolicy::LeastLoaded)).unwrap();
    let d = spill.select_with_counts(&req, &counts).unwrap();
    assert_eq!(d.host_id, "spill-a");
    assert!(d.fallback_used);

    counts.insert("spill-a".into(), 1);
    let d = spill.select_with_counts(&req, &counts).unwrap();
    assert_eq!(d.host_id, "spill-b");
    assert!(d.fallback_used);

    // Never falls back to an over-cap host even with `least_loaded`.
    counts.insert("spill-a".into(), 2);
    counts.insert("spill-b".into(), 2);
    assert_eq!(
        spill.select_with_counts(&req, &counts),
        Err(PlacementError::AllHostsAtCapacity { checked: 3 })
    );
}

#[test]
fn from_config_path_honors_opt_in_disable_and_role_overrides() {
    let dir = tempfile::tempdir().unwrap();

    // Absent section -> Ok(None).
    let absent = dir.path().join("absent.toml");
    std::fs::write(&absent, "[spawn]\ndefault_scheme = \"proc\"\n").unwrap();
    assert!(HostPlacement::from_config_path(Some(&absent)).unwrap().is_none());
    assert!(HostPlacement::from_config_path(None).unwrap().is_none());

    // Enabled globally, disabled for worker role.
    let cfg_path = dir.path().join("multi.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.host_placement]
enabled = true
max_active_per_host = 3
when_preferred_unavailable = "least_loaded"

[[plugins.host_placement.hosts]]
id = "local"
uri = "proc://"
max_active = 1

[[plugins.host_placement.hosts]]
id = "node-a"
uri = "ssh://node-a"

[[plugins.host_placement.affinity]]
channel = "core"
tag = "rust"
hosts = ["node-a"]

[roles.worker.plugins.host_placement]
enabled = false
"#,
    )
    .unwrap();
    let lead_hp = HostPlacement::from_config_path_for_role(Some(&cfg_path), Some("lead"))
        .unwrap()
        .expect("lead should enable host_placement");
    assert_eq!(lead_hp.config().max_active_per_host, 3);
    assert_eq!(
        lead_hp.config().when_preferred_unavailable,
        PreferredUnavailablePolicy::LeastLoaded
    );
    assert!(
        HostPlacement::from_config_path_for_role(Some(&cfg_path), Some("worker"))
            .unwrap()
            .is_none()
    );

    // Non-table top-level `[host_placement]` fails closed.
    let bad_top = dir.path().join("bad_top.toml");
    std::fs::write(&bad_top, "host_placement = \"nope\"\n").unwrap();
    assert!(HostPlacement::from_config_path(Some(&bad_top)).is_err());

    // Explicit `enabled = false` with malformed field still fails closed.
    let bad_disabled = dir.path().join("bad_disabled.toml");
    std::fs::write(
        &bad_disabled,
        "[plugins.host_placement]\nenabled = false\nunknown_field = true\n",
    )
    .unwrap();
    assert!(HostPlacement::from_config_path(Some(&bad_disabled)).is_err());

    // `[plugins].disabled` overrides top-level `[host_placement]` opt-in.
    let top_disabled = dir.path().join("top_disabled.toml");
    std::fs::write(
        &top_disabled,
        "[plugins]\ndisabled = [\"host_placement\"]\n\n[[host_placement.hosts]]\nid = \"local\"\nuri = \"proc://\"\n",
    )
    .unwrap();
    assert!(HostPlacement::from_config_path(Some(&top_disabled)).unwrap().is_none());
}

#[tokio::test]
async fn spawn_rewrites_target_reresolves_topology_and_notifies_downstream_hooks() {
    let dir = tempfile::tempdir().unwrap();
    let fake_bin = dir.path().join("fake-imp.sh");
    write_exec_script(&fake_bin, "#!/bin/sh\nsleep 30\n");

    let remote = RecordingRemote::new(&["remote"]);
    let ext = RecordingExtension::new(None);
    let hp = HostPlacement::new(HostPlacementConfig {
        enabled: true,
        max_active_per_host: 1,
        when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
        hosts: vec![
            HostSpec { id: "local".into(), uri: "proc://".into(), max_active: Some(1) },
            HostSpec { id: "r1".into(), uri: "remote://node-1".into(), max_active: Some(1) },
        ],
        affinity: vec![
            HostAffinity { tag: Some("remote".into()), hosts: vec!["r1".into()], ..Default::default() },
            HostAffinity { tag: Some("local".into()), hosts: vec!["local".into()], ..Default::default() },
        ],
    })
    .unwrap();

    // Downstream priority-0 hook (mirrors a remote transport's spawn.before validator).
    let observed_before = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let obs_b = Arc::clone(&observed_before);
    let observed_started = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let obs_s = Arc::clone(&observed_started);

    let mut ctx = Context::new();
    ctx.install(&SpawnLimits::default()).unwrap();
    ctx.install(&hp).unwrap();
    ctx.func(Func::on("validator", [EVENT_SPAWN_BEFORE], move |inp: Input, _| {
        let obs_b = Arc::clone(&obs_b);
        async move {
            let scheme = inp.event.payload["scheme"].as_str().unwrap_or("").to_string();
            let target = inp.event.payload["target"].as_str().unwrap_or("").to_string();
            obs_b.lock().unwrap().push((scheme, target));
            Ok(Output::default())
        }
    }));
    ctx.func(Func::on("started_obs", [EVENT_SPAWN_STARTED], move |inp: Input, _| {
        let obs_s = Arc::clone(&obs_s);
        async move {
            let scheme = inp.event.payload["scheme"].as_str().unwrap_or("").to_string();
            let target = inp.event.payload["target"].as_str().unwrap_or("").to_string();
            obs_s.lock().unwrap().push((scheme, target));
            Ok(Output::default())
        }
    }));

    // Intentionally leave default_scheme = "inproc" to prove omitted target clears auto-populated
    // InprocOptions when rewritten to remote:// or proc://.
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        default_scheme: INPROC_SCHEME.into(),
        imp_binary: fake_bin,
        cwd: dir.path().to_path_buf(),
        remotes: vec![remote.clone()],
        extension: Some(ext.clone()),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ctx.install(&spawn).unwrap();

    // 1. Omitted target + tag "remote" -> rewritten to remote://node-1/w1 and dispatched to RemoteTransport.
    let res = handle
        .spawn(ChildSpec {
            principal: "w1".into(),
            tags: vec!["remote".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(res["scheme"], "remote");
    assert_eq!(res["target"], "remote://node-1/w1");
    assert!(res.get("inproc").is_none());
    assert_eq!(
        *remote.spawned.lock().unwrap(),
        vec![("w1".to_string(), "remote://node-1/w1".to_string())]
    );
    assert_eq!(
        observed_before.lock().unwrap()[0],
        ("remote".to_string(), "remote://node-1/w1".to_string())
    );
    assert_eq!(ext.seen_targets.lock().unwrap()[0], "remote://node-1/w1");
    assert_eq!(
        observed_started.lock().unwrap()[0],
        ("remote".to_string(), "remote://node-1/w1".to_string())
    );
    assert_eq!(placement_state(&handle).active.get("w1").map(String::as_str), Some("r1"));

    // 2. Second remote-tagged spawn fails closed because r1 is at cap (1/1) and policy is refuse.
    let err = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("w2".into()),
            target: Some("proc://w2".into()),
            tags: Some(vec!["remote".into()]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(err.contains("all preferred hosts [r1] are at capacity"), "unexpected err: {err}");
    // Extension was NOT invoked on vetoed spawn.
    assert_eq!(ext.seen_targets.lock().unwrap().len(), 1);

    // 3. Explicit inproc:// subagent bypasses HostPlacement and succeeds even when r1 is full.
    let inproc_res = handle
        .spawn(ChildSpec {
            principal: "sub1".into(),
            target: "inproc://sub1".into(),
            tags: vec!["remote".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(inproc_res["scheme"], "inproc");
    assert!(!placement_state(&handle).active.contains_key("sub1"));

    // 4. Omitted target with explicit InprocOptions also stays inproc://.
    let inproc_opt_res = handle
        .spawn(ChildSpec {
            principal: "sub2".into(),
            inproc: Some(InprocOptions::default()),
            tags: vec!["remote".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(inproc_opt_res["scheme"], "inproc");

    // 5. Omitted target + tag "local" -> rewritten from default inproc:// to proc://wl1.
    let local_res = handle
        .spawn(ChildSpec {
            principal: "wl1".into(),
            tags: vec!["local".into()],
            keep_alive: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(local_res["scheme"], "proc");
    assert_eq!(local_res["target"], "proc://wl1");
    assert!(local_res["pid"].as_u64().is_some());
    assert_eq!(placement_state(&handle).active.get("wl1").map(String::as_str), Some("local"));

    // 6. Reloading w1 on full host r1 succeeds (excludes self from r1's active count).
    let reload_rep = handle
        .reload(AgentReloadArgs {
            principals: Some(vec!["w1".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(reload_rep.reloaded, 1, "reload report: {reload_rep:?}");
    assert_eq!(placement_state(&handle).active.get("w1").map(String::as_str), Some("r1"));

    // 7. Stopping w1 releases r1's slot so w2 can now be placed on r1.
    handle
        .tool_stop(AgentStopArgs { principal: "w1".into(), delete: Some(false), reason: None })
        .await
        .unwrap();
    assert!(!placement_state(&handle).active.contains_key("w1"));

    let w2 = handle
        .tool_spawn(AgentSpawnArgs {
            principal: Some("w2".into()),
            target: Some("proc://w2".into()),
            tags: Some(vec!["remote".into()]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(w2["target"], "remote://node-1/w2");

    handle.shutdown_all().await;
}

#[tokio::test]
async fn failed_launch_does_not_leak_slot_and_concurrent_spawns_respect_cap() {
    let remote = RecordingRemote::with_delay(&["remote"], Duration::from_millis(25));
    let hp = HostPlacement::new(HostPlacementConfig {
        enabled: true,
        max_active_per_host: 1,
        when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
        hosts: vec![
            HostSpec { id: "r1".into(), uri: "remote://node-1".into(), max_active: Some(1) },
            HostSpec { id: "r2".into(), uri: "remote://node-2".into(), max_active: Some(1) },
        ],
        affinity: Vec::new(),
    })
    .unwrap();

    let mut ctx = Context::new();
    ctx.install(&hp).unwrap();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        default_scheme: PROC_SCHEME.into(),
        remotes: vec![remote.clone()],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ctx.install(&spawn).unwrap();

    // Failed launch must not occupy a slot.
    remote.fail_next.store(true, Ordering::SeqCst);
    let err = handle
        .spawn(ChildSpec { principal: "w_fail".into(), ..Default::default() })
        .await
        .unwrap_err();
    assert!(err.contains("injected remote launch failure"));
    assert!(placement_state(&handle).active.is_empty());

    // 3 concurrent spawns against total capacity 2 (1 per host): exactly 2 succeed on distinct hosts.
    let (a, b, c) = tokio::join!(
        handle.spawn(ChildSpec { principal: "c1".into(), ..Default::default() }),
        handle.spawn(ChildSpec { principal: "c2".into(), ..Default::default() }),
        handle.spawn(ChildSpec { principal: "c3".into(), ..Default::default() }),
    );
    let results = [a, b, c];
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let err_count = results.iter().filter(|r| r.is_err()).count();
    assert_eq!((ok_count, err_count), (2, 1), "results: {results:?}");
    let st = placement_state(&handle);
    assert_eq!(st.counts_excluding(None).get("r1"), Some(&1));
    assert_eq!(st.counts_excluding(None).get("r2"), Some(&1));

    handle.shutdown_all().await;
}

#[tokio::test]
async fn explicit_remote_target_is_cap_checked_and_unconfigured_host_fails_closed() {
    let remote = RecordingRemote::new(&["remote"]);
    let hp = HostPlacement::new(HostPlacementConfig {
        enabled: true,
        max_active_per_host: 1,
        when_preferred_unavailable: PreferredUnavailablePolicy::LeastLoaded,
        hosts: vec![
            HostSpec { id: "r1".into(), uri: "remote://node-1".into(), max_active: Some(1) },
            HostSpec { id: "r2".into(), uri: "remote://node-2".into(), max_active: Some(1) },
        ],
        affinity: Vec::new(),
    })
    .unwrap();

    let mut ctx = Context::new();
    ctx.install(&hp).unwrap();
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        default_scheme: PROC_SCHEME.into(),
        remotes: vec![remote],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ctx.install(&spawn).unwrap();

    // Explicit pin to r2 stays on r2 (does not pick lexicographically earlier r1).
    let w1 = handle
        .spawn(ChildSpec {
            principal: "w1".into(),
            target: "remote://node-2/w1".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(w1["target"], "remote://node-2/w1");

    // Second explicit pin to full r2 fails closed instead of silently redirecting to r1.
    let err = handle
        .spawn(ChildSpec {
            principal: "w2".into(),
            target: "remote://node-2/w2".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(err.contains("host 'r2' is at capacity (1/1 active)"), "err: {err}");

    // Unconfigured remote host fails closed (cannot bypass caps).
    let err = handle
        .spawn(ChildSpec {
            principal: "w3".into(),
            target: "remote://node-99/w3".into(),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(err.contains("does not match any configured host"), "err: {err}");

    handle.shutdown_all().await;
}

#[tokio::test]
async fn target_rewrite_seam_rejects_external_stdio_bypass_malformed_and_clears_on_veto() {
    let remote = RecordingRemote::new(&["remote"]);
    let override_val = Arc::new(Mutex::new(Option::<Value>::None));
    let veto_next = Arc::new(AtomicBool::new(false));

    let ov = Arc::clone(&override_val);
    let vn = Arc::clone(&veto_next);
    let mut ctx = Context::new();
    ctx.emit_handler(
        "https",
        Func::on("emit.https", std::iter::empty::<&str>(), |_, _| async { Ok(Output::default()) }),
    );
    ctx.func(
        Func::on("rewriter", [EVENT_SPAWN_BEFORE], move |inp: Input, _| {
            let ov = Arc::clone(&ov);
            async move {
                let p = inp.event.payload["principal"].as_str().unwrap();
                if let Some(v) = ov.lock().unwrap().clone() {
                    return Ok(Output::default()
                        .with_state_put(format!("{STATE_SPAWN_TARGET_PREFIX}{p}"), v));
                }
                Ok(Output::default())
            }
        })
        .with_priority(-40),
    );
    ctx.func(Func::on("vetoer", [EVENT_SPAWN_BEFORE], move |_, _| {
        let vn = Arc::clone(&vn);
        async move {
            if vn.swap(false, Ordering::SeqCst) {
                return Err("late veto".into());
            }
            Ok(Output::default())
        }
    }));

    let ext = RecordingExtension::new(None);
    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        default_scheme: INPROC_SCHEME.into(),
        allow_custom_cmd: false,
        remotes: vec![remote.clone()],
        extension: Some(ext.clone()),
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ctx.install(&spawn).unwrap();

    // Rewriting a supervised spawn to an external scheme returns Err (never panics).
    *override_val.lock().unwrap() = Some(json!("https://example.invalid/events"));
    let err = handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap_err();
    assert!(err.contains("unsupervised external target"), "err: {err}");

    // Rewriting to stdio:// cannot bypass allow_custom_cmd = false.
    *override_val.lock().unwrap() = Some(json!("stdio://cat"));
    let err = handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap_err();
    assert!(err.contains("allow_custom_cmd"), "err: {err}");

    // Non-string and empty hook overrides fail closed.
    *override_val.lock().unwrap() = Some(json!(42));
    let err = handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap_err();
    assert!(err.contains("expected string URI"), "err: {err}");

    *override_val.lock().unwrap() = Some(json!("   "));
    let err = handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap_err();
    assert!(err.contains("must not be empty"), "err: {err}");

    // Late hook veto clears spawn.target.<p> so a subsequent spawn does not inherit it.
    *override_val.lock().unwrap() = Some(json!("remote://node-1/w1"));
    veto_next.store(true, Ordering::SeqCst);
    assert_eq!(
        handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap_err(),
        "late veto"
    );
    assert!(handle.hook_state_get(&format!("{STATE_SPAWN_TARGET_PREFIX}w1")).is_none());

    // SpawnExtension::before_spawn patch.resolved_spec shares the same re-resolution guard and
    // invokes rollback_failed_spawn when invalid.
    *override_val.lock().unwrap() = None;
    *ext.rewrite_to.lock().unwrap() = Some("https://example.invalid/events".into());
    let err = handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap_err();
    assert!(err.contains("unsupervised external target"), "err: {err}");
    assert_eq!(ext.rollbacks.lock().unwrap().len(), 1);

    // Valid SpawnExtension::before_spawn rewrite from default inproc:// to remote:// succeeds.
    *ext.rewrite_to.lock().unwrap() = Some("remote://node-2/w1".into());
    let ok = handle.spawn(ChildSpec { principal: "w1".into(), ..Default::default() }).await.unwrap();
    assert_eq!(ok["scheme"], "remote");
    assert_eq!(ok["target"], "remote://node-2/w1");

    handle.shutdown_all().await;
}

#[tokio::test]
async fn disabled_host_placement_leaves_spawn_operational() {
    let remote = RecordingRemote::new(&["remote"]);
    let disabled = HostPlacement::new(HostPlacementConfig {
        enabled: false,
        max_active_per_host: 1,
        when_preferred_unavailable: PreferredUnavailablePolicy::Refuse,
        hosts: vec![HostSpec { id: "r1".into(), uri: "remote://node-1".into(), max_active: Some(1) }],
        affinity: Vec::new(),
    })
    .unwrap();

    let mut ctx = Context::new();
    ctx.install(&disabled).unwrap();
    assert!(!ctx.funcs.iter().any(|f| f.name == HOST_PLACEMENT_NAME));

    let spawn = Spawn::new(SpawnConfig {
        self_principal: "lead".into(),
        default_scheme: INPROC_SCHEME.into(),
        remotes: vec![remote],
        ..SpawnConfig::default()
    });
    let handle = spawn.handle();
    ctx.install(&spawn).unwrap();

    // Unconfigured remote targets and >1 spawns on node-1 both work when HostPlacement is disabled.
    for (id, target) in [
        ("w1", "remote://node-1/w1"),
        ("w2", "remote://node-1/w2"),
        ("w3", "remote://other/w3"),
    ] {
        let res = handle
            .spawn(ChildSpec { principal: id.into(), target: target.into(), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(res["target"], target);
    }
    assert!(handle.hook_state_get(STATE_HOST_PLACEMENT).is_none());
    handle.shutdown_all().await;
}

const RESERVED_MEMBER_IDS: &[&str] = &[
    "store", "system", "plugin", "agent", "role", "human", "owner", "local", "user", "you", "all",
    "personal", "team",
];

#[derive(Default)]
struct CountingReceiptVerifier {
    calls: AtomicUsize,
    seen_owners: Mutex<Vec<String>>,
}

impl OwnerExecutionReceiptVerifier for CountingReceiptVerifier {
    fn verify_owner_execution(
        &self,
        _store_uid: &str,
        _task_id: &str,
        _task_version: u64,
        owner_principal: &str,
        _now_ms: i64,
    ) -> Result<(), String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen_owners.lock().unwrap().push(owner_principal.to_string());
        Ok(())
    }
}

#[test]
fn validate_human_principal_strict_rejects_all_reserved_member_ids_store_free() {
    assert_eq!(RESERVED_MEMBER_IDS.len(), 13);
    for &tok in RESERVED_MEMBER_IDS {
        let mut chars = tok.chars();
        let mixed = match chars.next() {
            Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
            None => String::new(),
        };
        for principal in [
            format!("human:{tok}"),
            format!("human:{mixed}"),
            format!(" HUMAN:{} ", tok.to_ascii_uppercase()),
        ] {
            assert!(
                validate_human_principal_strict(&principal).is_err(),
                "validate_human_principal_strict must reject '{principal}'"
            );
            assert!(
                RunnerExecutionProfile::personal("runner-1", &principal).is_err(),
                "RunnerExecutionProfile::personal must reject '{principal}'"
            );
            let tags = vec![format!("execution:owner:{}", principal.trim())];
            assert!(
                parse_execution_affinity(&tags).is_err(),
                "parse_execution_affinity must reject '{principal}'"
            );
            let profile: RunnerExecutionProfile = serde_json::from_value(json!({
                "runner_id": "runner-1",
                "kind": { "kind": "personal", "owner_principal": principal },
                "capabilities": []
            }))
            .unwrap();
            assert!(profile.validated().is_err(), "validated() must reject '{principal}'");
            let check = TaskExecutionClaimCheck {
                store_uid: "store-team-42",
                task_id: "t-1",
                task_version: 1,
                tags: &[],
                is_remote_shared_store: false,
            };
            assert!(
                matches!(
                    evaluate_runner_task_eligibility(&profile, &check, None, 1_000),
                    Err(RunnerRejectionReason::InvalidProfile(_))
                ),
                "evaluate_runner_task_eligibility must reject '{principal}'"
            );
        }
    }
    assert_eq!(validate_human_principal_strict(" human:Alice ").unwrap(), "human:alice");
}

#[test]
fn runner_eligibility_normalizes_deserialized_profile_and_guards_receipt_binding() {
    let profile: RunnerExecutionProfile = serde_json::from_value(json!({
        "runner_id": "runner-alice",
        "kind": { "kind": "personal", "owner_principal": "human:Alice" },
        "capabilities": ["GPU", " Linux "]
    }))
    .unwrap();
    profile.validated().unwrap();

    let tags = vec![
        "task".to_string(),
        "execution:owner:human:alice".to_string(),
        "runner_cap:gpu".to_string(),
        "runner_cap:linux".to_string(),
    ];

    // Invalid receipt bindings on shared Owner claims fail closed before calling receipt_verifier.
    let verifier = CountingReceiptVerifier::default();
    for (store_uid, task_id, task_version) in [
        ("a\0b", "c", 1u64),
        ("a", "b\0c", 1),
        ("", "t-1", 1),
        ("   ", "t-1", 1),
        ("store-team-42", "", 1),
        ("store-team-42", "   ", 1),
        (" store-team-42", "t-1", 1),
        ("store-team-42 ", "t-1", 1),
        ("store-team-42", " t-1", 1),
        ("store-team-42", "t-1\t", 1),
        ("store-team-42", "t-1", 0),
    ] {
        let check = TaskExecutionClaimCheck {
            store_uid,
            task_id,
            task_version,
            tags: &tags,
            is_remote_shared_store: true,
        };
        let err = evaluate_runner_task_eligibility(&profile, &check, Some(&verifier), 1_000)
            .unwrap_err();
        assert!(
            matches!(
                err,
                RunnerRejectionReason::MissingOrInvalidOwnerReceipt { ref owner_principal, .. }
                    if owner_principal == "human:alice"
            ),
            "unexpected error for ({store_uid:?}, {task_id:?}, {task_version}): {err:?}"
        );
    }
    assert_eq!(verifier.calls.load(Ordering::SeqCst), 0, "verifier must not be called");

    // Non-shared Owner claims skip receipt verification (even with empty store_uid).
    let local_check = TaskExecutionClaimCheck {
        store_uid: "",
        task_id: "t-1",
        task_version: 1,
        tags: &tags,
        is_remote_shared_store: false,
    };
    assert_eq!(
        evaluate_runner_task_eligibility(&profile, &local_check, Some(&verifier), 1_000).unwrap(),
        ExecutionAffinity::Owner { owner_principal: "human:alice".into() }
    );
    assert_eq!(verifier.calls.load(Ordering::SeqCst), 0);

    // Valid shared Owner claim matches normalized owner + caps and passes normalized owner.
    let ok_check = TaskExecutionClaimCheck {
        store_uid: "store-team-42",
        task_id: "t-1",
        task_version: 1,
        tags: &tags,
        is_remote_shared_store: true,
    };
    assert_eq!(
        evaluate_runner_task_eligibility(&profile, &ok_check, Some(&verifier), 1_000).unwrap(),
        ExecutionAffinity::Owner { owner_principal: "human:alice".into() }
    );
    assert_eq!(verifier.calls.load(Ordering::SeqCst), 1);
    assert_eq!(*verifier.seen_owners.lock().unwrap(), vec!["human:alice".to_string()]);

    // Rejection payloads also carry normalized runner_owner.
    let shared_tags = vec!["task".to_string(), "execution:shared".to_string()];
    assert_eq!(
        evaluate_runner_task_eligibility(
            &profile,
            &TaskExecutionClaimCheck { tags: &shared_tags, ..ok_check },
            None,
            1_000,
        ),
        Err(RunnerRejectionReason::SharedTaskOnPersonalRunner {
            runner_owner: "human:alice".into(),
        })
    );
    let bob_tags = vec!["task".to_string(), "execution:owner:human:bob".to_string()];
    assert_eq!(
        evaluate_runner_task_eligibility(
            &profile,
            &TaskExecutionClaimCheck { tags: &bob_tags, ..ok_check },
            None,
            1_000,
        ),
        Err(RunnerRejectionReason::ForeignOwnerTask {
            task_owner: "human:bob".into(),
            runner_owner: "human:alice".into(),
        })
    );
}

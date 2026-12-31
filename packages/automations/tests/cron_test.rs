//! Hermetic unit and integration tests for the non-native `cron` plugin (`plugin.toml` +
//! `impromptu-cron` NDJSON binary).

use impromptu_core::agent::{ChunkSink, Message, Model, ModelReply};
use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str};
use impromptu_core::plugin::{
    parse_plugin_manifest_str, CallbackMode, CmdField, EmitMsg, EventHandleResult, EventParams,
    HelloParams, HelloReply, HostContext, PluginManifest, PluginSpec, PluginsConfig,
    ShutdownParams, CORE_PLUGIN_RPC_VERSION, METHOD_EVENT_EMIT, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::{Context, RefFut};
use impromptu_automations::digest::{resolve_dedup_key, DigestBuffer, MAX_DIRECT_DEDUP_ENTRIES};
use impromptu_automations::filter::{evaluate_filter, CronFilter};
use impromptu_automations::schedule::CronExpr;
use impromptu_automations::{run_plugin_io, CronJobConfig, CronRuntime, CronState, CronTickPayload};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;

fn absolutize(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap().join(p)
    }
}

fn apply_plugin_state_patch(state: &mut Value, patch: Value) {
    let psp = patch["plugin_state_patch"]
        .as_object()
        .expect("patch.plugin_state_patch object");
    let target = state["plugin_state"]
        .as_object_mut()
        .expect("state.plugin_state object");
    for (k, v) in psp {
        target.insert(k.clone(), v.clone());
    }
}

type MockModelFn = Box<dyn Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync>;

struct TestModel(MockModelFn);

impl TestModel {
    fn dynamic(
        f: impl Fn(&[Message]) -> Result<ModelReply, String> + Send + Sync + 'static,
    ) -> Self {
        Self(Box::new(f))
    }
}

impl Model for TestModel {
    fn complete<'a>(
        &'a self,
        messages: &'a [Message],
        _tools: &'a [Value],
        _on_chunk: ChunkSink<'a>,
    ) -> RefFut<'a, Result<ModelReply, String>> {
        let res = (self.0)(messages);
        Box::pin(async move { res })
    }
}

fn find_cron_bin() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_impromptu-cron") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return absolutize(pb);
        }
    }
    let exe = std::env::current_exe().ok();
    for dir in [
        exe.as_deref().and_then(Path::parent),
        exe.as_deref().and_then(Path::parent).and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join("impromptu-cron");
        if cand.exists() {
            return absolutize(cand);
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("impromptu-cron") {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate impromptu-cron binary");
}

fn find_cron_plugin_toml() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("plugin.toml");
    if manifest_dir.exists() {
        return absolutize(manifest_dir);
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
                        && p.parent()
                            .and_then(|d| d.file_name())
                            .and_then(|s| s.to_str())
                            == Some("automations")
                    {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate packages/automations/plugin.toml");
}

#[tokio::test] // allow_core_test
async fn cron_ndjson_handshake_turn_start_state_injection_and_schedule_emit() {
    let (agent_write, plugin_read) = tokio::io::duplex(8192);
    let (plugin_write, agent_read) = tokio::io::duplex(8192);

    let rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "hb".into(),
            every_secs: 1,
            prompt: Some("run".into()),
            cmd: Some("echo alert".into()),
            max_ticks: Some(1),
            ..Default::default()
        }],
        5,
    );
    let srv = tokio::spawn(async move { run_plugin_io(plugin_read, plugin_write, rt).await });
    let (emit_tx, mut emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let emit_tx = emit_tx.clone();
            async move {
                let _ = emit_tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);

    let reg: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into(), "events.emit".into()],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(reg.name.as_deref(), Some("automations"));

    // turn.start should seed plugin_state["cron"] via Result.patch.
    let mut seeded_state = json!({ "turns": 0, "plugin_state": {} });
    let turn_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 0,
                payload: json!({}),
                state: Some(seeded_state.clone()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    apply_plugin_state_patch(
        &mut seeded_state,
        turn_res.patch.expect("expected patch on turn.start"),
    );
    assert_eq!(
        serde_json::from_value::<CronState>(seeded_state["plugin_state"][CronState::KEY].clone())
            .unwrap(),
        CronState::default()
    );

    // Wait for scheduled bash -c tick emit (`cron._fire`).
    let em = tokio::time::timeout(Duration::from_secs(3), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(em.kind, "cron._fire");
    let parsed: CronTickPayload = serde_json::from_value(em.payload.clone()).unwrap();
    assert_eq!(parsed.job, "hb");
    assert_eq!(parsed.tick, 1);
    assert_eq!(parsed.text, "run\nalert");
    assert!(!parsed.turn);

    // Forward cron._fire back to plugin -> Result.patch updates plugin_state["cron"] + emits cron.tick.
    let fire_res: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "cron._fire".into(),
                turn: 0,
                payload: em.payload,
                state: Some(seeded_state.clone()),
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
    let mut next = seeded_state.clone();
    apply_plugin_state_patch(&mut next, fire_res.patch.expect("expected patch for cron._fire"));
    assert_eq!(
        serde_json::from_value::<CronState>(next["plugin_state"][CronState::KEY].clone()).unwrap(),
        CronState {
            ticks_seen: 1,
            last_job: Some("hb".into()),
            job_counts: BTreeMap::from([("hb".into(), 1)]),
        }
    );
    assert_eq!(fire_res.emit.len(), 1);
    assert_eq!(fire_res.emit[0].kind, "cron.tick");
    let tick: CronTickPayload = serde_json::from_value(fire_res.emit[0].payload.clone()).unwrap();
    assert!(tick.turn);
    assert_eq!(tick.job, "hb");
    assert_eq!(tick.text, "run\nalert");
    assert_eq!(fire_res.emit[0].payload["source"], json!("hb"));

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn cron_plugin_toml_e2e_tick_state_and_fail_closed() {
    let tmp = tempfile::tempdir().unwrap();
    let cron_bin = find_cron_bin();
    let manifest_raw = std::fs::read_to_string(find_cron_plugin_toml()).unwrap();
    let parsed_manifest: PluginManifest = toml::from_str(&manifest_raw).unwrap();
    assert_eq!(parsed_manifest.name.as_deref(), Some("automations"));
    assert!(matches!(parsed_manifest.cmd, Some(CmdField::Args(ref v)) if v == &["impromptu-cron"]));
    assert_eq!(parsed_manifest.callbacks.len(), 3);
    assert_eq!(parsed_manifest.callbacks[0].pattern, "turn.start");
    assert_eq!(parsed_manifest.callbacks[0].mode, CallbackMode::Blocking);
    assert_eq!(
        parsed_manifest.callbacks[0].state,
        impromptu_core::plugin::StateView::Own
    );
    assert_eq!(parsed_manifest.callbacks[1].pattern, "cron._fire");
    assert_eq!(parsed_manifest.callbacks[1].mode, CallbackMode::Blocking);
    assert_eq!(
        parsed_manifest.callbacks[1].state,
        impromptu_core::plugin::StateView::Own
    );
    assert_eq!(parsed_manifest.callbacks[2].pattern, "cron.signal");
    assert_eq!(parsed_manifest.callbacks[2].mode, CallbackMode::Observe);
    assert_eq!(
        parsed_manifest.callbacks[2].state,
        impromptu_core::plugin::StateView::None
    );

    let pdir = tmp.path().join("cron-plugin");
    std::fs::create_dir_all(&pdir).unwrap();
    let patched_manifest = manifest_raw.replace(
        "cmd = [\"impromptu-cron\"]",
        &format!(
            "cmd = [{}]",
            serde_json::to_string(&cron_bin.to_string_lossy()).unwrap()
        ),
    );
    std::fs::write(pdir.join("plugin.toml"), patched_manifest).unwrap();

    // Case 1: Valid [[cron]] config runs bash -c, emits cron._fire -> cron.tick, triggers turn,
    // and updates plugin_state["cron"].
    let flag = tmp.path().join("fire.txt");
    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [{}]\n\n[plugins.cron]\nallow = [\"events.blocking\", \"events.emit\"]\n\n[[cron]]\nname = \"s\"\nevery_secs = 1\ncmd = \"true\"\nmax_ticks = 1\n\n[[cron]]\nname = \"hb\"\nevery_secs = 1\nprompt = \"run\"\ncmd = \"echo alert && touch {}\"\nmax_ticks = 1\n",
            serde_json::to_string(&pdir.to_string_lossy()).unwrap(),
            flag.display(),
        ),
    )
    .unwrap();

    let load_test_specs = |cfg_path: &Path| -> Vec<PluginSpec> {
        let raw_cfg = std::fs::read_to_string(cfg_path).unwrap();
        let root = parse_config_str(Some("toml"), &raw_cfg).unwrap();
        let plugins_cfg: PluginsConfig = lookup_config_value(&root, "plugins")
            .map(|v| serde_json::from_value(v.clone()).unwrap())
            .unwrap_or_default();
        let policies = plugins_cfg.parse_policies().unwrap();
        plugins_cfg
            .paths
            .iter()
            .map(|p| {
                let dir = Path::new(p);
                let fallback = dir.file_name().and_then(|n| n.to_str()).unwrap_or("cron");
                let raw_manifest = std::fs::read_to_string(dir.join("plugin.toml")).unwrap();
                parse_plugin_manifest_str(fallback, dir, &raw_manifest, policies.get(fallback))
                    .unwrap()
                    .0
            })
            .collect()
    };

    let spawn_oop = |cfg_path: &Path| {
        let specs = load_test_specs(cfg_path);
        assert_eq!(specs.len(), 1);
        let spec = &specs[0];
        let (emit_tx, emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
        let mut host_reg = RpcRegistry::new();
        host_reg
            .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
                let tx = emit_tx.clone();
                async move {
                    let _ = tx.send(msg);
                    Ok(())
                }
            })
            .unwrap();
        let mut child = tokio::process::Command::new(&spec.cmd[0])
            .args(&spec.cmd[1..])
            .env("IMP_CONFIG_PATH", cfg_path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            host_reg,
        );
        (child, peer, emit_rx)
    };

    let (mut child, peer, mut emit_rx) = spawn_oop(&cfg);
    let hello: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "cron-e2e".into(),
                runtime_id: 1,
                granted: vec!["events.blocking".into(), "events.emit".into()],
                host: HostContext {
                    config_path: Some(cfg.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    assert_eq!(hello.name.as_deref(), Some("automations"));
    assert!(hello.has_background_source);

    let mut state = json!({ "turns": 0, "plugin_state": {} });
    let seeded: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 0,
                payload: json!({}),
                state: Some(state.clone()),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    apply_plugin_state_patch(&mut state, seeded.patch.expect("seed patch on turn.start"));

    // Silent job `s` (`cmd = "true"`, no prompt, empty output) is filtered out and MUST NOT emit
    // `cron._fire`; `hb` runs `bash -c` and emits the sole `cron._fire`, which `event/handle`
    // upgrades to a turn-triggering `cron.tick`.
    let fire = tokio::time::timeout(Duration::from_secs(5), emit_rx.recv())
        .await
        .expect("timed out waiting for cron._fire")
        .expect("emit channel closed");
    assert_eq!(fire.kind, "cron._fire");
    assert_ne!(
        fire.payload["job"],
        json!("s"),
        "silent job `s` (empty output, no prompt) must never emit cron._fire: {fire:?}"
    );
    assert_eq!(fire.payload["job"], json!("hb"));
    if let Ok(extra) = tokio::time::timeout(Duration::from_millis(250), emit_rx.recv()).await {
        panic!("unexpected extra cron._fire (silent job `s` must not fire): {extra:?}");
    }
    let handled: EventHandleResult = peer
        .call_typed(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "cron._fire".into(),
                turn: 1,
                payload: fire.payload,
                state: Some(state.clone()),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    apply_plugin_state_patch(&mut state, handled.patch.expect("cron._fire patch"));
    assert_eq!(handled.emit.len(), 1);
    assert_eq!(handled.emit[0].kind, "cron.tick");
    assert_eq!(handled.emit[0].payload["turn"], json!(true));

    let _ = peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    peer.close();
    drop(peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;

    assert!(flag.exists(), "cron bash -c command did not run");
    assert_eq!(
        state["plugin_state"]
            .get(CronState::KEY)
            .map(|v| serde_json::from_value::<CronState>(v.clone()).unwrap()),
        Some(CronState {
            ticks_seen: 1,
            last_job: Some("hb".into()),
            job_counts: BTreeMap::from([("hb".into(), 1)]),
        })
    );

    // Case 2: Invalid [cron] config fails closed on turn.start.
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        format!(
            "[plugins]\npaths = [{}]\n\n[plugins.cron]\nallow = [\"events.blocking\", \"events.emit\"]\n\n[cron]\nname = 123\n",
            serde_json::to_string(&pdir.to_string_lossy()).unwrap(),
        ),
    )
    .unwrap();
    let (mut bad_child, bad_peer, _bad_rx) = spawn_oop(&bad_cfg);
    let _: HelloReply = bad_peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "cron-bad".into(),
                runtime_id: 2,
                granted: vec!["events.blocking".into(), "events.emit".into()],
                host: HostContext {
                    config_path: Some(bad_cfg.clone()),
                    ..Default::default()
                },
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();
    let err = bad_peer
        .call_typed::<_, EventHandleResult>(
            METHOD_EVENT_HANDLE,
            &EventParams {
                kind: "turn.start".into(),
                turn: 1,
                payload: json!({}),
                state: Some(json!({ "turns": 0, "plugin_state": {} })),
                ..Default::default()
            },
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        err.message.contains("invalid [cron]"),
        "unexpected error: {err:?}"
    );
    let _ = bad_peer
        .notify(
            METHOD_PLUGIN_SHUTDOWN,
            serde_json::to_value(ShutdownParams { reason: "done".into() }).unwrap(),
        )
        .await;
    bad_peer.close();
    drop(bad_peer);
    let _ = tokio::time::timeout(Duration::from_secs(5), bad_child.wait()).await;
}

#[test]
fn cron_runtime_fails_closed_on_missing_or_malformed_state() {
    let rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "hb".into(),
            every_secs: 1,
            prompt: Some("ping".into()),
            ..Default::default()
        }],
        5,
    );

    for (kind, payload, state, expected_sub) in [
        ("turn.start", json!({}), None, "missing state"),
        (
            "turn.start",
            json!({}),
            Some(json!({"turns": "bad"})),
            "invalid agent State",
        ),
        (
            "cron._fire",
            json!({"job": "hb", "text": "ping"}),
            None,
            "missing state",
        ),
        (
            "cron._fire",
            json!({"job": "hb", "text": "ping"}),
            Some(json!({"turns": "bad"})),
            "invalid agent State",
        ),
        (
            "cron._fire",
            json!({"job": "hb", "text": "ping"}),
            Some(json!({"plugin_state": {"automations": "not-an-object"}})),
            "invalid plugin_state['automations']",
        ),
    ] {
        let err = rt.handle_event(kind, payload, state).unwrap_err();
        assert!(
            err.message.contains(expected_sub),
            "expected '{expected_sub}' in '{}'",
            err.message
        );
    }

    // Existing unrelated State fields must be preserved when Result.patch is applied.
    let initial = json!({
        "turns": 7,
        "plugin_state": {
            "other": { "keep": true }
        }
    });
    let seeded = rt
        .handle_event("turn.start", json!({}), Some(initial.clone()))
        .unwrap();
    let mut next = initial;
    apply_plugin_state_patch(&mut next, seeded.patch.expect("expected patch"));
    assert_eq!(next["turns"], json!(7));
    assert_eq!(next["plugin_state"].get("other"), Some(&json!({"keep": true})));
    assert!(next["plugin_state"].get(CronState::KEY).is_some());
}

#[test]
fn cron_expr_parses_macros_ranges_posix_dow_and_leap_years() {
    let every_15 = CronExpr::parse("*/15 9-17 * jan-dec mon-fri").unwrap();
    // 2024-02-29T10:15:00Z (Thursday, leap day) = 1709201700
    assert!(every_15.matches_epoch_secs(1_709_201_700));
    // 2024-02-29T10:16:00Z -> next fire at 10:30:00Z (+14m = 840s)
    assert_eq!(every_15.next_fire_after(1_709_201_705), Some(1_709_202_600));

    let hourly = CronExpr::parse("@hourly").unwrap();
    assert!(hourly.matches_epoch_secs(1_709_200_800)); // 10:00:00Z
    assert!(!hourly.matches_epoch_secs(1_709_200_860)); // 10:01:00Z

    let sunday_7 = CronExpr::parse("0 0 * * 7").unwrap();
    // 2024-03-03T00:00:00Z is Sunday
    assert!(sunday_7.matches_epoch_secs(1_709_424_000));

    // POSIX OR when both dom & dow are restricted: 15th of month OR Sunday.
    let posix_or = CronExpr::parse("0 0 15 * 0").unwrap();
    assert!(posix_or.matches_epoch_secs(1_709_424_000)); // Sunday Mar 3

    assert!(CronExpr::parse("bad expr").is_err());
    assert!(CronExpr::parse("60 * * * *").is_err());
    assert!(CronExpr::parse("*/0 * * * *").is_err());
    // Feb 31 never exists.
    assert_eq!(
        CronExpr::parse("0 0 31 2 *")
            .unwrap()
            .next_fire_after(1_709_200_800),
        None
    );
}

#[test]
fn cron_iana_tz_dst_transitions_and_quiet_hours() {
    use impromptu_automations::schedule::{parse_iana_tz, resolve_tz, ParsedQuietHours};
    use impromptu_automations::trigger::{
        encode_trigger_body, job_from_upsert_req, validate_job_config, TriggerGetReq,
        TriggerUpsertReq,
    };
    use impromptu_automations::QuietHours;

    // Backward-compatible defaults: None is omitted from serialized JSON & node body.
    let legacy = CronJobConfig {
        name: "legacy".into(),
        cron: Some("0 * * * *".into()),
        ..Default::default()
    };
    let legacy_json = serde_json::to_value(&legacy).unwrap();
    assert!(!legacy_json.as_object().unwrap().contains_key("tz"));
    assert!(!legacy_json.as_object().unwrap().contains_key("quiet_hours"));
    let legacy_req = serde_json::to_value(TriggerUpsertReq {
        name: "legacy".into(),
        cron: Some("0 * * * *".into()),
        ..Default::default()
    })
    .unwrap();
    assert!(!legacy_req.as_object().unwrap().contains_key("tz"));
    assert!(!legacy_req.as_object().unwrap().contains_key("quiet_hours"));
    let legacy_body = encode_trigger_body(&legacy).unwrap();
    assert!(!legacy_body["spec"].as_object().unwrap().contains_key("tz"));
    assert!(!legacy_body["spec"]
        .as_object()
        .unwrap()
        .contains_key("quiet_hours"));
    let decoded_legacy: CronJobConfig =
        serde_json::from_value(json!({ "name": "legacy", "every_secs": 60 })).unwrap();
    assert_eq!(decoded_legacy.tz, None);
    assert_eq!(decoded_legacy.quiet_hours, None);

    // Reject invalid IANA timezones at parse, config validation, and upsert.
    for bad_tz in ["Mars/Olympus", "", "   ", "america/los_angeles", "+08:00"] {
        assert!(parse_iana_tz(bad_tz).is_err(), "expected error for {bad_tz:?}");
        let bad_job = CronJobConfig {
            name: "bad-tz".into(),
            cron: Some("0 9 * * *".into()),
            tz: Some(bad_tz.into()),
            ..Default::default()
        };
        assert!(validate_job_config(&bad_job).is_err());
        assert!(job_from_upsert_req(TriggerUpsertReq {
            name: "bad-tz".into(),
            cron: Some("0 9 * * *".into()),
            tz: Some(bad_tz.into()),
            ..Default::default()
        })
        .is_err());
    }

    // Reject invalid quiet_hours (out of range, malformed, equal start/end, unknown field).
    for (start, end) in [
        ("25:00", "07:00"),
        ("22:00", "24:00"),
        ("12:60", "13:00"),
        ("9:00", "10:00"),
        ("07:00", "07:00"),
        ("00:00", "00:00"),
        ("ab:cd", "07:00"),
        ("07:00:00", "08:00"),
    ] {
        assert!(
            ParsedQuietHours::parse(start, end).is_err(),
            "expected error for {start}..{end}"
        );
        assert!(job_from_upsert_req(TriggerUpsertReq {
            name: "bad-qh".into(),
            every_secs: 60,
            quiet_hours: Some(QuietHours {
                start: start.into(),
                end: end.into(),
            }),
            ..Default::default()
        })
        .is_err());
    }
    assert!(serde_json::from_value::<QuietHours>(
        json!({ "start": "22:00", "end": "07:00", "extra": true })
    )
    .is_err());

    // UTC default parity & impossible date.
    let utc = resolve_tz(None).unwrap();
    let every_15 = CronExpr::parse("*/15 9-17 * jan-dec mon-fri").unwrap();
    assert_eq!(
        every_15.next_fire_after_in_tz(1_709_201_705, utc, None),
        every_15.next_fire_after(1_709_201_705)
    );
    assert_eq!(
        CronExpr::parse("0 0 31 2 *")
            .unwrap()
            .next_fire_after_in_tz(1_709_200_800, utc, None),
        None
    );

    // America/Los_Angeles spring-forward (2026-03-08: 01:59:59 PST -> 03:00:00 PDT).
    let la = parse_iana_tz("America/Los_Angeles").unwrap();
    let at_0230 = CronExpr::parse("30 2 * * *").unwrap();
    // From 2026-03-08 01:00 PST (1772960400), 02:30 does not exist -> 2026-03-09 02:30 PDT.
    assert_eq!(
        at_0230.next_fire_after_in_tz(1_772_960_400, la, None),
        Some(1_773_048_600)
    );
    let half_past = CronExpr::parse("30 * * * *").unwrap();
    // 2026-03-08 01:30 PST (1772962200) -> 2026-03-08 03:30 PDT (1772965800).
    assert_eq!(
        half_past.next_fire_after_in_tz(1_772_962_200, la, None),
        Some(1_772_965_800)
    );
    // Mon..Sat 06:35 local shifts cleanly across DST: Sat 2026-03-07 06:35 PST -> Mon 2026-03-09 06:35 PDT.
    let morning = CronExpr::parse("35 6 * * 1-6").unwrap();
    assert!(morning.matches_epoch_secs_in_tz(1_772_894_100, la));
    assert_eq!(
        morning.next_fire_after_in_tz(1_772_894_100, la, None),
        Some(1_773_063_300)
    );

    // America/Los_Angeles fall-back (2026-11-01: 01:30 PDT = 1793521800, 01:30 PST = 1793525400).
    let at_0130 = CronExpr::parse("30 1 * * *").unwrap();
    assert!(at_0130.matches_epoch_secs_in_tz(1_793_521_800, la));
    assert!(at_0130.matches_epoch_secs_in_tz(1_793_525_400, la));
    // Picks earliest occurrence (01:30 PDT) and never double-fires on the repeated 01:30 PST.
    assert_eq!(
        at_0130.next_fire_after_in_tz(1_793_518_200, la, None),
        Some(1_793_521_800)
    );
    assert_eq!(
        at_0130.next_fire_after_in_tz(1_793_521_800, la, None),
        Some(1_793_611_800)
    );
    // Even from inside the second fold (01:00 PST = 1793523600), advances to next day.
    assert_eq!(
        at_0130.next_fire_after_in_tz(1_793_523_600, la, None),
        Some(1_793_611_800)
    );
    assert_eq!(
        half_past.next_fire_after_in_tz(1_793_521_800, la, None),
        Some(1_793_529_000)
    );

    // Same-day quiet_hours [09:00, 17:00).
    let daytime = ParsedQuietHours::parse("09:00", "17:00").unwrap();
    assert!(!daytime.contains_hm(8, 59));
    assert!(daytime.contains_hm(9, 0));
    assert!(daytime.contains_hm(16, 59));
    assert!(!daytime.contains_hm(17, 0));

    // Midnight-spanning quiet_hours [22:00, 07:00) in America/Los_Angeles across DST.
    let overnight = ParsedQuietHours::parse("22:00", "07:00").unwrap();
    assert!(!overnight.contains_epoch_secs(1_772_949_540, la)); // 21:59 PST
    assert!(overnight.contains_epoch_secs(1_772_949_600, la)); // 22:00 PST
    assert!(overnight.contains_epoch_secs(1_772_978_340, la)); // 06:59 PDT
    assert!(!overnight.contains_epoch_secs(1_772_978_400, la)); // 07:00 PDT
    assert_eq!(
        overnight.next_allowed_epoch_secs(1_772_949_540, la),
        Some(1_772_949_540)
    );
    assert_eq!(
        overnight.next_allowed_epoch_secs(1_772_949_600, la),
        Some(1_772_978_400)
    );
    // Quiet window ending inside the spring-forward gap (02:30) resumes at 03:00 PDT.
    let gap_end = ParsedQuietHours::parse("22:00", "02:30").unwrap();
    assert_eq!(
        gap_end.next_allowed_epoch_secs(1_772_963_940, la),
        Some(1_772_964_000)
    );
    // Single allowed minute skipped by spring-forward still resolves on the next day.
    let only_0230 = ParsedQuietHours::parse("02:31", "02:30").unwrap();
    assert_eq!(
        only_0230.next_allowed_epoch_secs(1_772_963_940, la),
        Some(1_773_048_600)
    );
    // Hourly cron at 2026-06-15 21:00 PDT skips 22:00..06:00 and fires at 2026-06-16 07:00 PDT.
    let hourly = CronExpr::parse("0 * * * *").unwrap();
    assert_eq!(
        hourly.next_fire_after_in_tz(1_781_582_400, la, Some(&overnight)),
        Some(1_781_618_400)
    );
    // Cron strictly inside quiet_hours returns None (never fires during quiet hours).
    assert_eq!(
        CronExpr::parse("0 3 * * *")
            .unwrap()
            .next_fire_after_in_tz(1_781_582_400, la, Some(&overnight)),
        None
    );

    // Store-backed upsert normalizes, persists, and rejects invalid tz/quiet_hours.
    let store = impromptu_store::in_memory_store();
    let rt = CronRuntime::with_store(Vec::new(), 5, store.as_hooked_backend()).unwrap();
    assert!(rt
        .upsert_trigger(TriggerUpsertReq {
            name: "bad".into(),
            cron: Some("0 9 * * *".into()),
            tz: Some("Mars/Olympus".into()),
            ..Default::default()
        })
        .is_err());
    let saved = rt
        .upsert_trigger(TriggerUpsertReq {
            name: "brief".into(),
            cron: Some("35 6 * * 1-6".into()),
            tz: Some(" America/Los_Angeles ".into()),
            quiet_hours: Some(QuietHours {
                start: " 22:00 ".into(),
                end: "06:30".into(),
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(saved.job.tz.as_deref(), Some("America/Los_Angeles"));
    assert_eq!(
        saved.job.quiet_hours,
        Some(QuietHours {
            start: "22:00".into(),
            end: "06:30".into(),
        })
    );
    let fetched = rt
        .get_trigger(TriggerGetReq {
            name: Some("brief".into()),
            ..Default::default()
        })
        .unwrap()
        .unwrap();
    assert_eq!(fetched.job.tz, saved.job.tz);
    assert_eq!(fetched.job.quiet_hours, saved.job.quiet_hours);
}

#[test]
fn cron_runtime_deterministic_filter_and_digest_window_coalesce() {
    let rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "alerts".into(),
            signal_only: true,
            filter: Some(CronFilter {
                contains: vec!["ERR".into()],
                not_contains: vec!["ignore".into()],
                json_fields: BTreeMap::from([("/severity".into(), json!("high"))]),
                ..Default::default()
            }),
            dedup_key: Some("{code}".into()),
            digest_window_ms: Some(1_000),
            max_digest_items: Some(2),
            max_digest_bytes: Some(512),
            ..Default::default()
        }],
        5,
    );
    assert!(rt.config_err.is_none());

    // Filtered out by severity != high or not_contains -> zero buffers, zero wakes.
    assert_eq!(
        rt.ingest_signal(
            json!({"job": "alerts", "severity": "low", "code": "A", "text": "ERR minor"}),
            100
        )
        .unwrap(),
        None
    );
    assert_eq!(
        rt.ingest_signal(
            json!({"job": "alerts", "severity": "high", "code": "A", "text": "ERR ignore this"}),
            150
        )
        .unwrap(),
        None
    );
    assert!(rt.flush_due_digests(2_000).is_empty());

    // 4 matching signals across 3 distinct keys -> max_digest_items=2 keeps 2 keys + 1 dropped.
    assert_eq!(
        rt.ingest_signal(
            json!({"job": "alerts", "severity": "high", "code": "disk", "text": "ERR 90%"}),
            1_000
        )
        .unwrap(),
        None
    );
    assert_eq!(
        rt.ingest_signal(
            json!({"job": "alerts", "severity": "high", "code": "disk", "text": "ERR 95%"}),
            1_100
        )
        .unwrap(),
        None
    );
    assert_eq!(
        rt.ingest_signal(
            json!({"job": "alerts", "severity": "high", "code": "oom", "text": "ERR oom"}),
            1_200
        )
        .unwrap(),
        None
    );
    assert_eq!(
        rt.ingest_signal(
            json!({"job": "alerts", "severity": "high", "code": "net", "text": "ERR reset"}),
            1_300
        )
        .unwrap(),
        None
    );

    assert!(rt.flush_due_digests(1_999).is_empty());
    let flushed = rt.flush_due_digests(2_000);
    assert_eq!(flushed.len(), 1);
    let batch = &flushed[0];
    assert_eq!(batch.job, "alerts");
    assert_eq!(batch.extra.get("digest"), Some(&json!(true)));
    assert_eq!(batch.extra.get("count"), Some(&json!(4)));
    assert_eq!(batch.extra.get("unique_keys"), Some(&json!(2)));
    assert_eq!(batch.extra.get("dropped_count"), Some(&json!(1)));
    assert!(
        batch.text.contains("[x2] disk: ERR 95%"),
        "text={}",
        batch.text
    );
    assert!(
        batch.text.contains("[x1] oom: ERR oom"),
        "text={}",
        batch.text
    );
    assert!(
        batch.text.contains("(+1 additional distinct keys dropped)"),
        "text={}",
        batch.text
    );

    assert!(!evaluate_filter(
        Some(&CronFilter {
            equals: Some("READY".into()),
            ..Default::default()
        }),
        "BUSY",
        None
    ));
}

#[tokio::test] // allow_core_test
async fn cron_ndjson_signal_digest_window_and_invalid_cron_fail_closed() {
    let bad_rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "broken".into(),
            cron: Some("not a cron".into()),
            ..Default::default()
        }],
        5,
    );
    assert!(bad_rt
        .config_err
        .as_deref()
        .unwrap_or("")
        .contains("invalid [cron] job 'broken'"));
    let err = bad_rt
        .handle_event("turn.start", json!({}), Some(json!({})))
        .unwrap_err();
    assert!(err.message.contains("invalid [cron] job 'broken'"));

    let (agent_write, plugin_read) = tokio::io::duplex(8192);
    let (plugin_write, agent_read) = tokio::io::duplex(8192);
    let rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "sig".into(),
            signal_only: true,
            filter: Some(CronFilter {
                contains: vec!["ALERT".into()],
                ..Default::default()
            }),
            dedup_key: Some("k-{kind}".into()),
            digest_window_ms: Some(150),
            ..Default::default()
        }],
        5,
    );
    let srv = tokio::spawn(async move { run_plugin_io(plugin_read, plugin_write, rt).await });
    let (emit_tx, mut emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let emit_tx = emit_tx.clone();
            async move {
                let _ = emit_tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                ],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // Send 1 filtered-out signal + 2 matching signals sharing dedup_key via notify.
    for payload in [
        json!({"job": "sig", "kind": "cpu", "text": "ok noise"}),
        json!({"job": "sig", "kind": "cpu", "text": "ALERT 80%"}),
        json!({"job": "sig", "kind": "cpu", "text": "ALERT 90%"}),
    ] {
        peer.notify(
            impromptu_core::plugin::METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: "cron.signal".into(),
                turn: 0,
                payload,
                state: None,
                ..Default::default()
            })
            .unwrap(),
        )
        .await
        .unwrap();
    }

    let em = tokio::time::timeout(Duration::from_secs(3), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(em.kind, "cron._fire");
    let parsed: CronTickPayload = serde_json::from_value(em.payload).unwrap();
    assert_eq!(parsed.job, "sig");
    assert_eq!(parsed.extra.get("count"), Some(&json!(2)));
    assert_eq!(parsed.extra.get("dedup_key"), Some(&json!("k-cpu")));
    assert!(
        parsed.text.contains("[x2] k-cpu: ALERT 90%"),
        "text={}",
        parsed.text
    );
    // Ensure no second stray fire follows.
    assert!(
        tokio::time::timeout(Duration::from_millis(250), emit_rx.recv())
            .await
            .is_err()
    );

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[test]
fn cron_validation_rejects_duplicates_conflicts_and_bounds_direct_dedup() {
    let dup = CronRuntime::from_jobs(
        vec![
            CronJobConfig {
                name: "dup".into(),
                every_secs: 60,
                ..Default::default()
            },
            CronJobConfig {
                name: "dup".into(),
                every_secs: 120,
                ..Default::default()
            },
        ],
        5,
    );
    assert!(dup
        .config_err
        .as_deref()
        .unwrap_or("")
        .contains("duplicate job name"));

    let conflict_sig = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "s".into(),
            signal_only: true,
            every_secs: 10,
            ..Default::default()
        }],
        5,
    );
    assert!(conflict_sig
        .config_err
        .as_deref()
        .unwrap_or("")
        .contains("signal_only = true"));

    let conflict_both = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "b".into(),
            every_secs: 10,
            cron: Some("* * * * *".into()),
            ..Default::default()
        }],
        5,
    );
    assert!(conflict_both
        .config_err
        .as_deref()
        .unwrap_or("")
        .contains("cannot set both"));

    let multi = CronRuntime::from_jobs(
        vec![
            CronJobConfig {
                name: "hb".into(),
                every_secs: 60,
                ..Default::default()
            },
            CronJobConfig {
                name: "alerts".into(),
                signal_only: true,
                ..Default::default()
            },
        ],
        5,
    );
    let err = multi
        .ingest_signal(json!({"text": "no job"}), 100)
        .unwrap_err();
    assert!(err.message.contains("missing `job`"));

    // cmd JSON stdout fallback in resolve_dedup_key when payload is None.
    assert_eq!(
        resolve_dedup_key(Some("host-{host}"), "j", "{\"host\":\"db1\"}", None),
        "host-db1"
    );

    // Bounded FIFO capacity on direct dedup state.
    let mut buf = DigestBuffer::default();
    for i in 0..(MAX_DIRECT_DEDUP_ENTRIES + 50) {
        assert!(buf.accept_direct("j", &format!("k-{i}"), "same"));
    }
    assert!(buf.accept_direct("j", "k-0", "same"));
    assert!(!buf.accept_direct("j", &format!("k-{}", MAX_DIRECT_DEDUP_ENTRIES + 49), "same"));
    assert!(buf.accept_direct(
        "j",
        &format!("k-{}", MAX_DIRECT_DEDUP_ENTRIES + 49),
        "changed"
    ));
}

#[tokio::test] // allow_core_test
async fn cron_signal_routes_directly_when_scheduled_job_has_no_digest_window() {
    let (agent_write, plugin_read) = tokio::io::duplex(8192);
    let (plugin_write, agent_read) = tokio::io::duplex(8192);
    let rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "sched".into(),
            every_secs: 3600,
            dedup_key: Some("{code}".into()),
            ..Default::default()
        }],
        5,
    );
    let srv = tokio::spawn(async move { run_plugin_io(plugin_read, plugin_write, rt).await });
    let (emit_tx, mut emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let emit_tx = emit_tx.clone();
            async move {
                let _ = emit_tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                ],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // Two identical signals on same dedup_key -> only 1 immediate cron._fire.
    for _ in 0..2 {
        peer.notify(
            impromptu_core::plugin::METHOD_EVENT_OBSERVE,
            serde_json::to_value(EventParams {
                kind: "cron.signal".into(),
                turn: 0,
                payload: json!({"job": "sched", "code": "disk", "text": "90% full"}),
                state: None,
                ..Default::default()
            })
            .unwrap(),
        )
        .await
        .unwrap();
    }
    let em = tokio::time::timeout(Duration::from_secs(2), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(em.kind, "cron._fire");
    let parsed: CronTickPayload = serde_json::from_value(em.payload).unwrap();
    assert_eq!(parsed.job, "sched");
    assert_eq!(parsed.extra.get("dedup_key"), Some(&json!("disk")));
    assert!(
        tokio::time::timeout(Duration::from_millis(150), emit_rx.recv())
            .await
            .is_err()
    );

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn presence_backoff_scales_idle_intervals_respects_urgent_and_resets_on_signal() {
    use impromptu_automations::{
        effective_interval_secs, generate_cheap_title, AutoTitleRequest, PresenceState,
    };

    let routine = CronJobConfig {
        name: "routine".into(),
        every_secs: 10,
        presence_aware: true,
        idle_backoff_multiplier: Some(2),
        max_idle_backoff_secs: Some(60),
        stale_presence_ms: Some(5_000),
        ..Default::default()
    };
    let urgent = CronJobConfig {
        name: "urgent".into(),
        urgent: true,
        ..routine.clone()
    };

    let mut presence = PresenceState::default();
    assert_eq!(effective_interval_secs(10, &routine, &presence, 10_000), 10);
    presence.idle_streak = 1;
    assert_eq!(effective_interval_secs(10, &routine, &presence, 10_000), 20);
    presence.idle_streak = 2;
    assert_eq!(effective_interval_secs(10, &routine, &presence, 10_000), 40);
    presence.idle_streak = 5;
    assert_eq!(effective_interval_secs(10, &routine, &presence, 10_000), 60);
    // Urgent job ignores idle backoff completely.
    assert_eq!(effective_interval_secs(10, &urgent, &presence, 10_000), 10);

    // Active presence within stale window resets streak and restores base interval.
    assert!(presence.update_from_signal(
        &json!({"kind": "presence", "active": true, "active_clients": 2, "last_seen_ms": 12_000}),
        12_000
    ));
    assert_eq!(presence.idle_streak, 0);
    assert_eq!(effective_interval_secs(10, &routine, &presence, 14_000), 10);
    // Stale presence past 5_000ms falls back to idle cadence.
    presence.idle_streak = 2;
    assert_eq!(effective_interval_secs(10, &routine, &presence, 20_000), 40);

    // Per-job idle_streak scoping: fast job ticks do NOT inflate slow job backoff, and
    // cron-expression cadence (e.g., 300s) scales cleanly from its own base cadence.
    let mut scoped = PresenceState::default();
    scoped.note_idle("fast");
    scoped.note_idle("fast");
    let slow_cron = CronJobConfig {
        name: "slow-cron".into(),
        cron: Some("*/5 * * * *".into()),
        presence_aware: true,
        idle_backoff_multiplier: Some(2),
        max_idle_backoff_secs: Some(3600),
        ..Default::default()
    };
    assert_eq!(effective_interval_secs(300, &slow_cron, &scoped, 10_000), 300);
    scoped.note_idle("slow-cron");
    assert_eq!(effective_interval_secs(300, &slow_cron, &scoped, 10_000), 600);

    // Validation rejects 0 multipliers/bounds.
    let bad_rt = CronRuntime::from_jobs(
        vec![CronJobConfig {
            name: "bad".into(),
            every_secs: 5,
            idle_backoff_multiplier: Some(0),
            ..Default::default()
        }],
        5,
    );
    assert!(bad_rt.config_err.is_some());

    // End-to-end NDJSON `cron.signal` presence wakeup wakes a backed-off job immediately.
    let (agent_write, plugin_read) = tokio::io::duplex(8192);
    let (plugin_write, agent_read) = tokio::io::duplex(8192);
    let job_cfg = CronJobConfig {
        name: "poll".into(),
        every_secs: 1,
        prompt: Some("Please check cluster latency on node-7".into()),
        presence_aware: true,
        idle_backoff_multiplier: Some(30),
        max_idle_backoff_secs: Some(60),
        auto_title: true,
        max_ticks: Some(1),
        ..Default::default()
    };
    let rt = CronRuntime::from_jobs(vec![job_cfg.clone()], 5);
    // Pre-seed idle streak so the job starts backed off to 30s unless woken by presence.
    rt.update_presence(false, Some(0), 1);
    rt.note_idle_tick(&job_cfg, 2);
    let srv = tokio::spawn(async move { run_plugin_io(plugin_read, plugin_write, rt).await });
    let (emit_tx, mut emit_rx) = tokio::sync::mpsc::unbounded_channel::<EmitMsg>();
    let mut host_reg = RpcRegistry::new();
    host_reg
        .register_notify(METHOD_EVENT_EMIT, move |msg: EmitMsg| {
            let emit_tx = emit_tx.clone();
            async move {
                let _ = emit_tx.send(msg);
                Ok(())
            }
        })
        .unwrap();
    let peer = RpcPeer::spawn(BufReader::new(agent_read), agent_write, host_reg);
    let _: HelloReply = peer
        .call_typed(
            METHOD_PLUGIN_HELLO,
            &HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                agent_id: "test-agent".into(),
                runtime_id: 1,
                granted: vec![
                    "events.blocking".into(),
                    "events.observe".into(),
                    "events.emit".into(),
                ],
                ..Default::default()
            },
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();

    // Sleep slightly past 1s base interval while backed off (30s), then send active presence signal.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert!(emit_rx.try_recv().is_err(), "idle backed-off job must not fire at 1.1s");
    peer.notify(
        impromptu_core::plugin::METHOD_EVENT_OBSERVE,
        serde_json::to_value(EventParams {
            kind: "cron.signal".into(),
            turn: 0,
            payload: json!({"kind": "presence", "active": true, "active_clients": 1}),
            state: None,
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();

    let em = tokio::time::timeout(Duration::from_secs(2), emit_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(em.kind, "cron._fire");
    let tick: CronTickPayload = serde_json::from_value(em.payload).unwrap();
    assert_eq!(tick.job, "poll");
    assert_eq!(
        tick.extra.get("title"),
        Some(&json!(
            generate_cheap_title(&AutoTitleRequest {
                text: Some("Please check cluster latency on node-7".into()),
                ..Default::default()
            })
            .unwrap()
            .title
        ))
    );

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams {
            reason: "done".into(),
        })
        .unwrap(),
    )
    .await
    .unwrap();
    drop(peer);
    srv.await.unwrap().unwrap();
}

#[tokio::test] // allow_core_test
async fn cheap_auto_title_preserves_manual_titles_and_falls_back_cleanly() {
    use impromptu_automations::{auto_title, generate_cheap_title, AutoTitleRequest, AutoTitleSource};
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Deterministic heuristic strips markdown/filler, handles multi-byte UTF-8 safely, and respects max_chars.
    let heur = generate_cheap_title(&AutoTitleRequest {
        text: Some("## Please inspect why cron digest stalled on large payloads.\nExtra details".into()),
        max_chars: Some(36),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(heur.source, AutoTitleSource::Heuristic);
    assert!(!heur.skipped_existing);
    assert!(heur.title.chars().count() <= 36);
    assert!(!heur.title.to_lowercase().starts_with("please "));

    let utf8_heur = generate_cheap_title(&AutoTitleRequest {
        text: Some("🚀 日本語テスト fix cron UTF-8 slicing".into()),
        max_chars: Some(40),
        ..Default::default()
    })
    .unwrap();
    assert!(utf8_heur.title.starts_with("🚀 日本語テスト"));

    // Manual/non-empty title is NEVER overwritten, and model is called 0 times.
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let counting_model = TestModel::dynamic(move |_| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        Ok(ModelReply { text: "Ignored model title".into(), ..Default::default() })
    });
    let kept = auto_title(
        &AutoTitleRequest {
            existing_title: Some("  Pinned Manual Title  ".into()),
            text: Some("Please generate a different title".into()),
            ..Default::default()
        },
        Some(&counting_model),
        Context::default().cancel,
    )
    .await
    .unwrap();
    assert_eq!(kept.title, "Pinned Manual Title");
    assert_eq!(kept.source, AutoTitleSource::SkippedExisting);
    assert!(kept.skipped_existing);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Cheap model refines untitled threads and prefers user message over earlier assistant greeting.
    let seen_prompt = Arc::new(std::sync::Mutex::new(String::new()));
    let seen_prompt_c = Arc::clone(&seen_prompt);
    let model_ok = TestModel::dynamic(move |msgs| {
        *seen_prompt_c.lock().unwrap() = msgs.last().map(|m| m.content.clone()).unwrap_or_default();
        Ok(ModelReply { text: "Fix Cron Presence Backoff".into(), ..Default::default() })
    });
    let titled = auto_title(
        &AutoTitleRequest {
            messages: vec![
                Message { role: "model".into(), content: "Hello! How can I help?".into(), ..Default::default() },
                Message::user("Investigate exponential backoff on idle browser sessions"),
            ],
            ..Default::default()
        },
        Some(&model_ok),
        Context::default().cancel,
    )
    .await
    .unwrap();
    assert_eq!(titled.title, "Fix Cron Presence Backoff");
    assert_eq!(titled.source, AutoTitleSource::Model);
    assert_eq!(
        *seen_prompt.lock().unwrap(),
        "Investigate exponential backoff on idle browser sessions"
    );

    // Model failure falls back cleanly to deterministic heuristic title.
    let model_err = TestModel::dynamic(|_| Err("quota exceeded".into()));
    let fallback = auto_title(
        &AutoTitleRequest {
            text: Some("Debug flaky SSE reconnect".into()),
            ..Default::default()
        },
        Some(&model_err),
        Context::default().cancel,
    )
    .await
    .unwrap();
    assert_eq!(fallback.title, "Debug flaky SSE reconnect");
    assert_eq!(fallback.source, AutoTitleSource::Heuristic);

    // Pre-cancelled token aborts model call cleanly.
    let tok = Context::default().cancel;
    tok.cancel();
    let cancelled = auto_title(
        &AutoTitleRequest {
            text: Some("Something".into()),
            ..Default::default()
        },
        Some(&model_ok),
        tok,
    )
    .await;
    assert_eq!(cancelled.unwrap_err(), "cancelled");
}

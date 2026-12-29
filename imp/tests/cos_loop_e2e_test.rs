//! End-to-end integration test for CoS C2:
//! - Validates & reconciles all 4 real opt-in OSS `cos.toml` sidecars
//!   (`packages/{tasks,flywheel,github,media}/cos.toml`) on a real
//!   `MemoryBackend` + `DeclarativePolicyEngine` + `LeaseValidator`.
//! - Verifies `imp pkg` seals `cos.toml` as an `asset` entry.
//! - Verifies `bind_cos_protocol_if_enabled` (`default_enabled = false` 0-DDL,
//!   `InboxBinder::bind_with_store`, `route_and_dispatch` for `Spawn`/`Cancel`).
//! - Runs all 4 real OSS sidecar loops (including the full `github.issue_followup`
//!   `T0`–`T9` lifecycle trace + quiet `tasks`/`flywheel`/`media` ticks) on
//!   **one** multiplexed `imp-cos-pump` thread with `0` `knowledge` nodes.

use impromptu::bind_cos_protocol_if_enabled;
use impromptu::pkg::archive::collect_package_files;
use impromptu::runtime::{InboxBinder, ProtocolActionDispatcher};
use impromptu_core::pkg::{sha256_hex_bytes, TrustRing};
use impromptu_core::protocol::Event;
use impromptu_core::state::{
    CommitMeta, CommitOp, CommitProvenance, OpStatusKind, StoreRead, StoreReadResult,
    AGENT_COMMAND_KIND, EDGE_COMMAND_ASSIGNED_TO, LEASE_NODE_KIND,
};
use impromptu_core::tool::DoorClass;
use impromptu_core::types::{IfcLabel, TrustClass};
use impromptu_cos::{
    handle_cos_control, parse_and_validate_cos_manifest, reconcile_catalog, ActingMode,
    ActuateDraftRequest, ActuateOutput, AgentContextMode, AgentStepRequest, CausationMeta,
    ContributorSource, CosControlAction, CosControlReq, CosDraft, CosErrorCode, CosLoopEngine,
    CosLoopRun, CosProtocolConfig, CosPumpConfig, CosStepExecutor, CosTriggerEnvelope,
    EventMatcher, FlushOpts, HumanPreviewSpec, IngressRoute, LoopOutcome, LoopRunStatus,
    LoopTransition, ProbeStepRequest, StagePolicy, StartRunRequest, StepError, StepOutput,
    StepUsage, TriggerTier, WakeDeliveryOutcome, COS_MANIFEST_FILE, COS_NAMESPACE,
    EDGE_KIND_INBOX_FOR, EVENT_SCOPE_PAUSED, EVENT_STEP_SPAWN, NODE_KIND_CRON_TRIGGER,
    NODE_KIND_DRAFT, NODE_KIND_INBOX, NODE_KIND_LOOP_BINDING, PAUSE_REASON_SCOPE_PAUSED,
};
use impromptu_store::policy::{
    apply_bundle_overlay_strict, commit_policy_bundle_cas, parse_policy_overlay_value,
    register_declarative_policy_pipeline, register_lease_commit_pipeline, PolicyDocBundle,
    PolicyTenancyMode,
};
use impromptu_store::{
    Caller, ColSpec, ColType, MemoryBackend, SqlVal, Store, TableSpec, OMITTED_ACTOR,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;
use tempfile::tempdir;

const POLICY_OVERLAY_JSON: &str = include_str!("../../packages/cos/protocol/policy.overlay.json");
const TASKS_COS_TOML: &str = include_str!("../../packages/tasks/cos.toml");
const FLYWHEEL_COS_TOML: &str = include_str!("../../packages/flywheel/cos.toml");
const GITHUB_COS_TOML: &str = include_str!("../../packages/github/cos.toml");
const MEDIA_COS_TOML: &str = include_str!("../../packages/media/cos.toml");

const SIDECARS: &[(&str, &str, &str)] = &[
    ("tasks", "commitment_and_wait_nudge", TASKS_COS_TOML),
    ("flywheel", "friction_and_stall_watch", FLYWHEEL_COS_TOML),
    ("github", "issue_followup", GITHUB_COS_TOML),
    ("media", "digest_curation", MEDIA_COS_TOML),
];

const OWNER: &str = "human:alice";
const COS_ACTOR: &str = "agent:cos";
const BASE_MS: i64 = 1_800_000_000_000;

fn make_store() -> (Arc<AtomicI64>, Arc<Store>) {
    let clock = Arc::new(AtomicI64::new(BASE_MS));
    let cc = Arc::clone(&clock);
    let mem = Arc::new(MemoryBackend::new().with_clock(Arc::new(move || cc.load(Ordering::SeqCst))));
    let store = Store::from_backend(mem);
    register_declarative_policy_pipeline(&store).expect("policy pipeline");
    register_lease_commit_pipeline(&store).expect("lease pipeline");
    store
        .ensure_table_spec(
            &TableSpec::new(
                "store_members",
                "principal",
                vec![
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("role", ColType::Text),
                    ColSpec::new("status", ColType::Text),
                ],
            )
            .with_versioned(true),
        )
        .expect("store_members");
    let mut vals = BTreeMap::new();
    vals.insert("principal".into(), SqlVal::Text(OWNER.into()));
    vals.insert("role".into(), SqlVal::Text("owner".into()));
    vals.insert("status".into(), SqlVal::Text("active".into()));
    store
        .commit_with_meta(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(OWNER.into()),
                values: vals,
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("seed owner");

    let raw: Value = serde_json::from_str(POLICY_OVERLAY_JSON).expect("overlay json");
    let parsed = parse_policy_overlay_value(&raw).expect("parse overlay");
    let mut bundle = PolicyDocBundle::default();
    bundle.graph_schema.enforce_registered_schemas = true;
    bundle.graph_schema.require_non_empty_edge_kinds = true;
    for kind in [
        NODE_KIND_CRON_TRIGGER,
        LEASE_NODE_KIND,
        NODE_KIND_INBOX,
        AGENT_COMMAND_KIND,
        "policy",
        "system",
    ] {
        bundle
            .graph_schema
            .nodes
            .push(serde_json::from_value(json!({ "kind": kind })).unwrap());
    }
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": EDGE_KIND_INBOX_FOR,
            "from_kinds": [NODE_KIND_INBOX],
            "to_kinds": [NODE_KIND_DRAFT, "cos.loop_run", "cos.commitment"]
        }))
        .unwrap(),
    );
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": impromptu_cos::EDGE_KIND_RESOLVES,
            "from_kinds": [NODE_KIND_INBOX, NODE_KIND_DRAFT],
            "to_kinds": [NODE_KIND_INBOX, NODE_KIND_DRAFT, "cos.commitment"]
        }))
        .unwrap(),
    );
    bundle.graph_schema.edges.push(
        serde_json::from_value(json!({
            "kind": EDGE_COMMAND_ASSIGNED_TO,
            "from_kinds": [AGENT_COMMAND_KIND],
            "to_kinds": []
        }))
        .unwrap(),
    );
    bundle.rbac.enabled = true;
    bundle.rbac.members_table = Some("store_members".into());
    bundle.rbac.tenancy = Some(PolicyTenancyMode::SingleUser {
        owner: OWNER.into(),
    });
    apply_bundle_overlay_strict(&mut bundle, COS_NAMESPACE, &parsed).expect("apply overlay");
    commit_policy_bundle_cas(&store, &Caller::new(OWNER), &bundle, true).expect("commit bundle");
    (clock, Arc::new(store))
}

fn enable_binding(store: &Store, scope_id: &str, pkg: &str, loop_id: &str, sha: &str) -> String {
    let binding_id = format!("cos:binding:{scope_id}:{pkg}:{loop_id}");
    store
        .commit_with_meta(
            &Caller::new(OWNER),
            &[],
            &[CommitOp::PutNode {
                id: Some(binding_id.clone()),
                tags: vec![NODE_KIND_LOOP_BINDING.into(), "status:active".into()],
                owner: OWNER.into(),
                body: json!({
                    "scope_id": scope_id,
                    "loop_def_id": format!("cos:loop_def:{pkg}:{loop_id}"),
                    "enabled": true,
                    "approved_by": OWNER,
                    "approved_sha256": sha,
                }),
            }],
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("enable binding");
    binding_id
}

fn read_run(store: &Store, run_id: &str) -> (LoopRunStatus, CosLoopRun) {
    let node = store.node_get(run_id).unwrap().expect("run exists");
    let st = node
        .tags
        .iter()
        .find_map(|t| t.strip_prefix("status:").and_then(LoopRunStatus::parse))
        .expect("status tag");
    let run: CosLoopRun = serde_json::from_value(node.body).expect("decode run");
    (st, run)
}

#[derive(Default)]
struct RecordingDispatcher {
    spawns: Mutex<Vec<(String, String, Value)>>,
    cancels: Mutex<Vec<(String, String, String)>>,
}

impl ProtocolActionDispatcher for RecordingDispatcher {
    fn dispatch_spawn(
        &self,
        namespace: &str,
        _actor: &str,
        scope_id: &str,
        spec: &Value,
    ) -> Result<(), String> {
        self.spawns.lock().unwrap().push((
            namespace.to_string(),
            scope_id.to_string(),
            spec.clone(),
        ));
        Ok(())
    }

    fn dispatch_cancel(
        &self,
        namespace: &str,
        _actor: &str,
        target: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.cancels.lock().unwrap().push((
            namespace.to_string(),
            target.to_string(),
            reason.to_string(),
        ));
        Ok(())
    }
}

struct MultiLoopExecutor {
    threads: Arc<Mutex<HashSet<ThreadId>>>,
    gh_probes: Arc<AtomicUsize>,
    gh_agents: Arc<AtomicUsize>,
    gh_actuates: Arc<AtomicUsize>,
    quiet_probes: Arc<Mutex<BTreeSet<String>>>,
}

impl CosStepExecutor for MultiLoopExecutor {
    fn execute_probe(&self, req: &ProbeStepRequest) -> Result<StepOutput, StepError> {
        self.threads.lock().unwrap().insert(std::thread::current().id());
        assert_eq!(req.acting_mode, ActingMode::AgentSelf);
        match req.step.tool.as_str() {
            "github_issue_get" => {
                let n = self.gh_probes.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(StepOutput::new(LoopTransition::WaitForEvent {
                        matcher: EventMatcher {
                            trigger_id: "github.issue_activity".into(),
                            event_kinds: vec![],
                            subject_key: Some("acme-repo-412".into()),
                        },
                        timeout_ms: 86_400_000,
                        on_event: "check".into(),
                        on_timeout: "draft_reply".into(),
                    }))
                } else {
                    Ok(StepOutput::new(LoopTransition::Goto {
                        step: "draft_reply".into(),
                        delay_ms: 0,
                        reason: "follow up".into(),
                    }))
                }
            }
            other @ ("task_readiness" | "flywheel_health_status" | "media_status") => {
                self.quiet_probes.lock().unwrap().insert(other.to_string());
                Ok(StepOutput::new(LoopTransition::Done {
                    outcome: LoopOutcome::NoAction,
                    summary: "quiet".into(),
                })
                .with_usage(StepUsage {
                    quiet: true,
                    ..Default::default()
                }))
            }
            other => panic!("unexpected probe tool {other}"),
        }
    }

    fn execute_agent(&self, req: &AgentStepRequest) -> Result<StepOutput, StepError> {
        self.threads.lock().unwrap().insert(std::thread::current().id());
        self.gh_agents.fetch_add(1, Ordering::SeqCst);
        assert_eq!(req.acting_mode, ActingMode::AgentSelf);
        assert_eq!(req.context_mode, AgentContextMode::Clear);
        assert!(!req.allowed_tools.contains(&"github_issue_comment".to_string()));
        let mut payload = Map::new();
        payload.insert("repo".into(), json!("acme/repo"));
        payload.insert("issue_number".into(), json!(412));
        payload.insert("body".into(), json!("Thanks — following up!"));
        Ok(StepOutput::new(LoopTransition::PauseForHuman {
            preview: HumanPreviewSpec {
                target_tool: "github_issue_comment".into(),
                payload,
                preview_summary: "Reply to acme/repo#412".into(),
                approver_principal: OWNER.into(),
                stage_policy: Some(StagePolicy::AlwaysReview),
                trust_class: None,
                draft_suffix: Some("d-91".into()),
            },
            on_approve: "send_approved".into(),
            on_reject: "check".into(),
            on_edit: None,
            expires_ms: None,
        })
        .with_usage(StepUsage {
            tokens: 3_600,
            ..Default::default()
        }))
    }

    fn execute_actuate_draft(&self, req: &ActuateDraftRequest) -> Result<ActuateOutput, StepError> {
        self.threads.lock().unwrap().insert(std::thread::current().id());
        self.gh_actuates.fetch_add(1, Ordering::SeqCst);
        assert_eq!(req.execution_door, DoorClass::OneWay);
        assert_eq!(req.draft.target_tool, "github_issue_comment");
        assert_eq!(req.approved_by, OWNER);
        Ok(ActuateOutput {
            transition: LoopTransition::Done {
                outcome: LoopOutcome::Completed,
                summary: "posted".into(),
            },
            result: json!({ "id": 42 }),
            usage: StepUsage::default(),
        })
    }
}

fn gh_comment(seq: u64, now_ms: i64) -> CosTriggerEnvelope {
    CosTriggerEnvelope {
        store_seq: seq,
        event_kind: "github.comment.synced".into(),
        trigger_id: "github.issue_activity".into(),
        scope_id: "proj-alpha".into(),
        subject_key: Some("acme-repo-412".into()),
        dedupe_key: format!("gh:acme/repo:412:{seq}"),
        provenance: CommitProvenance::UntrustedData,
        actor: "agent:github".into(),
        initiating_principal: None,
        ifc_label: IfcLabel::workspace_wide(TrustClass::UntrustedExternal),
        causation: CausationMeta::from_root(seq),
        tier: TriggerTier::Digest,
        payload_ref: None,
        payload: json!({ "issue_key": "acme-repo-412", "seq": seq }),
        occurred_at_ms: now_ms,
    }
}

#[test]
fn four_oss_sidecars_validate_pack_bind_dispatch_and_run_on_one_pump() {
    let (clock, store) = make_store();
    let tmp = tempdir().unwrap();

    // 1. Validate all 4 real OSS cos.toml sidecars via C0 validator + collect_package_files.
    let mut sources = Vec::new();
    let mut shas = BTreeMap::new();
    for &(pkg, expected_loop, raw) in SIDECARS {
        let validated = parse_and_validate_cos_manifest(raw, TrustRing::Ring1a, Some(pkg))
            .unwrap_or_else(|e| panic!("{pkg}/cos.toml failed validation: {e}"));
        assert_eq!(validated.manifest.provider, pkg);
        assert_eq!(validated.manifest.loops.len(), 1);
        let lp = &validated.manifest.loops[0];
        assert_eq!(lp.id, expected_loop);
        assert!(!lp.default_enabled, "{pkg} must be default_enabled = false");
        assert_eq!(lp.acting_mode, ActingMode::AgentSelf);
        assert!(validated.graphs[expected_loop].max_nesting_depth <= 2);

        let dir = tmp.path().join(pkg);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(COS_MANIFEST_FILE), raw).unwrap();
        let sha = sha256_hex_bytes(raw.as_bytes());
        shas.insert(pkg, sha.clone());
        sources.push(ContributorSource {
            name: pkg.into(),
            version: "0.1.0".into(),
            ring: TrustRing::Ring1a,
            pkg_dir: Some(dir),
            enabled: true,
            expected_cos_sha256: Some(sha),
            verification_error: None,
        });
    }

    // Confirm `collect_package_files` picks up `cos.toml` when packing a package dir.
    let pack_dir = tmp.path().join("media_pack");
    fs::create_dir_all(pack_dir.join("skill/media")).unwrap();
    fs::write(
        pack_dir.join("package.toml"),
        "schema_version = 2\nname = \"media\"\nversion = \"0.1.0\"\n[slots.skill]\ndir = \"skill\"\n",
    )
    .unwrap();
    fs::write(pack_dir.join("skill/media/SKILL.md"), "# media\n").unwrap();
    fs::write(pack_dir.join(COS_MANIFEST_FILE), MEDIA_COS_TOML).unwrap();
    let collected = collect_package_files(&pack_dir, false).expect("collect package files");
    assert!(
        collected.iter().any(|(rel, _, _)| rel == COS_MANIFEST_FILE),
        "cos.toml must be collected for sealing"
    );

    // 2. Default-disabled bind_cos_protocol_if_enabled -> Ok(None), 0 DDL, 0 bindings.
    let mut binder = InboxBinder::new();
    let disabled_cfg = tmp.path().join("disabled.toml");
    fs::write(&disabled_cfg, "").unwrap();
    let none = bind_cos_protocol_if_enabled(
        &mut binder,
        store.clone(),
        Some(&disabled_cfg),
        CosProtocolConfig::new(COS_ACTOR, "boot-b", "store-e2e"),
    )
    .expect("disabled bind");
    assert!(none.is_none());
    assert!(
        store
            .read(StoreRead::TableGet {
                table: "cos_timers".into(),
                pk: SqlVal::Text("x".into()),
            })
            .is_err(),
        "disabled bind must not create cos_timers DDL"
    );

    // 3. Reconcile all 4 sidecars via C1b Catalog Reconciler (idempotent 0-write rerun).
    let rep1 = reconcile_catalog(store.as_ref(), COS_ACTOR, true, &sources, BASE_MS)
        .expect("reconcile 4 sidecars");
    assert!(rep1.diagnostics.is_empty(), "{:?}", rep1.diagnostics);
    assert_eq!(rep1.upserted_loops, 4);
    assert_eq!(rep1.upserted_triggers, 5);
    let rep2 = reconcile_catalog(store.as_ref(), COS_ACTOR, true, &sources, BASE_MS + 1)
        .expect("reconcile idempotent");
    assert_eq!(rep2.upserted_loops, 0);
    assert_eq!(rep2.upserted_triggers, 0);

    // 4. Enable cos in config -> bind_cos_protocol_if_enabled injects Arc<dyn StoreBackend>.
    let enabled_cfg = tmp.path().join("enabled.toml");
    fs::write(&enabled_cfg, "[packages.cos]\nenabled = true\n").unwrap();
    let mut pcfg = CosProtocolConfig::new(COS_ACTOR, "boot-b", "store-e2e");
    pcfg.pump.poll_interval = Duration::from_secs(60);
    let bound = bind_cos_protocol_if_enabled(&mut binder, store.clone(), Some(&enabled_cfg), pcfg)
        .expect("enabled bind")
        .expect("cos bound");
    assert_eq!(bound.bound.namespace, COS_NAMESPACE);
    assert_eq!(bound.bound.qualified_agent_id, "cos:coordinator");
    assert_eq!(bound.bound.inbox_topic, "inbox:cos:coordinator");

    // 5. Enable bindings for all 4 real OSS loops; verify Spawn/Cancel via InboxBinder.
    let mut bindings = BTreeMap::new();
    for &(pkg, loop_id, _) in SIDECARS {
        bindings.insert(
            pkg,
            enable_binding(&store, "proj-alpha", pkg, loop_id, &shas[pkg]),
        );
    }
    let boot_a = CosLoopEngine::new(
        store.clone(),
        CosPumpConfig::new(COS_ACTOR, "boot-a", "store-e2e"),
    )
    .unwrap();
    let (spawn_run, _) = boot_a
        .start_run(&StartRunRequest {
            scope_id: "proj-alpha".into(),
            binding_id: bindings["github"].clone(),
            loop_def_id: "cos:loop_def:github:issue_followup".into(),
            subject_key: Some("spawn-check".into()),
            initial_trust_class: TrustClass::UntrustedExternal,
            causation: None,
        })
        .unwrap();
    let sc = boot_a.claim_step(&spawn_run).unwrap().unwrap();
    boot_a
        .complete_step(
            &sc,
            &StepOutput::new(LoopTransition::Goto {
                step: "draft_reply".into(),
                delay_ms: 0,
                reason: "test spawn".into(),
            }),
        )
        .unwrap();
    let dispatcher = RecordingDispatcher::default();
    let (_out, drep) = binder
        .route_and_dispatch(
            &Event {
                topic: "cos.loop".into(),
                kind: EVENT_STEP_SPAWN.into(),
                seq: 1,
                sender: Some(COS_ACTOR.into()),
                payload: json!({ "run_id": spawn_run }),
            },
            &dispatcher,
        )
        .expect("route spawn");
    assert_eq!(drep.spawned, 1);
    {
        let spawns = dispatcher.spawns.lock().unwrap();
        let spec = &spawns[0].2;
        assert_eq!(spec["acting_mode"], "agent_self");
        assert_eq!(spec["context_mode"], "clear");
        assert_eq!(spec["max_door"], "read");
        let tools: Vec<&str> = spec["allowed_tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(!tools.contains(&"github_issue_comment"));
    }
    // Pause scope -> cos.step.spawn emits Cancel (0 Spawn); cos.scope.paused emits Cancel.
    let mut pause = CosControlReq::human(CosControlAction::PauseScope, OWNER);
    pause.scope_id = Some("proj-alpha".into());
    handle_cos_control(store.as_ref(), &pause, BASE_MS).unwrap();
    let (_out, drep2) = binder
        .route_and_dispatch(
            &Event {
                topic: "cos.loop".into(),
                kind: EVENT_STEP_SPAWN.into(),
                seq: 2,
                sender: Some(COS_ACTOR.into()),
                payload: json!({ "run_id": spawn_run }),
            },
            &dispatcher,
        )
        .expect("route spawn paused");
    assert_eq!((drep2.spawned, drep2.cancelled), (0, 1));
    let (_out, drep3) = binder
        .route_and_dispatch(
            &Event {
                topic: "cos.loop".into(),
                kind: EVENT_SCOPE_PAUSED.into(),
                seq: 3,
                sender: Some(OWNER.into()),
                payload: json!({ "scope_id": "proj-alpha" }),
            },
            &dispatcher,
        )
        .expect("route scope paused");
    assert!(drep3.cancelled >= 1);
    let mut cancel_spawn = CosControlReq::human(CosControlAction::CancelRun, OWNER);
    cancel_spawn.run_id = Some(spawn_run);
    handle_cos_control(store.as_ref(), &cancel_spawn, BASE_MS).unwrap();
    let mut resume = CosControlReq::human(CosControlAction::ResumeScope, OWNER);
    resume.scope_id = Some("proj-alpha".into());
    handle_cos_control(store.as_ref(), &resume, BASE_MS).unwrap();

    // 6. Start quiet singleton runs for tasks, flywheel, media + full github T0–T9 on ONE pump!
    for &(pkg, loop_id, _) in SIDECARS {
        if pkg == "github" {
            continue;
        }
        boot_a
            .start_run(&StartRunRequest {
                scope_id: "proj-alpha".into(),
                binding_id: bindings[pkg].clone(),
                loop_def_id: format!("cos:loop_def:{pkg}:{loop_id}"),
                subject_key: None,
                initial_trust_class: TrustClass::InternalTool,
                causation: None,
            })
            .unwrap();
    }

    // T0: github.comment.synced seq=101 -> 120s coalesce -> R ready at check.
    let route = IngressRoute::new("github.issue_followup", "github", "proj-alpha");
    boot_a
        .ingress()
        .ingest(&gh_comment(101, BASE_MS), &route, BASE_MS)
        .unwrap();
    let t1_ms = BASE_MS + 120_000;
    clock.store(t1_ms, Ordering::SeqCst);
    let empty = BTreeSet::new();
    let flush = boot_a
        .ingress()
        .flush_due(
            &FlushOpts {
                limit: 10,
                min_cooldown_ms: 0,
                paused_scopes: &empty,
                disabled_providers: &empty,
                emit_events: false,
            },
            t1_ms,
        )
        .unwrap();
    let gh_run = match boot_a.deliver_wake(&flush.wakes[0]).unwrap() {
        WakeDeliveryOutcome::Started { run_id } => run_id,
        other => panic!("expected Started, got {other:?}"),
    };
    // T1: boot-A claims f=1, SIGKILL mid-step.
    let claim_a = boot_a.claim_step(&gh_run).unwrap().unwrap();
    assert_eq!(claim_a.lease.fencing_token, 1);

    let threads = Arc::new(Mutex::new(HashSet::new()));
    let gh_probes = Arc::new(AtomicUsize::new(0));
    let gh_agents = Arc::new(AtomicUsize::new(0));
    let gh_actuates = Arc::new(AtomicUsize::new(0));
    let quiet_probes = Arc::new(Mutex::new(BTreeSet::new()));
    let exec = Arc::new(MultiLoopExecutor {
        threads: Arc::clone(&threads),
        gh_probes: Arc::clone(&gh_probes),
        gh_agents: Arc::clone(&gh_agents),
        gh_actuates: Arc::clone(&gh_actuates),
        quiet_probes: Arc::clone(&quiet_probes),
    });
    let mut pump = bound.protocol.start_pump(exec).unwrap();
    assert_eq!(pump.active_thread_count(), 1);

    // T2: boot-B steals f=2, runs github check -> waiting_event + 3 quiet sidecar loops.
    let t2_ms = t1_ms + 60_000;
    clock.store(t2_ms, Ordering::SeqCst);
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    assert_eq!(read_run(&store, &gh_run).0, LoopRunStatus::WaitingEvent);
    assert_eq!(quiet_probes.lock().unwrap().len(), 3);
    assert_eq!(
        boot_a
            .complete_step(
                &claim_a,
                &StepOutput::new(LoopTransition::Done {
                    outcome: LoopOutcome::NoAction,
                    summary: "zombie".into(),
                }),
            )
            .unwrap_err()
            .code,
        CosErrorCode::CasConflict
    );

    // T3–T4: pause scope, buffer seq=240.
    let t3_ms = BASE_MS + 5 * 3_600_000;
    clock.store(t3_ms, Ordering::SeqCst);
    handle_cos_control(store.as_ref(), &pause, t3_ms).unwrap();
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    let (st, r) = read_run(&store, &gh_run);
    assert_eq!(st, LoopRunStatus::Paused);
    assert_eq!(r.pause_reason.as_deref(), Some(PAUSE_REASON_SCOPE_PAUSED));
    let mut paused_route = IngressRoute::new("github.issue_followup", "github", "proj-alpha");
    paused_route.scope_paused = true;
    bound
        .protocol
        .engine()
        .ingress()
        .ingest(&gh_comment(240, t3_ms + 3_600_000), &paused_route, t3_ms + 3_600_000)
        .unwrap();

    // T5: resume -> single-catchup back-edge clamped to 60s.
    let t5_ms = BASE_MS + 25 * 3_600_000;
    clock.store(t5_ms, Ordering::SeqCst);
    handle_cos_control(store.as_ref(), &resume, t5_ms).unwrap();
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    assert_eq!(read_run(&store, &gh_run).0, LoopRunStatus::Sleeping);

    // T6–T7: check -> draft_reply -> paused_human.
    let t6_ms = t5_ms + 60_000;
    clock.store(t6_ms, Ordering::SeqCst);
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    assert_eq!(read_run(&store, &gh_run).0, LoopRunStatus::PausedHuman);
    assert_eq!(gh_actuates.load(Ordering::SeqCst), 0);

    // T8–T9: approve exact digest -> StoreOneWayApprovalVerifier -> actuate once -> Done.
    let t8_ms = t5_ms + 18 * 60_000;
    clock.store(t8_ms, Ordering::SeqCst);
    let draft_id = "cos:draft:proj-alpha:d-91";
    let draft: CosDraft =
        serde_json::from_value(store.node_get(draft_id).unwrap().unwrap().body).unwrap();
    let mut approve = CosControlReq::human(CosControlAction::ApproveDraft, OWNER);
    approve.draft_id = Some(draft_id.into());
    approve.expected_payload_sha256 = Some(draft.payload_sha256.clone());
    let aresp = handle_cos_control(store.as_ref(), &approve, t8_ms).unwrap();
    assert!(aresp.ok && aresp.receipt.undo.is_some());
    assert!(pump.wake_and_wait(Duration::from_secs(5)));
    let (st, r) = read_run(&store, &gh_run);
    assert_eq!(st, LoopRunStatus::Done);
    assert_eq!(r.outcome, Some(LoopOutcome::Completed));
    assert_eq!(
        (
            gh_probes.load(Ordering::SeqCst),
            gh_agents.load(Ordering::SeqCst),
            gh_actuates.load(Ordering::SeqCst)
        ),
        (2, 1, 1)
    );
    assert_eq!(
        store
            .op_status(&Caller::new(COS_ACTOR), draft.client_op_id.as_deref().unwrap(), "boot-b")
            .unwrap()
            .unwrap()
            .status,
        OpStatusKind::Committed
    );
    match store
        .read(StoreRead::Nodes {
            owner: None,
            tags: vec!["knowledge".into()],
            any_tags: Vec::new(),
            exclude_tags: Vec::new(),
            order_by: None,
            limit: None,
        })
        .unwrap()
    {
        StoreReadResult::Nodes(ns) => assert!(ns.is_empty(), "0 knowledge spam"),
        _ => panic!("expected Nodes"),
    }
    let seen = threads.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "all 4 loops ran on 1 multiplexed pump thread");
    assert!(seen.contains(&pump.thread_id()));
    pump.stop();
}

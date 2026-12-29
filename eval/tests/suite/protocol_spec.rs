use impromptu_core::protocol::ScopeBudget;
use impromptu_eval::{
    resolve_protocol, standard_knobs, AblationKnob, DeliverableContract, DriverSpec,
    EvalWorkspaceMode, KnobBinding, KnobDomain, KnobScope, KnobValue, ModelBinding, ModelMap,
    ProtocolCapabilities, ProtocolClass, ProtocolSpec, ProtocolVersion, ResolveContext,
    RoleBinding, RoleFieldKind, StackLayerRef, StoreTopologyBackend, TaskDimension, TopologySpec,
    MAX_PROTOCOL_DEPTH, PROTOCOL_SPEC_SCHEMA_VERSION,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn solo_spec(id: &str, bin: &Path) -> ProtocolSpec {
    ProtocolSpec {
        schema_version: PROTOCOL_SPEC_SCHEMA_VERSION,
        class: ProtocolClass::SoloPlanVerify,
        version: ProtocolVersion {
            protocol_id: id.into(),
            semver_or_tag: "1.0.0".into(),
            vcs_rev: Some("git:abc123".into()),
            ..Default::default()
        },
        driver: DriverSpec::ImpCli {
            bin: bin.display().to_string(),
            args: Vec::new(),
            context_tokens: Some(128_000),
            skills: None,
        },
        topology: TopologySpec::Solo {
            role: Box::new(RoleBinding {
                role: "solo".into(),
                count: 1,
                harness: None,
                inner_protocol: None,
                model: ModelBinding::InheritExperiment,
                effort: Some("high".into()),
                workspace_mode: EvalWorkspaceMode::Shared,
                budget: None,
            }),
        },
        base_config: None,
        packages: Vec::new(),
        stack: Vec::new(),
        knobs: BTreeMap::new(),
        values: BTreeMap::new(),
        prompt_contract: DeliverableContract::WorkspaceDiff,
        capabilities: ProtocolCapabilities::default(),
    }
}

#[test]
fn eval_e1_protocol_spec_two_part_hash_and_knob_materialization() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("mock-imp");
    write_exec(&bin, "#!/bin/sh\necho v1\n");
    let base_cfg = tmp.path().join("base.toml");
    fs::write(&base_cfg, "[plugins.review_gate]\nmode = \"fixed\"\n").unwrap();
    let pkg_dir = tmp.path().join("pkg");
    fs::create_dir_all(pkg_dir.join("protocol")).unwrap();
    fs::write(pkg_dir.join("protocol/PROTOCOL.md"), "rule v1\n").unwrap();
    fs::write(pkg_dir.join("protocol/eval_receipt.json"), "{\"r\":1}\n").unwrap();
    let overlay_dir = tmp.path().join("overlays/plan-first");
    fs::create_dir_all(&overlay_dir).unwrap();
    fs::write(overlay_dir.join("SKILL.md"), "plan first\n").unwrap();

    let mut spec = solo_spec("imp.solo", &bin);
    spec.base_config = Some("base.toml".into());
    spec.packages = vec!["pkg".into()];
    let std_knobs = standard_knobs();
    spec.knobs.insert("review.quorum".into(), std_knobs["review.quorum"].clone());
    spec.knobs.insert(
        "compaction.background_threshold_ratio".into(),
        std_knobs["compaction.background_threshold_ratio"].clone(),
    );
    spec.knobs.insert("advisor.enabled".into(), std_knobs["advisor.enabled"].clone());
    spec.knobs.insert("fast_track.enabled".into(), std_knobs["fast_track.enabled"].clone());
    spec.knobs.insert(
        "plan_first".into(),
        AblationKnob {
            key: String::new(),
            scope: KnobScope::Harness,
            domain: KnobDomain::Bool,
            default: KnobValue::Bool(false),
            binding: KnobBinding::StackLayer {
                label: "plan-first".into(),
                path: "overlays/plan-first".into(),
            },
            exercises: vec![TaskDimension::VerificationRigor],
        },
    );

    // Explicit default value produces identical spec_hash to omitted value.
    let mut with_explicit_default = spec.clone();
    with_explicit_default.values.insert("review.quorum".into(), KnobValue::Int(1));
    assert_eq!(
        spec.compute_spec_hash().unwrap(),
        with_explicit_default.compute_spec_hash().unwrap()
    );

    let ctx = ResolveContext {
        base_dir: tmp.path().to_path_buf(),
        models: ModelMap::with_default("model-a"),
        ..Default::default()
    };
    let r1 = resolve_protocol(&spec, &BTreeMap::new(), &ctx).unwrap();
    assert_eq!(r1.spec_hash.len(), 64);
    assert_eq!(r1.resolved_digest.len(), 64);
    assert!(r1.materialized_config.contains("default_required_approvals = 1"));
    assert!(r1.materialized_config.contains("mode = \"fixed\""));

    // Updating protocol/eval_receipt.json must NOT perturb resolved_digest (no circular hash).
    fs::write(pkg_dir.join("protocol/eval_receipt.json"), "{\"r\":2}\n").unwrap();
    let r_receipt = resolve_protocol(&spec, &BTreeMap::new(), &ctx).unwrap();
    assert_eq!(r1.resolved_digest, r_receipt.resolved_digest);

    // Changing a knob changes spec_hash and resolved_digest, while keeping base_artifact_digests.
    let r_knob = resolve_protocol(
        &spec,
        &BTreeMap::from([
            ("review.quorum".into(), KnobValue::Int(0)),
            ("plan_first".into(), KnobValue::Bool(true)),
            ("compaction.background_threshold_ratio".into(), KnobValue::Float(0.55)),
        ]),
        &ctx,
    )
    .unwrap();
    assert_ne!(r1.spec_hash, r_knob.spec_hash);
    assert_ne!(r1.resolved_digest, r_knob.resolved_digest);
    assert_eq!(r1.base_artifact_digests, r_knob.base_artifact_digests);
    assert!(r_knob.materialized_config.contains("default_required_approvals = 0"));
    assert!(r_knob.active_stack_labels.contains(&"plan-first".to_string()));
    assert_eq!(r_knob.knob_applied_receipt().unwrap().resolved_digest, r_knob.resolved_digest);

    // Rebuilding the binary keeps spec_hash identical, changes resolved_digest & base digest.
    write_exec(&bin, "#!/bin/sh\necho v2\n");
    let r_bin = resolve_protocol(&spec, &BTreeMap::new(), &ctx).unwrap();
    assert_eq!(r1.spec_hash, r_bin.spec_hash);
    assert_ne!(r1.resolved_digest, r_bin.resolved_digest);
    assert_ne!(r1.base_artifact_digests["bin"], r_bin.base_artifact_digests["bin"]);

    // Changing model_id changes resolved_digest.
    let mut ctx_b = ctx.clone();
    ctx_b.models = ModelMap::with_default("model-b");
    let r_model = resolve_protocol(&spec, &BTreeMap::new(), &ctx_b).unwrap();
    assert_ne!(r_bin.resolved_digest, r_model.resolved_digest);
}

#[test]
fn eval_e1_protocol_spec_recursive_composition_and_cycle_depth_guards() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("mock-imp");
    write_exec(&bin, "#!/bin/sh\nexit 0\n");
    let static_layer = tmp.path().join("layer");
    fs::create_dir_all(&static_layer).unwrap();
    fs::write(static_layer.join("SKILL.md"), "inner skill v1\n").unwrap();

    let mut inner_worker = solo_spec("imp.inner-worker", &bin);
    inner_worker.stack.push(StackLayerRef { label: "inner".into(), path: "layer".into() });
    let inner_rev = solo_spec("imp.inner-reviewer", &bin);

    let budget = ScopeBudget {
        tokens: 100_000,
        cost_micros: 500_000,
        steps: 20,
        agents: 1,
        global_repairs: 2,
        deadline_ms: 60_000,
        max_depth: 0,
    };
    let std_knobs = standard_knobs();
    let mut outer = ProtocolSpec {
        schema_version: 1,
        class: ProtocolClass::LeadWorkerReviewer,
        version: ProtocolVersion {
            protocol_id: "imp.triad".into(),
            semver_or_tag: "1.0.0".into(),
            vcs_rev: Some("git:def456".into()),
            ..Default::default()
        },
        driver: DriverSpec::StoreTopology {
            bin: bin.display().to_string(),
            store_backend: StoreTopologyBackend::Sqlite,
            store_target: None,
            args: Vec::new(),
            context_tokens: None,
            skills: None,
            post_done_grace_secs: 2,
            keep_alive: false,
        },
        topology: TopologySpec::StaticGraph {
            entry_role: "lead".into(),
            roles: vec![
                RoleBinding {
                    role: "lead".into(),
                    count: 1,
                    harness: None,
                    inner_protocol: None,
                    model: ModelBinding::Tier { name: "coordinator".into() },
                    effort: None,
                    workspace_mode: EvalWorkspaceMode::ReadOnly,
                    budget: None,
                },
                RoleBinding {
                    role: "worker".into(),
                    count: 2,
                    harness: None,
                    inner_protocol: Some(Box::new(inner_worker)),
                    model: ModelBinding::InheritExperiment,
                    effort: None,
                    workspace_mode: EvalWorkspaceMode::IsolatedWorktree,
                    budget: Some(budget),
                },
                RoleBinding {
                    role: "reviewer".into(),
                    count: 1,
                    harness: Some("imp.inner-reviewer@1.0.0".into()),
                    inner_protocol: None,
                    model: ModelBinding::Explicit { id: "model-rev".into() },
                    effort: None,
                    workspace_mode: EvalWorkspaceMode::ReadOnly,
                    budget: None,
                },
            ],
        },
        base_config: None,
        packages: Vec::new(),
        stack: Vec::new(),
        knobs: BTreeMap::from([(
            "topology.reviewer_count".into(),
            std_knobs["topology.reviewer_count"].clone(),
        )]),
        values: BTreeMap::new(),
        prompt_contract: DeliverableContract::FinalMessage,
        capabilities: ProtocolCapabilities {
            multi_turn: true,
            subagents: true,
            ..Default::default()
        },
    };

    let mut ctx = ResolveContext {
        base_dir: tmp.path().to_path_buf(),
        models: ModelMap {
            default: Some("model-worker".into()),
            tiers: BTreeMap::from([("coordinator".into(), "model-lead".into())]),
        },
        registry: BTreeMap::from([("imp.inner-reviewer@1.0.0".into(), inner_rev)]),
        ..Default::default()
    };
    let r1 = resolve_protocol(&outer, &BTreeMap::new(), &ctx).unwrap();
    assert_eq!(r1.resolved_models["lead"], "model-lead");
    assert_eq!(r1.resolved_models["worker"], "model-worker");
    assert_eq!(r1.resolved_models["reviewer"], "model-rev");
    assert!(r1.inner_protocols.contains_key("worker"));
    assert!(r1.inner_protocols.contains_key("reviewer"));

    // Editing inner worker's SKILL.md invalidates outer resolved_digest.
    fs::write(static_layer.join("SKILL.md"), "inner skill v2\n").unwrap();
    let r2 = resolve_protocol(&outer, &BTreeMap::new(), &ctx).unwrap();
    assert_ne!(r1.resolved_digest, r2.resolved_digest);

    // Mutating reviewer count to 0 via typed RoleField knob succeeds (non-entry role).
    let r0 = resolve_protocol(
        &outer,
        &BTreeMap::from([("topology.reviewer_count".into(), KnobValue::Int(0))]),
        &ctx,
    )
    .unwrap();
    let rev_count =
        r0.effective_topology.roles().into_iter().find(|r| r.role == "reviewer").unwrap().count;
    assert_eq!(rev_count, 0);

    // Cycle detection via registry.
    let mut cyc = solo_spec("imp.cyc", &bin);
    if let TopologySpec::Solo { ref mut role } = cyc.topology {
        role.harness = Some("imp.cyc@1.0.0".into());
    }
    ctx.registry.insert("imp.cyc@1.0.0".into(), cyc.clone());
    let err = resolve_protocol(&cyc, &BTreeMap::new(), &ctx).unwrap_err();
    assert!(err.contains("cyclic ProtocolSpec"), "got: {err}");

    // Depth guard on inline recursion.
    let mut deep = solo_spec("imp.d0", &bin);
    for i in 1..=(MAX_PROTOCOL_DEPTH + 1) {
        let mut parent = solo_spec(&format!("imp.d{i}"), &bin);
        if let TopologySpec::Solo { ref mut role } = parent.topology {
            role.inner_protocol = Some(Box::new(deep));
        }
        deep = parent;
    }
    assert!(deep.validate().unwrap_err().contains("recursion depth"));

    // Setting both harness and inner_protocol fails.
    if let TopologySpec::StaticGraph { ref mut roles, .. } = outer.topology {
        roles[1].harness = Some("imp.inner-reviewer@1.0.0".into());
    }
    assert!(outer.validate().unwrap_err().contains("not both"));
}

#[test]
fn eval_e1_protocol_spec_rejects_invalid_knobs_and_unpinned_and_credentials() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("mock-imp");
    write_exec(&bin, "#!/bin/sh\nexit 0\n");

    let mut spec = solo_spec("imp.solo", &bin);
    spec.knobs.insert("review.quorum".into(), standard_knobs()["review.quorum"].clone());

    // Unknown knob override & out-of-domain & wrong type.
    assert!(spec
        .with_overrides(&BTreeMap::from([("bogus".into(), KnobValue::Bool(true))]))
        .unwrap_err()
        .contains("unknown knob"));
    assert!(spec
        .with_overrides(&BTreeMap::from([("review.quorum".into(), KnobValue::Int(99))]))
        .unwrap_err()
        .contains("outside"));
    assert!(spec
        .with_overrides(&BTreeMap::from([("review.quorum".into(), KnobValue::String("1".into()))]))
        .unwrap_err()
        .contains("does not match domain"));

    // Runner-only env var knob is rejected.
    let mut bad_env = spec.clone();
    bad_env.knobs.insert(
        "leak".into(),
        AblationKnob {
            key: "leak".into(),
            scope: KnobScope::Harness,
            domain: KnobDomain::Bool,
            default: KnobValue::Bool(false),
            binding: KnobBinding::EnvVar { name: "EVAL_TASK_DIR".into() },
            exercises: Vec::new(),
        },
    );
    assert!(bad_env.validate().unwrap_err().contains("reserved"));

    // Unknown role in RoleField binding is rejected.
    let mut bad_role = spec.clone();
    bad_role.knobs.insert(
        "rc".into(),
        AblationKnob {
            key: "rc".into(),
            scope: KnobScope::Orchestration,
            domain: KnobDomain::Int { min: 0, max: 2 },
            default: KnobValue::Int(1),
            binding: KnobBinding::RoleField { role: "missing".into(), field: RoleFieldKind::Count },
            exercises: Vec::new(),
        },
    );
    assert!(bad_role.validate().unwrap_err().contains("unknown role"));

    // Unpinned vcs_rev fails closed unless allow_unpinned = true.
    let mut unpinned = spec.clone();
    unpinned.version.vcs_rev = None;
    let ctx = ResolveContext {
        base_dir: tmp.path().to_path_buf(),
        models: ModelMap::with_default("model-a"),
        ..Default::default()
    };
    assert!(resolve_protocol(&unpinned, &BTreeMap::new(), &ctx).unwrap_err().contains("vcs_rev"));

    // Embedded credentials in store_target rejected.
    let mut bad_drv = spec.clone();
    bad_drv.driver = DriverSpec::StoreTopology {
        bin: bin.display().to_string(),
        store_backend: StoreTopologyBackend::StoreHttp,
        store_target: Some("https://user:secret@example.com/store".into()),
        args: Vec::new(),
        context_tokens: None,
        skills: None,
        post_done_grace_secs: 1,
        keep_alive: false,
    };
    assert!(bad_drv.validate().unwrap_err().contains("credentials"));

    // Neutral DeliverableContract preamble is identical and free of protocol coaching.
    let p = DeliverableContract::FileArtifact { paths: vec!["out.json".into()] }.neutral_preamble();
    assert!(p.contains("out.json") && p.contains("Evaluation boundary:"));
}

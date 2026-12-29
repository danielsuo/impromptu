use impromptu_core::pkg::{sha256_hex_bytes, TrustRing};
use impromptu_core::state::CommitProvenance;
use impromptu_core::tool::DoorClass;
use impromptu_core::types::TrustClass;
use impromptu_cos::{
    discovery_status_for_ring, parse_and_validate_cos_manifest, parse_cos_manifest_str,
    read_and_validate_cos_manifest, validate_cos_manifest, validate_loop_graph, ActingMode,
    CosErrorCode, DiscoveryStatus, EdgeClass, LoopBudget, LoopCardinality, LoopDef, LoopStep,
    PredicateScalar, ProbeStep, StagePolicy, WaitStep, COS_MANIFEST_FILE,
    DEFAULT_COALESCE_WINDOW_MS, DEFAULT_MAX_COALESCE_ITEMS, DENIED_AGENT_STEP_TOOLS,
    E_TAINT_BLOCKED, MAX_COALESCE_ITEMS_CAP, MAX_COS_MANIFEST_BYTES, MAX_EVENT_HOPS_CAP,
    MAX_ITERATIONS_CAP, MAX_ITERATIONS_PER_24H_CAP, MAX_ITERATIONS_PER_BURST_CAP,
    MAX_LOOP_NESTING_DEPTH, MAX_STEPS_PER_LOOP, MIN_COOLDOWN_FLOOR_MS,
};
use std::collections::BTreeSet;
use std::fs;
use tempfile::tempdir;

const GITHUB_EXAMPLE_TOML: &str = r#"
schema_version = 1
provider = "github"

[[triggers]]
id = "issue_activity"
title = "GitHub issue or comment synced"
listener_kind = "signal"
event_kinds = ["github.issue.synced", "github.comment.synced"]
subject_key_field = "payload.issue_key"
dedupe_key_template = "github:{repo}:{issue_number}:{event_id}"
coalesce_window_ms = 120000
max_coalesce_items = 20
default_trust_class = "untrusted_external"
default_provenance = "untrusted_data"
urgent_when_json = { "payload.labels_contains" = "p0" }

[[loops]]
id = "issue_followup"
title = "Issue triage & unanswered-question follow-up"
description = "Watches synced issues for open maintainer questions, waits 24h for a reply, and stages a draft response for human review."
cardinality = "per_subject_key"
max_active_runs_per_scope = 32
default_enabled = false
entry = "check"
start_triggers = ["github.issue_activity"]
acting_mode = "agent_self"
max_iterations = 6
max_steps_per_iter = 8
min_cooldown_ms = 60000
max_event_hops = 4
quiet_streak_pause_after = 3
inactivity_pause_days = 7

[loops.budget]
tokens = 40000
cost_micros = 250000
steps = 48
agents = 6
global_repairs = 4
ttl_ms = 604800000
max_depth = 2

[[loops.steps]]
id = "check"
loop_header = true
kind = "probe"
tool = "github_issue_get"
door = "read"
timeout_ms = 10000
allowed_next = ["wait_reply", "draft_reply"]
allow_done = true

[[loops.steps]]
id = "wait_reply"
kind = "wait"
matcher_trigger = "github.issue_activity"
timeout_ms = 86400000
on_event = "check"
on_timeout = "draft_reply"
allowed_next = ["check", "draft_reply"]

[[loops.steps]]
id = "draft_reply"
kind = "agent"
context_mode = "clear"
max_door = "read"
allowed_tools = ["github_issue_get", "github_issue_list", "cos_step_return"]
stage_target_tool = "github_issue_comment"
stage_policy = "always_review"
timeout_ms = 90000
allowed_next = ["send_approved", "check"]
allow_done = true

[[loops.steps]]
id = "send_approved"
kind = "actuate_draft"
requires_human_approval = true
target_tool = "github_issue_comment"
execution_door = "one_way"
timeout_ms = 30000
allowed_next = ["check"]
allow_done = true
"#;

fn sample_budget() -> LoopBudget {
    LoopBudget {
        tokens: 10_000,
        cost_micros: 50_000,
        steps: 16,
        agents: 2,
        global_repairs: 2,
        ttl_ms: 3_600_000,
        max_depth: 2,
    }
}

fn probe(id: &str, loop_header: bool, next: &[&str], allow_done: bool) -> LoopStep {
    LoopStep::Probe(ProbeStep {
        id: id.to_string(),
        loop_header,
        tool: "acme_read".to_string(),
        door: DoorClass::Read,
        timeout_ms: 5_000,
        allowed_next: next.iter().map(|s| (*s).to_string()).collect(),
        allow_done,
    })
}

fn make_loop(entry: &str, steps: Vec<LoopStep>) -> LoopDef {
    LoopDef {
        id: "sample".to_string(),
        title: "Sample loop".to_string(),
        description: String::new(),
        cardinality: LoopCardinality::PerSubjectKey,
        max_active_runs_per_scope: None,
        default_enabled: false,
        entry: entry.to_string(),
        start_triggers: vec!["acme.ev".to_string()],
        acting_mode: ActingMode::AgentSelf,
        max_iterations: 6,
        max_iterations_per_burst: None,
        max_iterations_per_24h: None,
        max_steps_per_iter: 8,
        min_cooldown_ms: 60_000,
        max_event_hops: 4,
        quiet_streak_pause_after: 3,
        inactivity_pause_days: 7,
        budget: sample_budget(),
        steps,
    }
}

#[test]
fn parses_and_validates_canonical_github_sidecar() {
    let validated =
        parse_and_validate_cos_manifest(GITHUB_EXAMPLE_TOML, TrustRing::Ring1a, Some("github"))
            .expect("canonical sidecar should validate");
    assert_eq!(validated.discovery_status, DiscoveryStatus::Available);
    assert_eq!(
        validated.provider_sha256.as_deref(),
        Some(sha256_hex_bytes(GITHUB_EXAMPLE_TOML.as_bytes()).as_str())
    );
    assert_eq!(validated.manifest.triggers.len(), 1);
    assert_eq!(
        validated.manifest.triggers[0]
            .urgent_when_json
            .get("payload.labels_contains"),
        Some(&PredicateScalar::String("p0".to_string()))
    );

    let graph = validated.graphs.get("issue_followup").expect("loop graph");
    assert_eq!(graph.entry, "check");
    assert_eq!(graph.max_nesting_depth, 1);
    assert_eq!(
        graph.classify_edge("check", "wait_reply"),
        Some(EdgeClass::Forward)
    );
    assert_eq!(
        graph.classify_edge("check", "draft_reply"),
        Some(EdgeClass::Forward)
    );
    assert_eq!(
        graph.classify_edge("wait_reply", "draft_reply"),
        Some(EdgeClass::Forward)
    );
    assert_eq!(
        graph.classify_edge("draft_reply", "send_approved"),
        Some(EdgeClass::Forward)
    );
    assert_eq!(
        graph.classify_edge("wait_reply", "check"),
        Some(EdgeClass::BackEdge)
    );
    assert_eq!(
        graph.classify_edge("draft_reply", "check"),
        Some(EdgeClass::BackEdge)
    );
    assert_eq!(
        graph.classify_edge("send_approved", "check"),
        Some(EdgeClass::BackEdge)
    );
    assert_eq!(graph.classify_edge("check", "send_approved"), None);
    assert_eq!(
        graph.natural_loops.get("check"),
        Some(&BTreeSet::from([
            "check".to_string(),
            "wait_reply".to_string(),
            "draft_reply".to_string(),
            "send_approved".to_string(),
        ]))
    );
    assert_eq!(
        graph.dominators.get("send_approved"),
        Some(&BTreeSet::from([
            "check".to_string(),
            "draft_reply".to_string(),
            "send_approved".to_string(),
        ]))
    );

    let sb = validated.manifest.loops[0]
        .budget
        .to_scope_budget(1_000)
        .expect("scope budget");
    assert_eq!(sb.deadline_ms, 604_801_000);
    assert_eq!(sb.tokens, 40_000);
}

#[test]
fn rejects_irreducible_two_entry_cycle_deterministically() {
    let lp_ab = make_loop(
        "entry",
        vec![
            probe("entry", false, &["a", "b"], false),
            probe("a", true, &["b"], true),
            probe("b", true, &["a"], true),
        ],
    );
    let lp_ba = make_loop(
        "entry",
        vec![
            probe("entry", false, &["b", "a"], false),
            probe("a", true, &["b"], true),
            probe("b", true, &["a"], true),
        ],
    );
    let err_ab = validate_loop_graph(&lp_ab, "loops[0]").expect_err("must reject A<->B");
    let err_ba = validate_loop_graph(&lp_ba, "loops[0]").expect_err("must reject B<->A");
    assert_eq!(err_ab.code, CosErrorCode::IrreducibleGraph);
    assert_eq!(
        err_ab, err_ba,
        "error must be deterministic across allowed_next order"
    );
    assert!(
        err_ab.message.contains("'b' -> 'a'"),
        "unexpected msg: {err_ab}"
    );

    // Jumping from entry into the middle of an otherwise-headered loop is also irreducible.
    let mid_entry = make_loop(
        "entry",
        vec![
            probe("entry", false, &["head", "body"], false),
            probe("head", true, &["body"], true),
            probe("body", false, &["head"], false),
        ],
    );
    let err_mid = validate_loop_graph(&mid_entry, "loops[0]").expect_err("must reject mid-entry");
    assert_eq!(err_mid.code, CosErrorCode::IrreducibleGraph);
}

#[test]
fn rejects_self_loop_and_non_header_back_edge() {
    let self_loop = make_loop("check", vec![probe("check", true, &["check"], true)]);
    let err = validate_loop_graph(&self_loop, "loops[0]").expect_err("self-loop rejected");
    assert_eq!(err.code, CosErrorCode::InvalidBackEdge);
    assert!(err.message.contains("strictly dominating"), "{err}");

    let non_header = make_loop(
        "head",
        vec![
            probe("head", false, &["body"], true),
            probe("body", false, &["head"], false),
        ],
    );
    let err = validate_loop_graph(&non_header, "loops[0]").expect_err("non-header rejected");
    assert_eq!(err.code, CosErrorCode::InvalidBackEdge);
    assert!(err.message.contains("loop_header = true"), "{err}");
}

#[test]
fn enforces_nesting_depth_and_distinguishes_sequential_loops() {
    // Acyclic diamond DAG -> depth 0.
    let dag = make_loop(
        "s0",
        vec![
            probe("s0", false, &["s1", "s2"], false),
            probe("s1", false, &["s3"], false),
            probe("s2", false, &["s3"], false),
            probe("s3", false, &[], true),
        ],
    );
    assert_eq!(
        validate_loop_graph(&dag, "loops[0]")
            .unwrap()
            .max_nesting_depth,
        0
    );

    // Three sequential (disjoint) loops: h1 dominates h2 dominates h3, yet depth is 1.
    let seq = make_loop(
        "h1",
        vec![
            probe("h1", true, &["b1"], false),
            probe("b1", false, &["h1", "h2"], false),
            probe("h2", true, &["b2"], false),
            probe("b2", false, &["h2", "h3"], false),
            probe("h3", true, &["b3"], false),
            probe("b3", false, &["h3"], true),
        ],
    );
    assert_eq!(
        validate_loop_graph(&seq, "loops[0]")
            .unwrap()
            .max_nesting_depth,
        1
    );

    // Nested depth 2 -> accepted.
    let depth2 = make_loop(
        "h1",
        vec![
            probe("h1", true, &["h2"], true),
            probe("h2", true, &["body"], false),
            probe("body", false, &["h2", "h1"], false),
        ],
    );
    assert_eq!(
        validate_loop_graph(&depth2, "loops[0]")
            .unwrap()
            .max_nesting_depth,
        MAX_LOOP_NESTING_DEPTH
    );

    // Nested depth 3 -> rejected.
    let depth3 = make_loop(
        "h1",
        vec![
            probe("h1", true, &["h2"], true),
            probe("h2", true, &["h3"], false),
            probe("h3", true, &["body"], false),
            probe("body", false, &["h3", "h2", "h1"], false),
        ],
    );
    let err = validate_loop_graph(&depth3, "loops[0]").expect_err("depth 3 rejected");
    assert_eq!(err.code, CosErrorCode::NestingDepthExceeded);
    assert!(err.message.contains("depth 3"), "{err}");
}

#[test]
fn enforces_step_count_ids_reachability_and_exit_rules() {
    // 0 steps rejected.
    let err0 = validate_loop_graph(&make_loop("s0", vec![]), "loops[0]").unwrap_err();
    assert_eq!(err0.code, CosErrorCode::OutOfBounds);

    // Exactly 16 steps accepted (no bitmask shift overflow).
    let steps16: Vec<LoopStep> = (0..MAX_STEPS_PER_LOOP)
        .map(|i| {
            let id = format!("s{i}");
            if i + 1 < MAX_STEPS_PER_LOOP {
                let next = format!("s{}", i + 1);
                probe(&id, i == 0, &[next.as_str()], false)
            } else {
                probe(&id, false, &["s0"], true)
            }
        })
        .collect();
    let g16 = validate_loop_graph(&make_loop("s0", steps16), "loops[0]").expect("16 steps ok");
    assert_eq!(g16.dominators["s15"].len(), 16);
    assert_eq!(g16.max_nesting_depth, 1);

    // 17 steps rejected.
    let steps17: Vec<LoopStep> = (0..=MAX_STEPS_PER_LOOP)
        .map(|i| {
            let id = format!("s{i}");
            if i < MAX_STEPS_PER_LOOP {
                let next = format!("s{}", i + 1);
                probe(&id, false, &[next.as_str()], false)
            } else {
                probe(&id, false, &[], true)
            }
        })
        .collect();
    let err17 = validate_loop_graph(&make_loop("s0", steps17), "loops[0]").unwrap_err();
    assert_eq!(err17.code, CosErrorCode::OutOfBounds);
    assert!(err17.message.contains("17"), "{err17}");

    // Duplicate step ID.
    let dup = make_loop(
        "a",
        vec![probe("a", false, &[], true), probe("a", false, &[], true)],
    );
    assert_eq!(
        validate_loop_graph(&dup, "loops[0]").unwrap_err().code,
        CosErrorCode::DuplicateId
    );

    // Invalid step IDs (hyphen, uppercase, >32 chars, proto segment).
    let long_id = "a".repeat(33);
    for bad in ["", "Bad", "1abc", "a-b", "constructor", long_id.as_str()] {
        let lp = make_loop(bad, vec![probe(bad, false, &[], true)]);
        assert_eq!(
            validate_loop_graph(&lp, "loops[0]").unwrap_err().code,
            CosErrorCode::InvalidField,
            "expected InvalidField for '{bad}'"
        );
    }

    // Dangling entry, dangling target, duplicate target, unreachable, dead-end.
    let bad_entry = make_loop("missing", vec![probe("a", false, &[], true)]);
    assert_eq!(
        validate_loop_graph(&bad_entry, "loops[0]")
            .unwrap_err()
            .code,
        CosErrorCode::DanglingRef
    );
    let dangling = make_loop("a", vec![probe("a", false, &["ghost"], true)]);
    assert_eq!(
        validate_loop_graph(&dangling, "loops[0]").unwrap_err().code,
        CosErrorCode::DanglingRef
    );
    let dup_edge = make_loop(
        "a",
        vec![
            probe("a", false, &["b", "b"], false),
            probe("b", false, &[], true),
        ],
    );
    assert_eq!(
        validate_loop_graph(&dup_edge, "loops[0]").unwrap_err().code,
        CosErrorCode::DuplicateId
    );
    let unreach = make_loop(
        "a",
        vec![
            probe("a", false, &[], true),
            probe("orphan", false, &[], true),
        ],
    );
    assert_eq!(
        validate_loop_graph(&unreach, "loops[0]").unwrap_err().code,
        CosErrorCode::UnreachableStep
    );
    let dead_end = make_loop("a", vec![probe("a", false, &[], false)]);
    assert_eq!(
        validate_loop_graph(&dead_end, "loops[0]").unwrap_err().code,
        CosErrorCode::NoExit
    );

    // Episodic loop with no allow_done rejected; standing loop requires wait or >= 60s cooldown.
    let mut no_done = make_loop(
        "h",
        vec![
            probe("h", true, &["b"], false),
            probe("b", false, &["h"], false),
        ],
    );
    assert_eq!(
        validate_loop_graph(&no_done, "loops[0]").unwrap_err().code,
        CosErrorCode::NoExit
    );
    no_done.cardinality = LoopCardinality::SingletonPerScope;
    no_done.min_cooldown_ms = MIN_COOLDOWN_FLOOR_MS;
    assert_eq!(
        validate_loop_graph(&no_done, "loops[0]").unwrap_err().code,
        CosErrorCode::NoExit
    );
    no_done.min_cooldown_ms = 60_000;
    assert!(validate_loop_graph(&no_done, "loops[0]").is_ok());

    no_done.min_cooldown_ms = MIN_COOLDOWN_FLOOR_MS;
    no_done.steps[1] = LoopStep::Wait(WaitStep {
        id: "b".to_string(),
        loop_header: false,
        matcher_trigger: "acme.ev".to_string(),
        timeout_ms: 60_000,
        on_event: "h".to_string(),
        on_timeout: "h".to_string(),
        allowed_next: vec!["h".to_string()],
        allow_done: false,
    });
    assert!(validate_loop_graph(&no_done, "loops[0]").is_ok());
}

#[test]
fn enforces_iteration_cooldown_hop_coalesce_and_budget_bounds() {
    let base = parse_cos_manifest_str(GITHUB_EXAMPLE_TOML).unwrap();

    for bad_iter in [0, MAX_ITERATIONS_CAP + 1] {
        let mut m = base.clone();
        m.loops[0].max_iterations = bad_iter;
        let err = validate_cos_manifest(m, TrustRing::Ring1a, None).unwrap_err();
        assert_eq!(err.code, CosErrorCode::OutOfBounds);
        assert_eq!(err.field, "loops[0].max_iterations");
    }
    let mut at_cap = base.clone();
    at_cap.loops[0].max_iterations = MAX_ITERATIONS_CAP;
    assert!(validate_cos_manifest(at_cap, TrustRing::Ring1a, None).is_ok());

    let mut bad_cd = base.clone();
    bad_cd.loops[0].min_cooldown_ms = MIN_COOLDOWN_FLOOR_MS - 1;
    assert_eq!(
        validate_cos_manifest(bad_cd, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::OutOfBounds
    );

    for bad_hops in [0, MAX_EVENT_HOPS_CAP + 1] {
        let mut m = base.clone();
        m.loops[0].max_event_hops = bad_hops;
        assert_eq!(
            validate_cos_manifest(m, TrustRing::Ring1a, None)
                .unwrap_err()
                .code,
            CosErrorCode::OutOfBounds
        );
    }

    for bad_items in [0, MAX_COALESCE_ITEMS_CAP + 1] {
        let mut m = base.clone();
        m.triggers[0].max_coalesce_items = bad_items;
        assert_eq!(
            validate_cos_manifest(m, TrustRing::Ring1a, None)
                .unwrap_err()
                .code,
            CosErrorCode::OutOfBounds
        );
    }

    // Singleton cardinality bounds.
    let mut standing = base.clone();
    standing.loops[0].cardinality = LoopCardinality::SingletonPerScope;
    standing.loops[0].max_active_runs_per_scope = None;
    assert_eq!(standing.loops[0].effective_max_active_runs_per_scope(), 1);
    standing.loops[0].max_iterations_per_burst = Some(10);
    standing.loops[0].max_iterations_per_24h = Some(24);
    assert!(validate_cos_manifest(standing.clone(), TrustRing::Ring1a, None).is_ok());

    standing.loops[0].max_active_runs_per_scope = Some(2);
    assert_eq!(
        validate_cos_manifest(standing.clone(), TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::OutOfBounds
    );
    standing.loops[0].max_active_runs_per_scope = Some(1);
    standing.loops[0].max_iterations_per_burst = Some(MAX_ITERATIONS_PER_BURST_CAP + 1);
    assert_eq!(
        validate_cos_manifest(standing.clone(), TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::OutOfBounds
    );
    standing.loops[0].max_iterations_per_burst = Some(10);
    standing.loops[0].max_iterations_per_24h = Some(MAX_ITERATIONS_PER_24H_CAP + 1);
    assert_eq!(
        validate_cos_manifest(standing, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::OutOfBounds
    );

    // Budget checks (negative, zero ttl, overflow).
    let mut bad_budget = base.clone();
    bad_budget.loops[0].budget.tokens = -1;
    assert_eq!(
        validate_cos_manifest(bad_budget, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::OutOfBounds
    );
    let mut zero_ttl = base.clone();
    zero_ttl.loops[0].budget.ttl_ms = 0;
    assert_eq!(
        validate_cos_manifest(zero_ttl, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::OutOfBounds
    );
    assert_eq!(
        sample_budget().to_scope_budget(i64::MAX).unwrap_err().code,
        CosErrorCode::OutOfBounds
    );
    assert_eq!(
        sample_budget().to_scope_budget(-1).unwrap_err().code,
        CosErrorCode::OutOfBounds
    );

    // Oversized manifest rejected.
    let huge = format!(
        "{GITHUB_EXAMPLE_TOML}\n# {}",
        "x".repeat(MAX_COS_MANIFEST_BYTES)
    );
    assert_eq!(
        parse_cos_manifest_str(&huge).unwrap_err().code,
        CosErrorCode::ManifestTooLarge
    );
}

#[test]
fn rejects_unknown_fields_and_self_asserted_trust_rings() {
    let cases = [
        (
            "top-level ring",
            GITHUB_EXAMPLE_TOML.replace(
                "provider = \"github\"",
                "provider = \"github\"\nprovider_ring = \"ring1a\"",
            ),
        ),
        (
            "top-level trust",
            GITHUB_EXAMPLE_TOML.replace(
                "provider = \"github\"",
                "provider = \"github\"\ntrust = \"ring1a\"",
            ),
        ),
        (
            "trigger extra",
            GITHUB_EXAMPLE_TOML.replace(
                "listener_kind = \"signal\"",
                "listener_kind = \"signal\"\ncmd = \"echo hi\"",
            ),
        ),
        (
            "loop extra",
            GITHUB_EXAMPLE_TOML
                .replace("max_iterations = 6", "max_iterations = 6\nexpr = \"1 + 1\""),
        ),
        (
            "budget extra",
            GITHUB_EXAMPLE_TOML.replace("max_depth = 2", "max_depth = 2\nextra = 1"),
        ),
        (
            "probe extra",
            GITHUB_EXAMPLE_TOML.replace(
                "tool = \"github_issue_get\"",
                "tool = \"github_issue_get\"\non_event = \"check\"",
            ),
        ),
        (
            "wait extra",
            GITHUB_EXAMPLE_TOML.replace(
                "on_timeout = \"draft_reply\"",
                "on_timeout = \"draft_reply\"\ntool = \"github_issue_get\"",
            ),
        ),
        (
            "agent extra",
            GITHUB_EXAMPLE_TOML.replace(
                "stage_policy = \"always_review\"",
                "stage_policy = \"always_review\"\nshell = true",
            ),
        ),
        (
            "actuate extra",
            GITHUB_EXAMPLE_TOML.replace(
                "execution_door = \"one_way\"",
                "execution_door = \"one_way\"\nauto_retry = true",
            ),
        ),
        (
            "obo acting_mode",
            GITHUB_EXAMPLE_TOML.replace(
                "acting_mode = \"agent_self\"",
                "acting_mode = \"on_behalf_of\"",
            ),
        ),
    ];
    for (label, raw) in cases {
        let err = parse_cos_manifest_str(&raw).expect_err(label);
        assert_eq!(err.code, CosErrorCode::ParseError, "{label}: {err}");
    }
}

#[test]
fn enforces_trust_rings_and_rejects_ring3b_and_symlinks() {
    assert_eq!(
        discovery_status_for_ring(TrustRing::Ring1a).unwrap(),
        DiscoveryStatus::Available
    );
    assert_eq!(
        discovery_status_for_ring(TrustRing::Ring1b).unwrap(),
        DiscoveryStatus::Available
    );
    assert_eq!(
        discovery_status_for_ring(TrustRing::Ring2).unwrap(),
        DiscoveryStatus::PendingApproval
    );
    assert_eq!(
        discovery_status_for_ring(TrustRing::Ring3a).unwrap(),
        DiscoveryStatus::PendingApproval
    );
    assert_eq!(
        discovery_status_for_ring(TrustRing::Ring0)
            .unwrap_err()
            .code,
        CosErrorCode::InvalidTrustRing
    );

    let err = parse_and_validate_cos_manifest(GITHUB_EXAMPLE_TOML, TrustRing::Ring3b, None)
        .expect_err("Ring3b must fail closed");
    assert_eq!(err.code, CosErrorCode::TaintBlocked);
    assert_eq!(err.code.as_str(), E_TAINT_BLOCKED);
    assert_eq!(
        serde_json::to_string(&err.code).unwrap(),
        "\"E_TAINT_BLOCKED\""
    );

    // Ring2 cannot spoof a Ring1a-only provider name, and expected_provider mismatch fails.
    let spoof = GITHUB_EXAMPLE_TOML.replace("github", "imp");
    assert_eq!(
        parse_and_validate_cos_manifest(&spoof, TrustRing::Ring2, None)
            .unwrap_err()
            .code,
        CosErrorCode::InvalidField
    );
    assert_eq!(
        parse_and_validate_cos_manifest(GITHUB_EXAMPLE_TOML, TrustRing::Ring1a, Some("other"))
            .unwrap_err()
            .code,
        CosErrorCode::ProviderMismatch
    );

    // Regular file loads cleanly; Ring3b fails even before reading; directory and symlink fail.
    let dir = tempdir().unwrap();
    let ring3b_missing =
        read_and_validate_cos_manifest(dir.path(), TrustRing::Ring3b, None).unwrap_err();
    assert_eq!(ring3b_missing.code, CosErrorCode::TaintBlocked);

    let sidecar = dir.path().join(COS_MANIFEST_FILE);
    fs::write(&sidecar, GITHUB_EXAMPLE_TOML).unwrap();
    let loaded =
        read_and_validate_cos_manifest(dir.path(), TrustRing::Ring2, Some("github")).unwrap();
    assert_eq!(loaded.discovery_status, DiscoveryStatus::PendingApproval);
    assert!(loaded.provider_sha256.is_some());

    let subdir_pkg = tempdir().unwrap();
    fs::create_dir(subdir_pkg.path().join(COS_MANIFEST_FILE)).unwrap();
    assert_eq!(
        read_and_validate_cos_manifest(subdir_pkg.path(), TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::UnsafePath
    );

    #[cfg(unix)]
    {
        let link_pkg = tempdir().unwrap();
        std::os::unix::fs::symlink(&sidecar, link_pkg.path().join(COS_MANIFEST_FILE)).unwrap();
        let link_err =
            read_and_validate_cos_manifest(link_pkg.path(), TrustRing::Ring1a, Some("github"))
                .expect_err("symlinked cos.toml must fail closed");
        assert_eq!(link_err.code, CosErrorCode::TaintBlocked);
        assert_eq!(link_err.code.as_str(), E_TAINT_BLOCKED);
    }
}

#[test]
fn enforces_step_safety_defaults_and_trigger_policies() {
    // Minimal trigger fails closed to UntrustedData / UntrustedExternal and keeps defaults.
    let minimal = r#"
schema_version = 1
provider = "acme"

[[triggers]]
id = "daily"
title = "Daily tick"
listener_kind = "schedule"
event_kinds = ["cron.tick"]
schedule = "0 14 * * 1-5"
dedupe_key_template = "sched:{scope}:{trigger_id}:{slot_ms}"
"#;
    let v = parse_and_validate_cos_manifest(minimal, TrustRing::Ring1a, Some("acme")).unwrap();
    let t = &v.manifest.triggers[0];
    assert_eq!(t.default_provenance, CommitProvenance::UntrustedData);
    assert_eq!(t.default_trust_class, TrustClass::UntrustedExternal);
    assert_eq!(t.coalesce_window_ms, DEFAULT_COALESCE_WINDOW_MS);
    assert_eq!(t.max_coalesce_items, DEFAULT_MAX_COALESCE_ITEMS);

    let base = parse_cos_manifest_str(GITHUB_EXAMPLE_TOML).unwrap();

    // default_enabled = true rejected.
    let mut m = base.clone();
    m.loops[0].default_enabled = true;
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );

    // default_provenance = directive rejected.
    let mut m = base.clone();
    m.triggers[0].default_provenance = CommitProvenance::Directive;
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );

    // Prototype-pollution key in urgent_when_json rejected.
    let mut m = base.clone();
    m.triggers[0].urgent_when_json.insert(
        "payload.__proto__.x".to_string(),
        PredicateScalar::Bool(true),
    );
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::InvalidField
    );

    // Dangling local trigger ref rejected; cross-package trigger ref allowed syntactically.
    let mut m = base.clone();
    m.loops[0].start_triggers = vec!["github.missing".to_string()];
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::DanglingRef
    );
    let mut m = base.clone();
    m.loops[0].start_triggers = vec!["cron.weekday".to_string()];
    assert!(validate_cos_manifest(m, TrustRing::Ring1a, None).is_ok());

    // Probe must be read-only.
    let mut m = base.clone();
    if let LoopStep::Probe(ref mut p) = m.loops[0].steps[0] {
        p.door = DoorClass::TwoWay;
    }
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );

    // Wait on_event must appear in allowed_next.
    let mut m = base.clone();
    if let LoopStep::Wait(ref mut w) = m.loops[0].steps[1] {
        w.on_event = "send_approved".to_string();
    }
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::DanglingRef
    );

    // Agent cannot widen max_door, expose stage_target_tool, or allow denied tools.
    let mut m = base.clone();
    if let LoopStep::Agent(ref mut a) = m.loops[0].steps[2] {
        assert_eq!(a.stage_policy, StagePolicy::AlwaysReview);
        a.max_door = DoorClass::TwoWay;
    }
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
    for forbidden in DENIED_AGENT_STEP_TOOLS
        .iter()
        .copied()
        .chain(["github_issue_comment"])
    {
        let mut m = base.clone();
        if let LoopStep::Agent(ref mut a) = m.loops[0].steps[2] {
            a.allowed_tools.push(forbidden.to_string());
        }
        assert_eq!(
            validate_cos_manifest(m, TrustRing::Ring1a, None)
                .unwrap_err()
                .code,
            CosErrorCode::PolicyViolation,
            "expected PolicyViolation for '{forbidden}'"
        );
    }

    // actuate_draft cannot be entry, drop approval, or downgrade execution_door to two_way.
    let mut m = base.clone();
    m.loops[0].entry = "send_approved".to_string();
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
    let mut m = base.clone();
    if let LoopStep::ActuateDraft(ref mut d) = m.loops[0].steps[3] {
        d.requires_human_approval = false;
    }
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
    let mut m = base.clone();
    if let LoopStep::ActuateDraft(ref mut d) = m.loops[0].steps[3] {
        d.execution_door = DoorClass::TwoWay;
    }
    assert_eq!(
        validate_cos_manifest(m, TrustRing::Ring1a, None)
            .unwrap_err()
            .code,
        CosErrorCode::PolicyViolation
    );
}

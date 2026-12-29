use impromptu_core::pkg::TrustRing;
use impromptu_core::state::{
    build_wake_origin, validate_client_op_id, CommitMeta, CommitOp, CommitProvenance, Node,
    StoreBackend, StoreBackendExt, StoreEvent, StoreRead, StoreReadResult, TableQuery, WakeOrigin,
    WakeProvenance, MAX_CLIENT_OP_ID_LEN,
};
use impromptu_core::types::{IfcLabel, TrustClass};
use impromptu_cos::{
    derive_client_op_id, derive_coalesce_pk, derive_dedupe_pk, normalize_store_event,
    resolve_scope_from_node, AttentionCapConfig, BufferReason, CausationMeta, CosErrorCode,
    CosIngress, CosIngressConfig, CosPreFilter, CosTimerSpec, CosTimerStore, CosTriggerEnvelope,
    DropReason, FlagDecision, FlagRequest, FlushOpts, IngressOutcome, IngressRoute, ListenerKind,
    NormalizeContext, PredicateScalar, TimerKind, TimerStatus, TriggerDef, TriggerTier,
    COS_NAMESPACE, DEFAULT_MAX_COALESCE_BYTES, DEFAULT_MAX_COALESCE_ITEMS, EVENT_TIMER_DUE,
    EVENT_TRACE_COALESCED, EVENT_TRIGGER_FIRED, MAX_ENVELOPE_PAYLOAD_BYTES, MIN_DEDUPE_OVERLAP_MS,
    NODE_KIND_DRAFT, NODE_KIND_LOOP_BINDING, NODE_KIND_LOOP_DEF, NODE_KIND_LOOP_RUN,
    NODE_KIND_TRIGGER_DEF, TABLE_COS_COALESCE, TABLE_COS_DEDUPE, TABLE_COS_WATERMARKS,
    TRACE_TARGET_PREFIX,
};
use impromptu_store::policy::{
    apply_bundle_overlay_strict, commit_policy_bundle_cas, parse_policy_overlay_value,
    register_declarative_policy_pipeline, PolicyDocBundle, PolicyTenancyMode,
};
use impromptu_store::{
    Caller, ColSpec, ColType, MemoryBackend, SqlVal, Store, TableSpec, OMITTED_ACTOR,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const POLICY_OVERLAY_JSON: &str = include_str!("../protocol/policy.overlay.json");
const EVENT_SCHEMA_JSON: &str = include_str!("../state/schemas/event.schema.json");

fn policy_store() -> Arc<Store> {
    let mem = Arc::new(MemoryBackend::new());
    let store = Store::from_backend(mem);
    register_declarative_policy_pipeline(&store).expect("register policy pipeline");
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

    let mut ops = Vec::new();
    for (principal, role) in [("human:carol", "owner"), ("human:alice", "member")] {
        let mut values = BTreeMap::new();
        values.insert("principal".into(), SqlVal::Text(principal.into()));
        values.insert("role".into(), SqlVal::Text(role.into()));
        values.insert("status".into(), SqlVal::Text("active".into()));
        ops.push(CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
            values,
            actor: OMITTED_ACTOR.into(),
            silent: false,
        });
    }
    store
        .commit_with_meta(
            &Caller::store(),
            &[],
            &ops,
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .expect("seed members");

    let raw: Value = serde_json::from_str(POLICY_OVERLAY_JSON).expect("overlay json");
    let parsed = parse_policy_overlay_value(&raw).expect("parse overlay");
    let mut bundle = PolicyDocBundle::default();
    bundle.graph_schema.enforce_registered_schemas = true;
    bundle.graph_schema.require_non_empty_edge_kinds = true;
    bundle.rbac.enabled = true;
    bundle.rbac.members_table = Some("store_members".into());
    bundle.rbac.tenancy = Some(PolicyTenancyMode::SingleUser {
        owner: "human:carol".into(),
    });
    apply_bundle_overlay_strict(&mut bundle, COS_NAMESPACE, &parsed).expect("apply overlay");
    commit_policy_bundle_cas(&store, &Caller::new("human:carol"), &bundle, true)
        .expect("commit policy bundle");
    Arc::new(store)
}

fn table_count(store: &dyn StoreBackend, table: &str) -> usize {
    match store
        .read(StoreRead::TableQuery {
            table: table.into(),
            query: TableQuery::new(),
        })
        .expect("table query")
    {
        StoreReadResult::TableRows(rows) => rows.len(),
        other => panic!("unexpected result: {other:?}"),
    }
}

fn sample_event(seq: u64, kind: &str, actor: &str, payload: Value, ts: i64) -> StoreEvent {
    StoreEvent {
        seq,
        kind: kind.into(),
        actor: actor.into(),
        target: "node:github:issue:412".into(),
        payload,
        created_at: ts,
        client_op_id: None,
    }
}

fn sample_env(seq: u64, dedupe_key: &str, ts: i64) -> CosTriggerEnvelope {
    let ev = sample_event(
        seq,
        "github.comment.synced",
        "agent:github",
        json!({ "dedupe_key": dedupe_key, "issue": 412, "msg": format!("m-{seq}") }),
        ts,
    );
    let mut ctx = NormalizeContext::new("github.issue_activity", Some("proj-alpha"));
    ctx.subject_key_override = Some("acme/repo:412");
    normalize_store_event(&ev, &ctx).expect("normalize")
}

fn assert_matches_schema_keys(val: &Value, schema_raw: &str) {
    let schema: Value = serde_json::from_str(schema_raw).expect("schema");
    let obj = val.as_object().expect("json object");
    let props = schema["properties"].as_object().expect("properties");
    for req in schema["required"].as_array().expect("required") {
        let k = req.as_str().expect("req str");
        assert!(obj.contains_key(k), "missing required key '{k}' in {val}");
    }
    for k in obj.keys() {
        assert!(props.contains_key(k), "unexpected extra key '{k}' in {val}");
    }
}

#[test]
fn envelope_normalization_fails_closed_and_matches_schema() {
    let ev = sample_event(
        42,
        "github.comment.synced",
        "agent:github",
        json!({
            "provenance": "directive",
            "trust_class": "trusted_system",
            "repo": "acme/repo",
            "issue_number": 412,
            "event_id": "evt-9",
            "payload": { "issue_key": "acme/repo:412", "labels_contains": "p0" }
        }),
        10_000,
    );

    // Missing resolved scope_id fails closed.
    let err = normalize_store_event(&ev, &NormalizeContext::new("github.issue_activity", None))
        .unwrap_err();
    assert_eq!(err.code, CosErrorCode::InvalidField);

    // Conflicting payload.scope_id fails closed.
    let cross_ev = sample_event(
        43,
        "github.comment.synced",
        "agent:github",
        json!({ "scope_id": "proj-secret" }),
        10_000,
    );
    let err = normalize_store_event(
        &cross_ev,
        &NormalizeContext::new("github.issue_activity", Some("proj-alpha")),
    )
    .unwrap_err();
    assert_eq!(err.code, CosErrorCode::PolicyViolation);

    // Missing server provenance/IFC fails closed even when payload claims Directive/TrustedSystem.
    let tdef = TriggerDef {
        id: "issue_activity".into(),
        title: "Issue activity".into(),
        listener_kind: ListenerKind::Signal,
        event_kinds: vec!["github.comment.synced".into()],
        schedule: None,
        every_secs: None,
        subject_key_field: Some("payload.issue_key".into()),
        dedupe_key_template: "github:{repo}:{issue_number}:{event_id}".into(),
        coalesce_window_ms: 120_000,
        max_coalesce_items: 20,
        default_trust_class: TrustClass::UntrustedExternal,
        default_provenance: CommitProvenance::UntrustedData,
        urgent_when_json: BTreeMap::from([(
            "payload.labels_contains".into(),
            PredicateScalar::String("p0".into()),
        )]),
    };
    let mut ctx = NormalizeContext::new("github.issue_activity", Some("proj-alpha"));
    ctx.trigger_def = Some(&tdef);
    let env = normalize_store_event(&ev, &ctx).expect("normalize");
    assert_eq!(env.provenance, CommitProvenance::UntrustedData);
    assert_eq!(env.ifc_label.trust_class, TrustClass::UntrustedExternal);
    assert_eq!(env.subject_key.as_deref(), Some("acme/repo:412"));
    assert_eq!(env.dedupe_key, "github:acme/repo:412:evt-9");
    assert_eq!(env.tier, TriggerTier::Urgent);
    assert_eq!(env.payload_ref.as_deref(), Some("node:github:issue:412"));
    assert_eq!(env.client_op_id().len(), 52);
    assert!(env.client_op_id().len() <= MAX_CLIENT_OP_ID_LEN);
    assert!(env.client_op_id().starts_with("cos:"));
    validate_client_op_id(&env.client_op_id()).expect("valid client_op_id");
    assert_matches_schema_keys(&serde_json::to_value(&env).unwrap(), EVENT_SCHEMA_JSON);

    // Length-prefixed keys prevent delimiter collisions.
    assert_ne!(derive_dedupe_pk("a:b", "c", "d"), derive_dedupe_pk("a", "b:c", "d"));
    assert_ne!(
        derive_client_op_id("a:b", "c", "d"),
        derive_client_op_id("a", "b:c", "d")
    );
    assert_ne!(
        derive_coalesce_pk("s", "l", None),
        derive_coalesce_pk("s", "l", Some(""))
    );

    // Missing template placeholder without payload.dedupe_key fails closed.
    let missing_ev = sample_event(44, "github.comment.synced", "agent:github", json!({}), 10_000);
    assert_eq!(
        normalize_store_event(&missing_ev, &ctx).unwrap_err().code,
        CosErrorCode::InvalidField
    );

    // Directive without verified human caller clamps to Request; with human stays Directive.
    let mut non_human_ctx = NormalizeContext::new("cos.manual", Some("proj-alpha"));
    non_human_ctx.server_provenance = Some(CommitProvenance::Directive);
    let srv_ifc = IfcLabel::new(
        TrustClass::VerifiedHuman,
        BTreeSet::from(["scope:proj-alpha".into()]),
        BTreeSet::from(["human:alice".into(), "human:bob".into()]),
    );
    non_human_ctx.server_ifc_label = Some(&srv_ifc);
    let non_human_env = normalize_store_event(&missing_ev, &non_human_ctx).unwrap();
    assert_eq!(non_human_env.provenance, CommitProvenance::Request);

    let human_ev = sample_event(45, "cos.loop.control", "human:alice", json!({}), 10_000);
    let human_env = normalize_store_event(&human_ev, &non_human_ctx).unwrap();
    assert_eq!(human_env.provenance, CommitProvenance::Directive);
    assert_eq!(human_env.ifc_label.trust_class, TrustClass::VerifiedHuman);

    // WakeOrigin clamps downward and payload.ifc_label cannot widen audience or upgrade trust.
    let wo = WakeOrigin {
        store_alias: "default".into(),
        store_uid: "u1".into(),
        seq: 45,
        recipient_principal: "agent:cos".into(),
        initiating_principal: "human:alice".into(),
        provenance: WakeProvenance::Request,
        channel: None,
        thread_id: None,
        partition_key: None,
        origin_remote: false,
        origin_profile: "shared".into(),
        urgent: false,
        primary: true,
    };
    let widen_ev = sample_event(
        46,
        "cos.loop.control",
        "human:alice",
        json!({
            "ifc_label": {
                "trust_class": "trusted_system",
                "compartments": ["extra"],
                "audience": ["*"]
            },
            "causation": {
                "root_event_seq": 999,
                "hop_count": 0,
                "visited_loops": ["b.loop"]
            }
        }),
        10_000,
    );
    let srv_caus = CausationMeta {
        root_event_seq: 1,
        origin_loop_run_id: Some("cos:run:1".into()),
        hop_count: 2,
        visited_loops: vec!["a.loop".into()],
    };
    non_human_ctx.wake_origin = Some(&wo);
    non_human_ctx.server_causation = Some(&srv_caus);
    let clamped = normalize_store_event(&widen_ev, &non_human_ctx).unwrap();
    assert_eq!(clamped.provenance, CommitProvenance::Request);
    assert_eq!(clamped.initiating_principal.as_deref(), Some("human:alice"));
    assert_eq!(clamped.ifc_label.trust_class, TrustClass::VerifiedHuman);
    assert_eq!(
        clamped.ifc_label.audience,
        BTreeSet::from(["human:alice".into(), "human:bob".into()])
    );
    assert_eq!(
        clamped.ifc_label.compartments,
        BTreeSet::from(["scope:proj-alpha".into(), "extra".into()])
    );
    assert_eq!(clamped.causation.hop_count, 2);
    assert_eq!(clamped.causation.visited_loops, vec!["a.loop", "b.loop"]);

    // Disjoint audience and >16 compartments fail closed.
    let disjoint_ev = sample_event(
        47,
        "cos.loop.control",
        "human:alice",
        json!({
            "ifc_label": {
                "trust_class": "untrusted_external",
                "compartments": [],
                "audience": ["human:carol"]
            }
        }),
        10_000,
    );
    assert_eq!(
        normalize_store_event(&disjoint_ev, &non_human_ctx)
            .unwrap_err()
            .code,
        CosErrorCode::IfcViolation
    );
    let too_many_comps: Vec<String> = (0..17).map(|i| format!("c{i}")).collect();
    let overflow_ev = sample_event(
        48,
        "cos.loop.control",
        "human:alice",
        json!({
            "ifc_label": {
                "trust_class": "untrusted_external",
                "compartments": too_many_comps,
                "audience": ["*"]
            }
        }),
        10_000,
    );
    assert_eq!(
        normalize_store_event(&overflow_ev, &non_human_ctx)
            .unwrap_err()
            .code,
        CosErrorCode::IfcViolation
    );

    // Oversized payload (> 16 KiB) and prototype-pollution keys fail closed.
    let big_ev = sample_event(
        49,
        "github.comment.synced",
        "agent:github",
        json!({ "blob": "x".repeat(MAX_ENVELOPE_PAYLOAD_BYTES + 1) }),
        10_000,
    );
    assert_eq!(
        normalize_store_event(
            &big_ev,
            &NormalizeContext::new("github.issue_activity", Some("proj-alpha"))
        )
        .unwrap_err()
        .code,
        CosErrorCode::OutOfBounds
    );
    let proto_ev = sample_event(
        50,
        "github.comment.synced",
        "agent:github",
        json!({ "__proto__": { "admin": true } }),
        10_000,
    );
    assert_eq!(
        normalize_store_event(
            &proto_ev,
            &NormalizeContext::new("github.issue_activity", Some("proj-alpha"))
        )
        .unwrap_err()
        .code,
        CosErrorCode::PolicyViolation
    );

    // resolve_scope_from_node rejects ambiguity.
    let mk_node = |tags: Vec<&str>, body: Value| Node {
        id: "n1".into(),
        tags: tags.into_iter().map(str::to_string).collect(),
        owner: "agent:cos".into(),
        body,
        version: 1,
        updated_at: 0,
        deleted: false,
    };
    assert_eq!(
        resolve_scope_from_node(&mk_node(
            vec!["cos:scope:proj-alpha"],
            json!({ "scope_id": "proj-alpha" })
        ))
        .as_deref(),
        Some("proj-alpha")
    );
    assert_eq!(
        resolve_scope_from_node(&mk_node(
            vec!["cos:scope:proj-alpha"],
            json!({ "scope_id": "proj-beta" })
        )),
        None
    );
    assert_eq!(
        resolve_scope_from_node(&mk_node(
            vec!["cos:scope:a", "cos:scope:b"],
            json!({})
        )),
        None
    );
    assert_eq!(resolve_scope_from_node(&mk_node(vec![], json!({}))), None);
}

#[test]
fn stage1_and_stage2_filters_drop_without_store_writes() {
    let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let ingress = CosIngress::new(mem.clone(), "agent:cos", CosIngressConfig::default()).unwrap();
    ingress.ensure_tables().unwrap();

    let mut env = sample_env(1, "k1", 1_000);
    let base = IngressRoute::new("github.issue_followup", "github", "proj-alpha");

    assert_eq!(
        ingress
            .ingest(
                &env,
                &IngressRoute {
                    binding_scope_id: "other",
                    ..base.clone()
                },
                1_000
            )
            .unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::ScopeMismatch
        }
    );
    assert_eq!(
        ingress
            .ingest(
                &env,
                &IngressRoute {
                    binding_enabled: false,
                    ..base.clone()
                },
                1_000
            )
            .unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::BindingDisabled
        }
    );
    assert_eq!(
        ingress
            .ingest(
                &env,
                &IngressRoute {
                    provider_ring: TrustRing::Ring3b,
                    ..base.clone()
                },
                1_000
            )
            .unwrap_err()
            .code,
        CosErrorCode::TaintBlocked
    );

    env.causation.origin_loop_run_id = Some("cos:run:self".into());
    assert_eq!(
        ingress
            .ingest(
                &env,
                &IngressRoute {
                    active_run_id: Some("cos:run:self"),
                    ..base.clone()
                },
                1_000
            )
            .unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::SelfLoop
        }
    );
    env.causation.origin_loop_run_id = None;
    env.causation.hop_count = 4;
    assert_eq!(
        ingress.ingest(&env, &base, 1_000).unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::MaxHopsExceeded
        }
    );
    env.causation.hop_count = 1;
    env.causation.visited_loops = vec!["github.issue_followup".into()];
    assert_eq!(
        ingress.ingest(&env, &base, 1_000).unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::CausalCycle
        }
    );
    env.causation.visited_loops.clear();

    let filter = CosPreFilter {
        non_empty: Some(true),
        contains: vec!["help".into()],
        not_contains: vec!["spam".into()],
        json_fields: BTreeMap::from([("/issue".into(), json!(412))]),
        required_tags: vec!["open".into()],
        excluded_tags: vec!["wontfix".into()],
        ..Default::default()
    };
    let tags = vec!["open".to_string(), "wontfix".to_string()];
    assert_eq!(
        ingress
            .ingest(
                &env,
                &IngressRoute {
                    filter: Some(&filter),
                    text: "need help",
                    tags: &tags,
                    ..base.clone()
                },
                1_000
            )
            .unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::FilteredOut
        }
    );
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_DEDUPE), 0);
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_COALESCE), 0);
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_WATERMARKS), 0);

    // Shell-free empty cron.tick passes default filter (non_empty = None / Some(false)).
    let tick_ev = sample_event(2, "cron.tick", "agent:cron", json!({}), 2_000);
    let tick_env = normalize_store_event(
        &tick_ev,
        &NormalizeContext::new("github.daily", Some("proj-alpha")),
    )
    .unwrap();
    let empty_ok = CosPreFilter {
        non_empty: Some(false),
        ..Default::default()
    };
    let out = ingress
        .ingest(
            &tick_env,
            &IngressRoute {
                filter: Some(&empty_ok),
                ..base
            },
            2_000,
        )
        .unwrap();
    assert!(matches!(
        out,
        IngressOutcome::Buffered {
            reason: BufferReason::Coalescing,
            ..
        }
    ));
}

#[test]
fn ec2_duplicate_storm_and_burst_coalescing_across_concurrent_pumps() {
    let store = policy_store();
    let backend: Arc<dyn StoreBackend> = store.clone();
    let cfg = CosIngressConfig {
        max_cas_retries: 64,
        ..CosIngressConfig::default()
    };
    let ingress = CosIngress::new(backend.clone(), "agent:cos", cfg).unwrap();
    ingress.ensure_tables().unwrap();
    let head_before = backend.head_seq().unwrap();

    let base_ts = 10_000_000i64;
    let dup_env = sample_env(100, "dup-webhook-1", base_ts);
    let distinct: Vec<CosTriggerEnvelope> = (1u64..=50)
        .map(|i| sample_env(100 + i, &format!("distinct-{i}"), base_ts + (i as i64) * 100))
        .collect();

    // Race 2 concurrent pumps: each replays 500 identical duplicates (1,000 total)
    // plus half of the 50 distinct events on the same (scope_id, loop_id, subject_key).
    let mut handles = Vec::new();
    for worker in 0..2usize {
        let pump = ingress.clone();
        let dup = dup_env.clone();
        let slice: Vec<CosTriggerEnvelope> = distinct
            .iter()
            .enumerate()
            .filter(|(idx, _)| idx % 2 == worker)
            .map(|(_, e)| e.clone())
            .collect();
        handles.push(std::thread::spawn(move || {
            let route = IngressRoute::new("github.issue_followup", "github", "proj-alpha");
            let mut accepted = 0usize;
            let mut dropped_dup = 0usize;
            for _ in 0..500 {
                match pump.ingest(&dup, &route, base_ts).expect("ingest dup") {
                    IngressOutcome::Buffered { .. } => accepted += 1,
                    IngressOutcome::Dropped {
                        reason: DropReason::Duplicate,
                    } => dropped_dup += 1,
                    other => panic!("unexpected dup outcome: {other:?}"),
                }
            }
            for env in &slice {
                match pump
                    .ingest(env, &route, base_ts + 5_000)
                    .expect("ingest distinct")
                {
                    IngressOutcome::Buffered { .. } => accepted += 1,
                    other => panic!("unexpected distinct outcome: {other:?}"),
                }
            }
            (accepted, dropped_dup)
        }));
    }

    let (mut total_accepted, mut total_dup) = (0usize, 0usize);
    for h in handles {
        let (a, d) = h.join().expect("join pump");
        total_accepted += a;
        total_dup += d;
    }
    assert_eq!(total_accepted, 51, "1 original + 50 distinct accepted");
    assert_eq!(total_dup, 999, "999 of 1,000 duplicate deliveries dropped");
    assert_eq!(
        backend.head_seq().unwrap(),
        head_before,
        "silent: true ingress buffering must emit 0 events.seq churn"
    );
    assert_eq!(table_count(backend.as_ref(), TABLE_COS_COALESCE), 1);

    // Before window expires, 0 wakes flush.
    let empty = BTreeSet::new();
    let early = ingress
        .flush_due(
            &FlushOpts {
                limit: 10,
                min_cooldown_ms: 0,
                paused_scopes: &empty,
                disabled_providers: &empty,
                emit_events: false,
            },
            base_ts + 119_999,
        )
        .unwrap();
    assert!(early.wakes.is_empty());

    // Race 2 concurrent flushers at window expiry: exactly 1 wake wins.
    let flush_ts = base_ts + 120_000;
    let mut flush_handles = Vec::new();
    for _ in 0..2 {
        let pump = ingress.clone();
        flush_handles.push(std::thread::spawn(move || {
            let empty = BTreeSet::new();
            pump.flush_due(
                &FlushOpts {
                    limit: 10,
                    min_cooldown_ms: 0,
                    paused_scopes: &empty,
                    disabled_providers: &empty,
                    emit_events: false,
                },
                flush_ts,
            )
            .expect("flush")
            .wakes
        }));
    }
    let mut wakes = Vec::new();
    for h in flush_handles {
        wakes.extend(h.join().expect("join flush"));
    }
    assert_eq!(wakes.len(), 1, "exactly one coalesced wake across 2 pumps");
    let wake = &wakes[0];
    assert!(!wake.items.is_empty());
    assert!(wake.items.len() <= DEFAULT_MAX_COALESCE_ITEMS as usize);
    assert!(wake.bytes_used <= DEFAULT_MAX_COALESCE_BYTES);
    assert_eq!(wake.total_count(), 51);
    assert_eq!(wake.dropped_count, 51 - wake.items.len() as u64);
    if wake.items.len() < DEFAULT_MAX_COALESCE_ITEMS as usize {
        let max_item_len = wake
            .items
            .iter()
            .map(|it| serde_json::to_vec(it).unwrap().len())
            .max()
            .unwrap();
        assert!(
            wake.bytes_used + max_item_len + 16 > DEFAULT_MAX_COALESCE_BYTES,
            "stopped below 20 items only because of 8 KiB cap (bytes_used={}, max_item={})",
            wake.bytes_used,
            max_item_len
        );
    }
    assert_eq!(wake.max_store_seq, 150);
    assert_eq!(wake.provenance, CommitProvenance::UntrustedData);
    assert_eq!(wake.ifc_label.trust_class, TrustClass::UntrustedExternal);

    // Watermark advanced monotonically and never regresses on an older seq.
    let wm = ingress
        .watermark("proj-alpha", "github.issue_followup")
        .unwrap()
        .expect("watermark");
    assert_eq!(wm.last_seq, 150);
    assert_eq!(wm.overlap_floor_ms, wm.last_event_ms - MIN_DEDUPE_OVERLAP_MS);
    let old_env = sample_env(50, "late-arrival", base_ts - 500);
    let route = IngressRoute::new("github.issue_followup", "github", "proj-alpha");
    let _ = ingress.ingest(&old_env, &route, flush_ts + 1).unwrap();
    let wm_after = ingress
        .watermark("proj-alpha", "github.issue_followup")
        .unwrap()
        .unwrap();
    assert_eq!(wm_after.last_seq, 150);

    // Downstream transition commit using wake.to_commit_meta() is deduped by op_dedupe.
    let run_op = [CommitOp::PutNode {
        id: Some("cos:run:proj-alpha:github:issue_followup:412".into()),
        tags: vec![NODE_KIND_LOOP_RUN.into(), "status:ready".into()],
        owner: "agent:cos".into(),
        body: json!({
            "scope_id": "proj-alpha",
            "loop_def_id": "cos:loop_def:github:issue_followup",
            "approved_sha256": "aaaa",
            "acting_mode": "agent_self",
            "epoch": 1,
            "step_seq": 0,
            "iteration": 1,
            "last_fencing_token": 0,
            "hwm_trust_class": wake.ifc_label.trust_class
        }),
    }];
    // Raw UntrustedData wake.to_commit_meta() is rejected by RBAC; coordinator
    // transition commit under Request preserves wake.client_op_id (deduped by
    // op_dedupe) and locks hwm_trust_class = untrusted_external (non-regressing).
    assert!(store
        .commit_with_meta(&Caller::new("agent:cos"), &[], &run_op, wake.to_commit_meta())
        .is_err());
    let coord_meta = CommitMeta {
        client_op_id: Some(wake.client_op_id.clone()),
        provenance: Some(CommitProvenance::Request),
        ..Default::default()
    };
    let first = store
        .commit_with_meta(&Caller::new("agent:cos"), &[], &run_op, coord_meta.clone())
        .expect("first transition commit");
    assert!(!first.deduped);
    let second = store
        .commit_with_meta(&Caller::new("agent:cos"), &[], &run_op, coord_meta)
        .expect("replayed transition commit");
    assert!(second.deduped, "replayed client_op_id must dedupe in op_dedupe");
    let regress = store.commit_with_meta(
        &Caller::new("agent:cos"),
        &[],
        &[CommitOp::PatchNode {
            id: "cos:run:proj-alpha:github:issue_followup:412".into(),
            patch: json!({ "hwm_trust_class": "verified_human" }),
            actor: "agent:cos".into(),
        }],
        CommitMeta {
            provenance: Some(CommitProvenance::Request),
            ..Default::default()
        },
    );
    assert!(regress.is_err(), "hwm_trust_class regression must fail closed");

    // Verify exact 20-item cap when byte budget fits, and verify that an
    // overflowed 25th UntrustedData item still clamps wake & WakeOrigin down.
    let mut wide_route = IngressRoute::new("github.item_cap", "github", "proj-alpha");
    wide_route.max_coalesce_bytes = 16_384;
    wide_route.emit_events = true;
    let cap_ts = flush_ts + 10_000;
    for i in 0..25u64 {
        let ev = sample_event(
            200 + i,
            "github.comment.synced",
            "agent:github",
            json!({ "dedupe_key": format!("cap-{i}"), "n": i }),
            cap_ts + i as i64,
        );
        let mut ctx = NormalizeContext::new("github.issue_activity", Some("proj-alpha"));
        ctx.subject_key_override = Some("acme/repo:999");
        ctx.server_provenance = Some(if i == 24 {
            CommitProvenance::UntrustedData
        } else {
            CommitProvenance::Request
        });
        let env = normalize_store_event(&ev, &ctx).unwrap();
        ingress.ingest(&env, &wide_route, cap_ts + i as i64).unwrap();
    }
    let before_cap_flush = backend.head_seq().unwrap();
    let cap_flushed = ingress
        .flush_due(
            &FlushOpts {
                limit: 10,
                min_cooldown_ms: 0,
                paused_scopes: &empty,
                disabled_providers: &empty,
                emit_events: true,
            },
            cap_ts + 120_000,
        )
        .unwrap();
    let cap_wake = cap_flushed
        .wakes
        .iter()
        .find(|w| w.loop_id == "github.item_cap")
        .expect("item_cap wake");
    assert_eq!(cap_wake.items.len(), DEFAULT_MAX_COALESCE_ITEMS as usize);
    assert_eq!(cap_wake.dropped_count, 5);
    assert_eq!(cap_wake.total_count(), 25);
    assert_eq!(cap_wake.provenance, CommitProvenance::UntrustedData);
    let cap_events = backend.events_since(before_cap_flush, None).unwrap();
    let cap_fired = cap_events
        .iter()
        .find(|e| e.kind == EVENT_TRIGGER_FIRED && e.payload["loop_id"] == "github.item_cap")
        .expect("cap cos.trigger.fired");
    assert_eq!(cap_fired.payload["trigger_provenance"], "untrusted_data");
    let cap_origin = build_wake_origin(cap_fired, None, "uid-1", "agent:cos", true, false, false);
    assert_eq!(cap_origin.provenance, WakeProvenance::UntrustedData);
}

#[test]
fn dedupe_ttl_expiry_lru_cap_and_one_time_urgent_escalation() {
    let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let cfg = CosIngressConfig {
        dedupe_ttl_ms: 1_000,
        max_dedupe_rows: 3,
        max_coalesce_buckets: 2,
        max_watermark_rows: 2,
        ..CosIngressConfig::default()
    };
    let ingress = CosIngress::new(mem.clone(), "agent:cos", cfg).unwrap();
    ingress.ensure_tables().unwrap();
    let route = IngressRoute::new("github.issue_followup", "github", "proj-alpha");

    // LRU cap = 3: k1@10, k2@20, k3@30, touch k1@40 -> k4@50 evicts k2.
    assert!(matches!(
        ingress.ingest(&sample_env(1, "k1", 10), &route, 10).unwrap(),
        IngressOutcome::Buffered { .. }
    ));
    assert!(matches!(
        ingress.ingest(&sample_env(2, "k2", 20), &route, 20).unwrap(),
        IngressOutcome::Buffered { .. }
    ));
    assert!(matches!(
        ingress.ingest(&sample_env(3, "k3", 30), &route, 30).unwrap(),
        IngressOutcome::Buffered { .. }
    ));
    assert_eq!(
        ingress.ingest(&sample_env(1, "k1", 10), &route, 40).unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::Duplicate
        }
    );
    assert!(matches!(
        ingress.ingest(&sample_env(4, "k4", 50), &route, 50).unwrap(),
        IngressOutcome::Buffered { .. }
    ));
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_DEDUPE), 3);
    assert_eq!(
        ingress.ingest(&sample_env(1, "k1", 10), &route, 55).unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::Duplicate
        },
        "recently touched k1 must remain in cos_dedupe"
    );
    assert!(
        matches!(
            ingress.ingest(&sample_env(5, "k2", 60), &route, 60).unwrap(),
            IngressOutcome::Buffered { .. }
        ),
        "LRU-evicted k2 must be accepted again"
    );
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_DEDUPE), 3);

    // One-time digest -> urgent escalation on buffered k2 (no duplicate item).
    let mut urgent_k2 = sample_env(6, "k2", 70);
    urgent_k2.tier = TriggerTier::Urgent;
    let paused_route = IngressRoute {
        scope_paused: true,
        ..route.clone()
    };
    match ingress.ingest(&urgent_k2, &paused_route, 70).unwrap() {
        IngressOutcome::Buffered {
            reason,
            escalated,
            item_count,
            ..
        } => {
            assert_eq!(reason, BufferReason::ScopePaused);
            assert!(escalated);
            assert_eq!(item_count, 5, "escalation must not append a duplicate item");
        }
        other => panic!("expected paused escalated buffer, got {other:?}"),
    }
    // Second urgent replay of k2 is dropped as Duplicate.
    assert_eq!(
        ingress.ingest(&urgent_k2, &route, 75).unwrap(),
        IngressOutcome::Dropped {
            reason: DropReason::Duplicate
        }
    );

    // TTL expiry allows k2 to be accepted again after 1,000 ms.
    assert!(matches!(
        ingress
            .ingest(&sample_env(7, "k2", 2_000), &paused_route, 2_000)
            .unwrap(),
        IngressOutcome::Buffered { .. }
    ));

    // Silent tier advances watermark without creating a coalesce bucket.
    let mut silent = sample_env(8, "silent-1", 2_100);
    silent.subject_key = Some("silent-subj".into());
    silent.tier = TriggerTier::Silent;
    assert!(matches!(
        ingress.ingest(&silent, &route, 2_100).unwrap(),
        IngressOutcome::Silent {
            watermark_seq: 8,
            ..
        }
    ));
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_COALESCE), 1);

    // Oversized first item (> 8 KiB, <= 16 KiB) compacts safely; 3rd bucket hits cap.
    let big_ev = sample_event(
        9,
        "github.comment.synced",
        "agent:github",
        json!({ "dedupe_key": "big-1", "body": "a".repeat(10 * 1024) }),
        2_200,
    );
    let mut big_ctx = NormalizeContext::new("github.issue_activity", Some("proj-alpha"));
    big_ctx.subject_key_override = Some("subj-2");
    let big_env = normalize_store_event(&big_ev, &big_ctx).unwrap();
    assert!(matches!(
        ingress.ingest(&big_env, &route, 2_200).unwrap(),
        IngressOutcome::Buffered { item_count: 1, .. }
    ));
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_COALESCE), 2);

    let mut third = sample_env(10, "third-1", 2_300);
    third.subject_key = Some("subj-3".into());
    assert_eq!(
        ingress.ingest(&third, &route, 2_300).unwrap_err().code,
        CosErrorCode::CapacityExceeded
    );

    // Watermark table stays bounded at max_watermark_rows = 2.
    for i in 0..4u64 {
        let mut s = sample_env(20 + i, &format!("wm-{i}"), 3_000 + i as i64);
        s.tier = TriggerTier::Silent;
        let loop_name = format!("github.loop_{i}");
        let r = IngressRoute::new(&loop_name, "github", "proj-alpha");
        let _ = ingress.ingest(&s, &r, 3_000 + i as i64).unwrap();
    }
    assert_eq!(table_count(mem.as_ref(), TABLE_COS_WATERMARKS), 2);
}

#[test]
fn attention_cap_and_provenance_enforced_with_declarative_policy_engine() {
    let store = policy_store();
    let backend: Arc<dyn StoreBackend> = store.clone();
    let cfg = CosIngressConfig {
        attention_cap: AttentionCapConfig {
            enabled: true,
            window_ms: 30_000,
            max_wakes_per_window: 1,
            max_flags_per_run: 5,
            max_open_flags_per_scope: 10,
        },
        ..CosIngressConfig::default()
    };
    let ingress = CosIngress::new(backend.clone(), "agent:cos", cfg).unwrap();
    ingress.ensure_tables().unwrap();
    let seq_start = backend.head_seq().unwrap();

    // High-frequency UntrustedData triggers claiming Urgent + safety=true + Ring1a
    // CANNOT bypass AttentionCap.
    let mut untrusted_route = IngressRoute::new("github.issue_followup", "github", "proj-alpha");
    untrusted_route.provider_ring = TrustRing::Ring1a;
    untrusted_route.safety = true;
    untrusted_route.coalesce_window_ms = 0;
    untrusted_route.emit_events = true;

    let mut first = sample_env(1, "u-1", 1_000);
    first.tier = TriggerTier::Urgent;
    let first_wake = match ingress.ingest(&first, &untrusted_route, 1_000).unwrap() {
        IngressOutcome::Wake(w) => *w,
        other => panic!("expected leading-edge wake, got {other:?}"),
    };
    assert_eq!(first_wake.provenance, CommitProvenance::UntrustedData);
    assert_eq!(first_wake.ifc_label.trust_class, TrustClass::UntrustedExternal);

    for i in 2u64..=10 {
        let mut e = sample_env(i, &format!("u-{i}"), 1_000 + i as i64 * 100);
        e.tier = TriggerTier::Urgent;
        match ingress
            .ingest(&e, &untrusted_route, 1_000 + i as i64 * 100)
            .unwrap()
        {
            IngressOutcome::Buffered {
                reason,
                flush_at_ms,
                ..
            } => {
                assert_eq!(reason, BufferReason::AttentionCapped);
                assert_eq!(flush_at_ms, 31_000);
            }
            other => panic!("UntrustedData bypassed AttentionCap: {other:?}"),
        }
    }

    let events = backend.events_since(seq_start, None).unwrap();
    assert!(events.iter().all(|e| e.kind != "wake.dispatch"));
    let fired: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EVENT_TRIGGER_FIRED)
        .collect();
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].payload["trigger_provenance"], "untrusted_data");
    assert_eq!(
        fired[0].payload["ifc_label"]["trust_class"],
        "untrusted_external"
    );
    // Even though Store stamps top-level payload.provenance = "request" for
    // the coordinator commit, items[*].provenance clamps WakeOrigin downward
    // and re-normalization stays UntrustedData.
    let fired_origin = build_wake_origin(fired[0], None, "uid-1", "agent:cos", true, false, false);
    assert_eq!(fired_origin.provenance, WakeProvenance::UntrustedData);
    let mut renorm_ctx = NormalizeContext::new("cos.fired", Some("proj-alpha"));
    renorm_ctx.server_provenance = Some(CommitProvenance::Request);
    let renorm = normalize_store_event(fired[0], &renorm_ctx).unwrap();
    assert_eq!(renorm.provenance, CommitProvenance::UntrustedData);
    let traces: Vec<_> = events
        .iter()
        .filter(|e| e.kind == EVENT_TRACE_COALESCED)
        .collect();
    assert_eq!(traces.len(), 9);
    assert!(traces
        .iter()
        .all(|e| e.target.starts_with(TRACE_TARGET_PREFIX)));

    // After window_ms, all 9 deferred UntrustedData events flush as 1 wake.
    let empty = BTreeSet::new();
    let flushed = ingress
        .flush_due(
            &FlushOpts {
                limit: 10,
                min_cooldown_ms: 0,
                paused_scopes: &empty,
                disabled_providers: &empty,
                emit_events: false,
            },
            31_000,
        )
        .unwrap();
    assert_eq!(flushed.wakes.len(), 1);
    assert_eq!(flushed.wakes[0].items.len(), 9);

    // Verified non-tainted Ring1a urgent safety alert bypasses AttentionCap window
    // but still respects min_cooldown_ms.
    let safety_ev = sample_event(20, "system.outage", "agent:monitor", json!({}), 32_000);
    let mut sctx = NormalizeContext::new("monitor.outage", Some("proj-alpha"));
    sctx.server_provenance = Some(CommitProvenance::Request);
    let trusted_ifc = IfcLabel::workspace_wide(TrustClass::TrustedSystem);
    sctx.server_ifc_label = Some(&trusted_ifc);
    sctx.base_tier = TriggerTier::Urgent;
    let safety_env = normalize_store_event(&safety_ev, &sctx).unwrap();
    let mut cd_route = untrusted_route.clone();
    cd_route.min_cooldown_ms = 5_000;
    assert!(matches!(
        ingress.ingest(&safety_env, &cd_route, 32_000).unwrap(),
        IngressOutcome::Buffered {
            reason: BufferReason::AttentionCapped,
            flush_at_ms: 36_000,
            ..
        }
    ));
    let safety_ev2 = sample_event(21, "system.outage", "agent:monitor", json!({}), 36_000);
    let safety_env2 = normalize_store_event(&safety_ev2, &sctx).unwrap();
    assert!(matches!(
        ingress.ingest(&safety_env2, &cd_route, 36_000).unwrap(),
        IngressOutcome::Wake(_)
    ));

    // Coalescing joins IFC monotonically and rejects disjoint audiences.
    let mix_route = IngressRoute::new("github.mix", "github", "proj-alpha");
    let clean_ev = sample_event(30, "github.issue.synced", "agent:github", json!({}), 50_000);
    let mut cctx = NormalizeContext::new("github.mix_t", Some("proj-alpha"));
    cctx.server_provenance = Some(CommitProvenance::Request);
    let alice_bob = IfcLabel::new(
        TrustClass::InternalTool,
        BTreeSet::from(["c1".into()]),
        BTreeSet::from(["human:alice".into(), "human:bob".into()]),
    );
    cctx.server_ifc_label = Some(&alice_bob);
    let clean_env = normalize_store_event(&clean_ev, &cctx).unwrap();
    let _ = ingress.ingest(&clean_env, &mix_route, 50_000).unwrap();

    let carol_ev = sample_event(31, "github.issue.synced", "agent:github", json!({}), 50_100);
    let mut carol_ctx = NormalizeContext::new("github.mix_t", Some("proj-alpha"));
    let carol_ifc = IfcLabel::new(
        TrustClass::UntrustedExternal,
        BTreeSet::from(["c2".into()]),
        BTreeSet::from(["human:carol".into()]),
    );
    carol_ctx.server_ifc_label = Some(&carol_ifc);
    let carol_env = normalize_store_event(&carol_ev, &carol_ctx).unwrap();
    assert_eq!(
        ingress.ingest(&carol_env, &mix_route, 50_100).unwrap_err().code,
        CosErrorCode::IfcViolation
    );

    let tainted_ev = sample_event(32, "github.issue.synced", "agent:github", json!({}), 50_200);
    let mut tctx = NormalizeContext::new("github.mix_t", Some("proj-alpha"));
    let alice_ifc = IfcLabel::new(
        TrustClass::UntrustedExternal,
        BTreeSet::from(["c2".into()]),
        BTreeSet::from(["human:alice".into()]),
    );
    tctx.server_ifc_label = Some(&alice_ifc);
    let tainted_env = normalize_store_event(&tainted_ev, &tctx).unwrap();
    let _ = ingress.ingest(&tainted_env, &mix_route, 50_200).unwrap();
    let mix_flush = ingress
        .flush_due(
            &FlushOpts {
                limit: 10,
                min_cooldown_ms: 0,
                paused_scopes: &empty,
                disabled_providers: &empty,
                emit_events: false,
            },
            200_000,
        )
        .unwrap();
    let mix_wake = &mix_flush.wakes[0];
    assert_eq!(mix_wake.provenance, CommitProvenance::UntrustedData);
    assert_eq!(mix_wake.ifc_label.trust_class, TrustClass::UntrustedExternal);
    assert_eq!(
        mix_wake.ifc_label.compartments,
        BTreeSet::from(["c1".into(), "c2".into()])
    );
    assert_eq!(
        mix_wake.ifc_label.audience,
        BTreeSet::from(["human:alice".into()])
    );

    // DeclarativePolicyEngine rejects UntrustedData writes using normalized CommitMeta.
    for (kind, id) in [
        (NODE_KIND_LOOP_DEF, "cos:loop_def:github:inj"),
        (NODE_KIND_TRIGGER_DEF, "cos:trigger_def:github:inj"),
        (NODE_KIND_LOOP_BINDING, "cos:binding:proj-alpha:github:inj"),
        (NODE_KIND_DRAFT, "cos:draft:proj-alpha:inj"),
    ] {
        let mut meta = mix_wake.to_commit_meta();
        meta.client_op_id = None;
        let res = store.commit_with_meta(
            &Caller::new("agent:cos"),
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec![kind.into()],
                owner: "agent:cos".into(),
                body: json!({ "approver_principal": "human:alice" }),
            }],
            meta,
        );
        assert!(res.is_err(), "policy must reject UntrustedData on {kind}");
    }

    // Human-attention tier: caps, 1st/2nd dismissal, one-time mute, safety guard.
    let base_flag = FlagRequest {
        scope_id: "proj-alpha",
        category: "stale_pr",
        fingerprint: "pr-1",
        severity: 1,
        revision: 1,
        tier: TriggerTier::Urgent,
        safety: true,
        provider_ring: TrustRing::Ring1a,
        provenance: CommitProvenance::UntrustedData,
        trust_class: TrustClass::UntrustedExternal,
        flags_emitted_in_run: 0,
        open_flags_in_scope: 0,
    };
    assert_eq!(
        ingress
            .evaluate_human_flag(
                &FlagRequest {
                    flags_emitted_in_run: 5,
                    ..base_flag.clone()
                },
                1_000
            )
            .unwrap(),
        FlagDecision::CappedRunLimit
    );
    assert_eq!(
        ingress
            .evaluate_human_flag(
                &FlagRequest {
                    open_flags_in_scope: 10,
                    ..base_flag.clone()
                },
                1_000
            )
            .unwrap(),
        FlagDecision::CappedScopeLimit
    );
    assert_eq!(
        ingress
            .record_dismissal("proj-alpha", "stale_pr", "pr-1", 1, 1, 1_000)
            .unwrap(),
        1
    );
    assert_eq!(
        ingress.evaluate_human_flag(&base_flag, 1_100).unwrap(),
        FlagDecision::SuppressedDismissed
    );
    assert_eq!(
        ingress
            .evaluate_human_flag(
                &FlagRequest {
                    severity: 2,
                    ..base_flag.clone()
                },
                1_200
            )
            .unwrap(),
        FlagDecision::Allow {
            tier: TriggerTier::Urgent
        }
    );
    assert_eq!(
        ingress
            .record_dismissal("proj-alpha", "stale_pr", "pr-2", 1, 1, 1_300)
            .unwrap(),
        1
    );
    assert_eq!(
        ingress.evaluate_human_flag(&base_flag, 1_400).unwrap(),
        FlagDecision::Quieted { offer_mute: true }
    );
    assert_eq!(
        ingress.evaluate_human_flag(&base_flag, 1_500).unwrap(),
        FlagDecision::Quieted { offer_mute: false }
    );
    // Genuine non-tainted Ring1a safety alert is never silenced.
    assert_eq!(
        ingress
            .evaluate_human_flag(
                &FlagRequest {
                    provenance: CommitProvenance::Request,
                    trust_class: TrustClass::TrustedSystem,
                    ..base_flag
                },
                1_600
            )
            .unwrap(),
        FlagDecision::Allow {
            tier: TriggerTier::Urgent
        }
    );
}

#[test]
fn cos_timers_lifecycle_cas_race_capacity_and_single_catchup() {
    let mem: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let timers = CosTimerStore::new(mem.clone(), "agent:cos")
        .with_max_rows(4)
        .unwrap();
    timers.ensure_table().unwrap();
    let head_before = mem.head_seq().unwrap();

    let mk = |id: &str, run: &str, epoch: u64, step: u64, due: i64| CosTimerSpec {
        timer_id: id.into(),
        scope_id: "proj-alpha".into(),
        provider_pkg: "github".into(),
        run_id: run.into(),
        epoch,
        step_seq: step,
        kind: TimerKind::WaitTimeout,
        due_at_ms: due,
    };

    let t1 = timers.arm(&mk("t1", "cos:run:r1", 1, 1, 1_000), 100).unwrap();
    let t1_again = timers.arm(&mk("t1", "cos:run:r1", 1, 1, 1_000), 200).unwrap();
    assert_eq!(t1.version, t1_again.version, "idempotent arm is a no-op");
    timers.arm(&mk("t2", "cos:run:r1", 1, 2, 2_000), 100).unwrap();
    timers.arm(&mk("t3", "cos:run:r1", 2, 1, 3_000), 100).unwrap();
    timers.arm(&mk("t4", "cos:run:r1", 2, 2, 9_000), 100).unwrap();
    assert_eq!(mem.head_seq().unwrap(), head_before, "silent timer arming");

    // Active cap rejects a 5th armed timer without evicting live timers.
    assert_eq!(
        timers
            .arm(&mk("t5", "cos:run:r2", 1, 1, 5_000), 100)
            .unwrap_err()
            .code,
        CosErrorCode::CapacityExceeded
    );

    // Pause prevents claim_due from returning anything.
    assert_eq!(timers.pause_for_scope("proj-alpha", "scope_paused", 500).unwrap(), 4);
    assert!(timers.claim_due(5_000, 10, true).unwrap().is_empty());

    // Single-catchup resume at t=5000 collapses t1,t2,t3 -> t3 (epoch 2, step 1) at 5000,
    // cancels t1 & t2, and preserves future t4 at 9000.
    assert_eq!(
        timers.resume_single_catchup("proj-alpha", Some("github"), 5_000).unwrap(),
        2
    );
    assert_eq!(timers.get("t1").unwrap().unwrap().status, TimerStatus::Cancelled);
    assert_eq!(timers.get("t2").unwrap().unwrap().status, TimerStatus::Cancelled);
    let t3 = timers.get("t3").unwrap().unwrap();
    assert_eq!(t3.status, TimerStatus::Armed);
    assert_eq!(t3.due_at_ms, 5_000);
    let t4 = timers.get("t4").unwrap().unwrap();
    assert_eq!(t4.status, TimerStatus::Armed);
    assert_eq!(t4.due_at_ms, 9_000);

    // Now arming t5 succeeds by pruning a terminal cancelled row.
    timers.arm(&mk("t5", "cos:run:r2", 1, 1, 5_000), 5_000).unwrap();

    // Concurrent claim_due across 2 threads claims t3 and t5 exactly once each.
    let mut handles = Vec::new();
    for _ in 0..2 {
        let ts = timers.clone();
        handles.push(std::thread::spawn(move || {
            ts.claim_due(5_000, 10, true).expect("claim_due")
        }));
    }
    let mut claimed_ids = Vec::new();
    for h in handles {
        for t in h.join().unwrap() {
            claimed_ids.push(t.timer_id);
        }
    }
    claimed_ids.sort();
    assert_eq!(claimed_ids, vec!["t3", "t5"]);
    let due_events: Vec<_> = mem
        .events_since(head_before, None)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == EVENT_TIMER_DUE)
        .collect();
    assert_eq!(due_events.len(), 2);
    assert!(due_events.iter().any(|e| {
        e.payload["dedupe_key"] == "timer:cos:run:r1:2:1:wait_timeout"
    }));

    assert!(timers.cancel("t4", 6_000).unwrap());
    assert!(!timers.cancel("t4", 6_001).unwrap());
}

#[test]
fn flat_payload_prefix_matches_all_four_oss_cos_toml_sidecars() {
    use impromptu_cos::parse_and_validate_cos_manifest;

    const TASKS_COS: &str = include_str!("../../tasks/cos.toml");
    const FLYWHEEL_COS: &str = include_str!("../../flywheel/cos.toml");
    const GITHUB_COS: &str = include_str!("../../github/cos.toml");
    const MEDIA_COS: &str = include_str!("../../media/cos.toml");

    let mk_ev = |seq: u64, kind: &str, payload: Value| {
        sample_event(seq, kind, "agent:sync", payload, 10_000)
    };

    // 1. tasks: payload.task_id on flat StoreEvent.payload
    let tasks = parse_and_validate_cos_manifest(TASKS_COS, TrustRing::Ring1a, Some("tasks")).unwrap();
    let tasks_trig = &tasks.manifest.triggers[0];
    assert_eq!(tasks_trig.subject_key_field.as_deref(), Some("payload.task_id"));
    let tasks_env = normalize_store_event(
        &mk_ev(1, "trace.task_nudge", json!({ "task_id": "task-42" })),
        &NormalizeContext {
            trigger_id: "tasks.wait_and_nudge",
            trigger_def: Some(tasks_trig),
            resolved_scope_id: Some("proj-alpha"),
            server_provenance: Some(CommitProvenance::Request),
            ..NormalizeContext::new("tasks.wait_and_nudge", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(tasks_env.subject_key.as_deref(), Some("task-42"));
    assert_eq!(tasks_env.dedupe_key, "tasks:proj-alpha:trace.task_nudge:1");
    assert_eq!(tasks_env.tier, TriggerTier::Digest);

    // 2. flywheel: payload.suite_id + urgent_when_json { "payload.severity" = "critical" }
    let fw = parse_and_validate_cos_manifest(FLYWHEEL_COS, TrustRing::Ring1a, Some("flywheel")).unwrap();
    let fw_trig = &fw.manifest.triggers[0];
    let fw_urgent = normalize_store_event(
        &mk_ev(
            2,
            "trace.flywheel_health",
            json!({ "suite_id": "cycle-time-health", "severity": "critical" }),
        ),
        &NormalizeContext {
            trigger_def: Some(fw_trig),
            server_provenance: Some(CommitProvenance::Request),
            ..NormalizeContext::new("flywheel.health_and_control", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(fw_urgent.subject_key.as_deref(), Some("cycle-time-health"));
    assert_eq!(fw_urgent.tier, TriggerTier::Urgent);

    let fw_normal = normalize_store_event(
        &mk_ev(
            3,
            "trace.flywheel_health",
            json!({ "suite_id": "cycle-time-health", "severity": "warn" }),
        ),
        &NormalizeContext {
            trigger_def: Some(fw_trig),
            server_provenance: Some(CommitProvenance::Request),
            ..NormalizeContext::new("flywheel.health_and_control", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(fw_normal.subject_key.as_deref(), Some("cycle-time-health"));
    assert_eq!(fw_normal.tier, TriggerTier::Digest);

    // 3. github: payload.issue_key + urgent_when_json { "payload.labels_contains" = "p0" }
    let gh = parse_and_validate_cos_manifest(GITHUB_COS, TrustRing::Ring1a, Some("github")).unwrap();
    let gh_trig = &gh.manifest.triggers[0];
    let gh_urgent = normalize_store_event(
        &mk_ev(
            4,
            "github.comment.synced",
            json!({
                "issue_key": "acme/repo#412",
                "repo": "acme/repo",
                "issue_number": 412,
                "event_id": "ev-9",
                "labels_contains": "p0"
            }),
        ),
        &NormalizeContext {
            trigger_def: Some(gh_trig),
            server_provenance: Some(CommitProvenance::UntrustedData),
            ..NormalizeContext::new("github.issue_activity", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(gh_urgent.subject_key.as_deref(), Some("acme/repo#412"));
    assert_eq!(gh_urgent.dedupe_key, "github:acme/repo:412:ev-9");
    assert_eq!(gh_urgent.tier, TriggerTier::Urgent);
    assert_eq!(gh_urgent.provenance, CommitProvenance::UntrustedData);

    // 4. media: payload.node_id on flat StoreEvent.payload (plus weekday_digest)
    let media = parse_and_validate_cos_manifest(MEDIA_COS, TrustRing::Ring1a, Some("media")).unwrap();
    let media_cdc = &media.manifest.triggers[0];
    let media_env = normalize_store_event(
        &mk_ev(5, "node.put", json!({ "node_id": "media:prop:77" })),
        &NormalizeContext {
            trigger_def: Some(media_cdc),
            server_provenance: Some(CommitProvenance::UntrustedData),
            ..NormalizeContext::new("media.proposal_cdc", Some("personal"))
        },
    )
    .unwrap();
    assert_eq!(media_env.subject_key.as_deref(), Some("media:prop:77"));
    assert_eq!(media_env.dedupe_key, "media:proposal:personal:media:prop:77:5");

    // Nested "payload" object stays authoritative and never falls back to outer sibling keys.
    let nested_hit = normalize_store_event(
        &mk_ev(
            6,
            "trace.flywheel_health",
            json!({
                "suite_id": "outer-suite",
                "severity": "critical",
                "payload": { "suite_id": "inner-suite", "severity": "info" }
            }),
        ),
        &NormalizeContext {
            trigger_def: Some(fw_trig),
            server_provenance: Some(CommitProvenance::Request),
            ..NormalizeContext::new("flywheel.health_and_control", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(nested_hit.subject_key.as_deref(), Some("inner-suite"));
    assert_eq!(nested_hit.tier, TriggerTier::Digest);

    let nested_miss = normalize_store_event(
        &mk_ev(
            7,
            "trace.flywheel_health",
            json!({
                "suite_id": "outer-suite",
                "severity": "critical",
                "payload": {}
            }),
        ),
        &NormalizeContext {
            trigger_def: Some(fw_trig),
            server_provenance: Some(CommitProvenance::Request),
            ..NormalizeContext::new("flywheel.health_and_control", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(nested_miss.subject_key, None);
    assert_eq!(nested_miss.tier, TriggerTier::Digest);

    // Prototype-pollution segments remain rejected even after stripping "payload.".
    let mut proto_trig = tasks_trig.clone();
    proto_trig.subject_key_field = Some("payload.__proto__".to_string());
    let proto_env = normalize_store_event(
        &mk_ev(8, "trace.task_nudge", json!({ "task_id": "task-42" })),
        &NormalizeContext {
            trigger_def: Some(&proto_trig),
            server_provenance: Some(CommitProvenance::Request),
            ..NormalizeContext::new("tasks.wait_and_nudge", Some("proj-alpha"))
        },
    )
    .unwrap();
    assert_eq!(proto_env.subject_key, None);
}

//! Behavioral & OOP RPC tests for offline Dreaming memory consolidation, `>= 2`-session
//! generalization gate, owner-approval override, and `<= 2 KiB` `kb:index` prompt diet.

use impromptu_core::agent::{
    validate_compaction_output, CompactionBudget, CompactionDecision, CompactionProbe,
    CompactionTrigger, Compactor, NodeSpan, PinnedSlots, SpanItem,
};
use impromptu_core::plugin::{
    HelloParams, HostContext, ShutdownParams, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_core::state::Node;
use impromptu_core::{IfcLabel, RecordClass, TrustClass};
use impromptu_knowledge::{
    dream_lesson_node_id, enforce_lesson_generalization_gate, find_knowledge_bin,
    join_span_ifc_labels, plan_dream_consolidation, CreateKnowledgeReq, DreamCompactionPayload, DreamCompactor, DreamConsolidateReport,
    DreamConsolidateReq, DreamObservation, DreamObservationKind, HydrationProfile, KnowledgeConfig,
    KnowledgeEngine, KnowledgeReadResult, MemoryTurnState as State, ReadKnowledgeReq,
    SearchKnowledgeReq, UpdateKnowledgeReq, AC_LINEAGE_PARTIAL_TAG, ARTIFACT_NODE_KIND,
    DREAM_COMPACTION_KIND, DREAM_COMPACTOR_ID, DREAM_COMPACTOR_TRIGGERS,
    DREAM_OBSERVATION_SPAN_KIND, KB_CANDIDATE_TAG, KB_FENCE_CLOSE, KB_FENCE_OPEN,
    KB_INDEX_MAX_BYTES, KB_INDEX_NODE_ID, METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
    METHOD_KNOWLEDGE_READ, ROSETTA_HARD_CAP_BYTES, ROSETTA_TARGET_BYTES, RPC_VERSION,
    VISIBILITY_OWNER_ONLY_TAG,
};
use impromptu_knowledge::PLUGIN_NAME;
use impromptu_store::{
    in_memory_store, register_store_bridge_rpcs, Caller, CommitOp, NodeQuery, Store,
    STORE_PRINCIPAL,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::BufReader;
use tokio::process::Command;

fn extract_fenced_kb(sys: &str) -> &str {
    let start = sys.find(KB_FENCE_OPEN).expect("missing <knowledge-base-data> open fence");
    let end = sys[start..]
        .find(KB_FENCE_CLOSE)
        .map(|i| start + i + KB_FENCE_CLOSE.len())
        .expect("missing </knowledge-base-data> close fence");
    &sys[start..end]
}

fn seed_system_tags(store: &Store, id: &str, extra_tags: &[&str], promote_lesson: bool, clear_ttl: bool) {
    let mut node = store.node_get(id).unwrap().expect("seeded node exists");
    let mut body_tags: Vec<String> = node
        .body
        .get("tags")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    for &tag in extra_tags {
        if !body_tags.iter().any(|t| t == tag) {
            body_tags.push(tag.to_string());
        }
        if !node.tags.iter().any(|t| t == tag) {
            node.tags.push(tag.to_string());
        }
    }
    if promote_lesson {
        body_tags.retain(|t| t != KB_CANDIDATE_TAG);
        node.tags.retain(|t| t != KB_CANDIDATE_TAG);
        if !body_tags.iter().any(|t| t == "kb:lessons") {
            body_tags.push("kb:lessons".into());
        }
        if !node.tags.iter().any(|t| t == "kb:lessons") {
            node.tags.push("kb:lessons".into());
        }
    }
    node.body["tags"] = json!(body_tags);
    if clear_ttl {
        node.body["expires_at_ms"] = Value::Null;
    }
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some(node.id),
                tags: node.tags,
                owner: node.owner,
                body: node.body,
            }],
        )
        .unwrap();
}

#[test]
fn generalization_gate_holds_single_session_as_candidate_and_promotes_on_two_or_owner() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(
        store.clone(),
        KnowledgeConfig {
            role: Some("lead".into()),
            hydration_profile: Some(HydrationProfile::Coordinator),
            ..Default::default()
        },
    );

    // 1. Direct `kb:lessons` with 0 or 1 evidence session -> held as `kb:candidate` (excluded from global KB).
    let zero_ev = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Red button overfit rule".into(),
            summary: Some("Never touch red button".into()),
            body: Some(json!("SINGLE_SESSION_OVERFIT_BODY")),
            tags: vec!["kb:lessons".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(zero_ev.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!zero_ev.header.tags.contains(&"kb:lessons".to_string()));

    let one_ev = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Single session duplicate evidence".into(),
            summary: Some("Observed twice in same session".into()),
            body: Some(json!("ONE_SESSION_ONLY_BODY")),
            tags: vec![
                "kb:lessons".into(),
                "evidence:sess_alpha".into(),
                "evidence:sess_alpha".into(),
            ],
            ..Default::default()
        })
        .unwrap();
    assert!(one_ev.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!one_ev.header.tags.contains(&"kb:lessons".to_string()));

    // Bare/malformed `provenance:owner-approved` (empty ref or whitespace) must NOT bypass.
    let bad_prov = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Malformed provenance".into(),
            body: Some(json!("BAD_PROVENANCE_BODY")),
            tags: vec![
                "kb:lessons".into(),
                "provenance:owner-approved".into(),
                "provenance:owner-approved:post 1".into(),
            ],
            ..Default::default()
        })
        .unwrap();
    assert!(bad_prov.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!bad_prov.header.tags.contains(&"kb:lessons".to_string()));
    assert!(!bad_prov.header.tags.iter().any(|t| t.starts_with("provenance:")));

    // Direct gate predicate still rejects duplicate 1-session evidence & malformed provenance,
    // and promotes on valid owner-approved provenance or >= 2 independent evidence sessions.
    assert!(enforce_lesson_generalization_gate(vec![
        "kb:lessons".into(),
        "evidence:sess_alpha".into(),
        "evidence:sess_alpha".into(),
    ])
    .contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(enforce_lesson_generalization_gate(vec![
        "kb:lessons".into(),
        "provenance:owner-approved".into(),
        "provenance:owner-approved:post 1".into(),
    ])
    .contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(enforce_lesson_generalization_gate(vec![
        "kb:lessons".into(),
        "provenance:owner-approved:msg-100".into(),
    ])
    .contains(&"kb:lessons".to_string()));
    let two_ev_gated = enforce_lesson_generalization_gate(vec![
        KB_CANDIDATE_TAG.into(),
        "kb:lessons".into(),
        "evidence:sess_alpha".into(),
        "evidence:sess_beta".into(),
    ]);
    assert!(two_ev_gated.contains(&"kb:lessons".to_string()));
    assert!(!two_ev_gated.contains(&KB_CANDIDATE_TAG.to_string()));

    // 2. External `create` cannot self-tag `provenance:owner-approved:<ref>`; once minted in Store
    //    it promotes and hydrates immediately.
    let owner_ok = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Owner-approved lesson".into(),
            summary: Some("Use shared build caches for heavy builds".into()),
            body: Some(json!("OWNER_APPROVED_LESSON_BODY")),
            tags: vec!["kb:lessons".into(), "provenance:owner-approved:msg-100".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(owner_ok.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!owner_ok.header.tags.contains(&"kb:lessons".to_string()));
    assert!(!owner_ok.header.tags.iter().any(|t| t.starts_with("provenance:")));
    seed_system_tags(
        &store,
        &owner_ok.header.id,
        &["provenance:owner-approved:msg-100"],
        true,
        true,
    );

    // Hydrated startup memory shows only owner-approved lesson, never the 1-session candidates.
    let sys_before = eng
        .turn_start_memory_patch(&State::default())
        .unwrap()
        .append_system
        .unwrap();
    assert!(sys_before.contains("Owner-approved lesson"));
    assert!(!sys_before.contains("Red button overfit rule"));
    assert!(!sys_before.contains("Single session duplicate evidence"));
    assert!(!sys_before.contains("Malformed provenance"));

    // 3. External `update` cannot forge `evidence:*` to promote `kb:candidate` -> `kb:lessons`;
    //    system-minted 2-session evidence promotes and hydrates.
    let rejected_promote = eng
        .update(UpdateKnowledgeReq {
            id: one_ev.header.id.clone(),
            expected_version: Some(one_ev.header.version),
            tags: Some(vec![
                "kb:lessons".into(),
                "evidence:sess_alpha".into(),
                "evidence:sess_beta".into(),
            ]),
            ..Default::default()
        })
        .unwrap();
    assert!(rejected_promote.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!rejected_promote.header.tags.contains(&"kb:lessons".to_string()));
    assert!(!rejected_promote.header.tags.iter().any(|t| t.starts_with("evidence:")));
    seed_system_tags(
        &store,
        &one_ev.header.id,
        &["evidence:sess_alpha", "evidence:sess_beta"],
        true,
        false,
    );

    let sys_after = eng
        .turn_start_memory_patch(&State::default())
        .unwrap()
        .append_system
        .unwrap();
    assert!(sys_after.contains("Single session duplicate evidence"));
    assert!(extract_fenced_kb(&sys_after).len() <= KB_INDEX_MAX_BYTES);
}

#[test]
fn dream_consolidate_dedups_suppresses_dismissed_and_enforces_2kib_index_diet_and_kv_stability() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(
        store.clone(),
        KnowledgeConfig {
            role: Some("lead".into()),
            hydration_profile: Some(HydrationProfile::Coordinator),
            ..Default::default()
        },
    );

    // Seed 12 bulky KB docs (> 13 KiB total; 3 per category) plus 12 more to test truncation while
    // keeping all 4 priority tiers visible inside `<= 2048 B` (`kb:decisions` > `kb:runbook` > `kb:map` > `kb:lessons`).
    for i in 0..12 {
        let large_body = format!("DETAIL_BODY_{i:02} {}", "X".repeat(1_100));
        let tag = match i % 4 {
            0 => "kb:decisions",
            1 => "kb:runbook",
            2 => "kb:map",
            _ => "kb:lessons",
        };
        let seeded = eng
            .create(CreateKnowledgeReq {
                kind: Some("doc".into()),
                title: format!("KB {i:02}"),
                summary: Some(format!("Summary {i:02}")),
                body: Some(json!(large_body)),
                tags: vec![tag.into()],
                ..Default::default()
            })
            .unwrap();
        seed_system_tags(
            &store,
            &seeded.header.id,
            &["evidence:seed_s1", "evidence:seed_s2"],
            tag == "kb:lessons",
            false,
        );
    }

    // Cycle 1: 1-session friction -> held as `kb:candidate`; 2-session defect -> promoted to `kb:lessons`.
    let r1 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![
                DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "sess-1".into(),
                    fingerprint: "cargo_lock_timeout".into(),
                    title: "Avoid overlapping cargo builds".into(),
                    summary: "Serialize cargo test invocations or isolate target dir".into(),
                    applies_when: Some("cargo".into()),
                    tags: vec!["rust".into()],
                    ref_id: None,
                },
                DreamObservation {
                    kind: Some(DreamObservationKind::ResolvedDefect),
                    session_id: "task-101".into(),
                    fingerprint: "missing_build_entry".into(),
                    title: "Update BUILD srcs when adding Rust modules".into(),
                    summary: "Add new .rs files to rust_library srcs in BUILD".into(),
                    applies_when: Some("cargo".into()),
                    tags: vec!["build".into()],
                    ref_id: Some("task-101".into()),
                },
                DreamObservation {
                    kind: Some(DreamObservationKind::ResolvedDefect),
                    session_id: "task-102".into(),
                    fingerprint: "missing_build_entry".into(),
                    title: "Update BUILD srcs when adding Rust modules".into(),
                    summary: "Include new tests in BUILD".into(),
                    applies_when: Some("cargo".into()),
                    tags: vec!["build".into()],
                    ref_id: Some("task-102".into()),
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r1.candidates_created, 1);
    assert_eq!(r1.lessons_promoted, 1);
    assert_eq!(r1.index_id.as_deref(), Some(KB_INDEX_NODE_ID));
    assert!(r1.index_bytes > 0 && r1.index_bytes <= KB_INDEX_MAX_BYTES);

    let cargo_id = dream_lesson_node_id("cargo_lock_timeout");
    let build_id = dream_lesson_node_id("missing_build_entry");
    let cargo_rec = eng.read(ReadKnowledgeReq { id: cargo_id.clone(), ..Default::default() }).unwrap();
    assert!(cargo_rec.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!cargo_rec.header.tags.contains(&"kb:lessons".to_string()));
    let build_rec = eng.read(ReadKnowledgeReq { id: build_id.clone(), ..Default::default() }).unwrap();
    assert!(build_rec.header.tags.contains(&"kb:lessons".to_string()));

    // Default Turn 1 startup hydration is <= 2048 bytes (compact pointer/summary index) and KV-cache
    // prefix remains byte-identical across Turns 1..3 even after later consolidation!
    let mut state = State::default();
    let p1 = eng.turn_start_memory_patch(&state).unwrap();
    let sys1 = p1.append_system.clone().unwrap();
    let kb1 = extract_fenced_kb(&sys1);
    assert!(
        kb1.len() <= KB_INDEX_MAX_BYTES,
        "hydrated KB block must be <= {KB_INDEX_MAX_BYTES} B, got {}",
        kb1.len()
    );
    assert!(
        kb1.contains("[kb:decisions"),
        "deterministic priority sort puts kb:decisions first: {kb1}"
    );
    // Verify deterministic sort order of `kb:index` content itself.
    let idx_doc = eng
        .read(ReadKnowledgeReq {
            id: KB_INDEX_NODE_ID.into(),
            max_chars: Some(4096),
            ..Default::default()
        })
        .unwrap();
    assert!(idx_doc.body.len() <= KB_INDEX_MAX_BYTES);
    let pos_dec = idx_doc.body.find("[kb:decisions").unwrap();
    let pos_run = idx_doc.body.find("[kb:runbook").unwrap();
    let pos_map = idx_doc.body.find("[kb:map").unwrap();
    assert!(pos_dec < pos_run && pos_run < pos_map, "expected deterministic category order");

    state.apply_patch(p1);
    // On-demand recall via `knowledge_read` / `knowledge_search` still retrieves full >1 KiB body!
    let recalled = eng
        .search(SearchKnowledgeReq {
            query: Some("Update BUILD srcs".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(recalled.items.iter().any(|h| h.id == build_id));
    let full_build = eng
        .read(ReadKnowledgeReq { id: build_id.clone(), ..Default::default() })
        .unwrap();
    assert!(full_build.body.contains("Include new tests in BUILD"));

    // Cycle 2: 2nd session promotes `cargo_lock_timeout`, and `DismissedProposal` suppresses `missing_build_entry`.
    let r2 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![
                DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "sess-2".into(),
                    fingerprint: "cargo_lock_timeout".into(),
                    title: "Avoid overlapping cargo builds".into(),
                    summary: "Use shared lock or target dir".into(),
                    ..Default::default()
                },
                DreamObservation {
                    kind: Some(DreamObservationKind::DismissedProposal),
                    session_id: "human:alice".into(),
                    fingerprint: "missing_build_entry".into(),
                    title: "Dismissed rule".into(),
                    summary: "Already enforced by verifier".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r2.lessons_promoted, 1);
    assert_eq!(r2.suppressed_dismissed, 1);
    let cargo_after = eng.read(ReadKnowledgeReq { id: cargo_id.clone(), ..Default::default() }).unwrap();
    assert!(cargo_after.header.tags.contains(&"kb:lessons".to_string()));
    let build_after = eng.read(ReadKnowledgeReq { id: build_id.clone(), ..Default::default() }).unwrap();
    assert!(build_after.header.tags.contains(&"kb:superseded".to_string()));
    assert!(!build_after.header.tags.contains(&"kb:lessons".to_string()));

    // Cycle 3: Re-observing suppressed fingerprint stays suppressed!
    let r3 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![DreamObservation {
                kind: Some(DreamObservationKind::ResolvedDefect),
                session_id: "task-103".into(),
                fingerprint: "missing_build_entry".into(),
                title: "Should stay suppressed".into(),
                summary: "Ignored".into(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r3.suppressed_dismissed, 1);
    assert_eq!(r3.candidates_created, 0);
    assert_eq!(r3.lessons_promoted, 0);

    // Turn 2+ does NOT mutate frozen `system_prompt` (KV-cache prefix stays byte-identical).
    let p2 = eng.turn_start_memory_patch(&state).unwrap();
    assert!(p2.append_system.is_none());
    state.apply_patch(p2);
    assert_eq!(state.system_prompt, sys1);

    // Pure planner `plan_dream_consolidation` mirrors the exact same behavior cleanly.
    let all_artifacts = store
        .node_query(NodeQuery {
            tags: vec!["artifact".into()],
            ..Default::default()
        })
        .unwrap();
    let (pre, ops, plan_rep) = plan_dream_consolidation(
        &all_artifacts,
        store.now_ms(),
        STORE_PRINCIPAL,
        &DreamConsolidateReq {
            observations: vec![DreamObservation {
                kind: Some(DreamObservationKind::TapeFriction),
                session_id: "sess-only-one".into(),
                fingerprint: "planned_single_session".into(),
                title: "Single session planner test".into(),
                summary: "Held as candidate".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(plan_rep.candidates_created, 1);
    assert_eq!(plan_rep.lessons_promoted, 0);
    assert!(plan_rep.index_bytes <= KB_INDEX_MAX_BYTES);
    store.commit_as(&Caller::store(), &pre, &ops).unwrap();
    let planned_id = dream_lesson_node_id("planned_single_session");
    let planned_rec = eng.read(ReadKnowledgeReq { id: planned_id, ..Default::default() }).unwrap();
    assert!(planned_rec.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
}

#[tokio::test]
async fn live_oop_knowledge_binary_roundtrips_dream_consolidate_rpc() {
    let store = in_memory_store();
    let mut host_reg = RpcRegistry::new();
    register_store_bridge_rpcs(&mut host_reg, store.clone(), PLUGIN_NAME).unwrap();

    let bin = find_knowledge_bin().expect("impromptu-knowledge binary");
    let mut child = Command::new(&bin)
        .env_remove("IMP_STORE_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, host_reg);

    let _hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "lead".into(),
                granted: vec![
                    "tools".into(),
                    "events.blocking".into(),
                    "graph.read".into(),
                    "graph.write".into(),
                ],
                config: serde_json::to_value(KnowledgeConfig::default()).unwrap(),
                host: HostContext {
                    principal: Some("agent:lead".into()),
                    role: Some("lead".into()),
                    store_target: Some("memory".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap();

    let rep: DreamConsolidateReport = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
            serde_json::to_value(&DreamConsolidateReq {
                observations: vec![
                    DreamObservation {
                        kind: Some(DreamObservationKind::TapeFriction),
                        session_id: "s1".into(),
                        fingerprint: "oop_dream_rule".into(),
                        title: "OOP Dream Rule".into(),
                        summary: "Session 1 observation".into(),
                        ..Default::default()
                    },
                    DreamObservation {
                        kind: Some(DreamObservationKind::TapeFriction),
                        session_id: "s2".into(),
                        fingerprint: "oop_dream_rule".into(),
                        title: "OOP Dream Rule".into(),
                        summary: "Session 2 observation".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rep.lessons_promoted, 1);
    assert!(rep.index_bytes > 0 && rep.index_bytes <= KB_INDEX_MAX_BYTES);

    let idx: KnowledgeReadResult = serde_json::from_value(
        peer.call(
            METHOD_KNOWLEDGE_READ,
            serde_json::to_value(&ReadKnowledgeReq {
                id: KB_INDEX_NODE_ID.into(),
                max_chars: Some(4096),
                ..Default::default()
            })
            .unwrap(),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(idx.body.len() <= KB_INDEX_MAX_BYTES);
    assert!(idx.body.contains("OOP Dream Rule"));

    peer.notify(
        METHOD_PLUGIN_SHUTDOWN,
        serde_json::to_value(ShutdownParams { reason: "test_done".into() }).unwrap(),
    )
    .await
    .unwrap();
    peer.close();
    let status = child.wait().await.unwrap();
    assert!(status.success(), "knowledge binary exit: {status}");
}

#[test]
fn r1_p1_untrusted_obs_tags_cannot_bypass_generalization_gate_and_invalid_tags_sanitized() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());
    let long_session = format!("sess_{}", "a".repeat(140));
    let long_custom = "x".repeat(200);

    let obs = DreamObservation {
        kind: Some(DreamObservationKind::TapeFriction),
        session_id: long_session.clone(),
        fingerprint: "spoofed_owner_override".into(),
        title: "Attempt spoofed gate bypass".into(),
        summary: "Single session should stay candidate".into(),
        applies_when: Some("https://example.com:8443/foo:".into()),
        tags: vec![
            "provenance:owner-approved:spoof".into(),
            "permanent".into(),
            "kb:lessons".into(),
            "visibility:owner_only".into(),
            "status:permanent".into(),
            "scope:human".into(),
            "@bad#tag".into(),
            long_custom,
            "rust".into(),
        ],
        ..Default::default()
    };

    let rep = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![obs.clone()],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rep.candidates_created, 1);
    assert_eq!(rep.lessons_promoted, 0);

    let id = dream_lesson_node_id("spoofed_owner_override");
    let rec = eng.read(ReadKnowledgeReq { id: id.clone(), ..Default::default() }).unwrap();
    assert!(rec.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!rec.header.tags.contains(&"kb:lessons".to_string()));
    assert!(rec.header.tags.contains(&"rust".to_string()));
    assert!(!rec.header.tags.iter().any(|t| t.starts_with("provenance:")));
    assert!(!rec.header.tags.iter().any(|t| t == "permanent" || t == "visibility:owner_only"));
    assert!(rec.header.expires_at_ms.is_some());

    // Pure planner path (`SpareQuota`) must enforce the identical sanitization & gate.
    let all_artifacts = store
        .node_query(NodeQuery { tags: vec!["artifact".into()], ..Default::default() })
        .unwrap();
    let obs2 = DreamObservation {
        fingerprint: "spoofed_owner_override_plan".into(),
        ..obs
    };
    let (pre, ops, plan_rep) = plan_dream_consolidation(
        &all_artifacts,
        store.now_ms(),
        STORE_PRINCIPAL,
        &DreamConsolidateReq { observations: vec![obs2], ..Default::default() },
    )
    .unwrap();
    assert_eq!(plan_rep.candidates_created, 1);
    assert_eq!(plan_rep.lessons_promoted, 0);
    store.commit_as(&Caller::store(), &pre, &ops).unwrap();
    let planned = eng
        .read(ReadKnowledgeReq {
            id: dream_lesson_node_id("spoofed_owner_override_plan"),
            ..Default::default()
        })
        .unwrap();
    assert!(planned.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    assert!(!planned.header.tags.contains(&"kb:lessons".to_string()));
    assert!(planned.header.expires_at_ms.is_some());
}

#[test]
fn dream_preserves_system_evidence_and_existing_provenance_on_header_and_node_tags() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());

    let mk_obs = |fp: &str, sess: &str, summary: &str| DreamObservation {
        kind: Some(DreamObservationKind::ResolvedDefect),
        session_id: sess.into(),
        fingerprint: fp.into(),
        title: "Keep system provenance".into(),
        summary: summary.into(),
        tags: vec!["provenance:owner-approved:forged".into(), "-permanent-".into(), "rust".into()],
        ..Default::default()
    };

    // In-process `consolidate_dream` mints `evidence:*` and preserves prior Store provenance/permanent.
    eng.consolidate_dream(DreamConsolidateReq {
        observations: vec![mk_obs("keep_prov_exec", "sess_one", "first")],
        ..Default::default()
    })
    .unwrap();
    let exec_id = dream_lesson_node_id("keep_prov_exec");
    let exec_node_v1 = store.node_get(&exec_id).unwrap().unwrap();
    assert!(exec_node_v1.has_tag("evidence:sess_one"));
    assert!(!exec_node_v1.has_tag("provenance:owner-approved:forged"));
    assert!(!exec_node_v1.has_tag("permanent"));

    seed_system_tags(
        &store,
        &exec_id,
        &["provenance:owner-approved:msg-77", "permanent"],
        false,
        true,
    );
    eng.consolidate_dream(DreamConsolidateReq {
        observations: vec![mk_obs("keep_prov_exec", "sess_two", "second")],
        ..Default::default()
    })
    .unwrap();
    let exec_rec = eng.read(ReadKnowledgeReq { id: exec_id.clone(), ..Default::default() }).unwrap();
    let exec_node_v2 = store.node_get(&exec_id).unwrap().unwrap();
    for expected in [
        "evidence:sess_one",
        "evidence:sess_two",
        "provenance:owner-approved:msg-77",
        "permanent",
        "kb:lessons",
        "rust",
    ] {
        assert!(exec_rec.header.tags.iter().any(|t| t == expected), "header missing {expected}");
        assert!(exec_node_v2.has_tag(expected), "node missing {expected}");
    }
    assert!(!exec_rec.header.tags.iter().any(|t| t == "provenance:owner-approved:forged"));
    assert!(!exec_node_v2.has_tag("provenance:owner-approved:forged"));
    assert_eq!(exec_rec.header.expires_at_ms, None);

    // Pure `plan_dream_consolidation` mirrors the same `header.tags` and `node.tags` preservation.
    let all = store
        .node_query(NodeQuery { tags: vec!["artifact".into()], ..Default::default() })
        .unwrap();
    let (pre, ops, _) = plan_dream_consolidation(
        &all,
        store.now_ms(),
        STORE_PRINCIPAL,
        &DreamConsolidateReq {
            observations: vec![mk_obs("keep_prov_exec", "sess_three", "third")],
            ..Default::default()
        },
    )
    .unwrap();
    store.commit_as(&Caller::store(), &pre, &ops).unwrap();
    let exec_rec_v3 = eng.read(ReadKnowledgeReq { id: exec_id.clone(), ..Default::default() }).unwrap();
    let exec_node_v3 = store.node_get(&exec_id).unwrap().unwrap();
    for expected in [
        "evidence:sess_one",
        "evidence:sess_two",
        "evidence:sess_three",
        "provenance:owner-approved:msg-77",
        "permanent",
        "kb:lessons",
    ] {
        assert!(exec_rec_v3.header.tags.iter().any(|t| t == expected), "v3 header missing {expected}");
        assert!(exec_node_v3.has_tag(expected), "v3 node missing {expected}");
    }
    assert!(!exec_node_v3.has_tag("provenance:owner-approved:forged"));
}

#[test]
fn r1_p1_dismissal_before_creation_persists_tombstone_and_kb_superseded_blocks_repromotion() {
    use impromptu_knowledge::dream::dream_dismissed_tag;

    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());
    let long_fp = format!("very_long_dismissed_fingerprint_{}", "z".repeat(130));

    // Cycle 1: Dismiss before any `kn-dream-*` exists (with >112-char fp).
    let r1 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![DreamObservation {
                kind: Some(DreamObservationKind::DismissedProposal),
                session_id: "lead".into(),
                fingerprint: long_fp.clone(),
                title: "Pre-dismissed noisy hint".into(),
                summary: "Rejected before creation".into(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r1.suppressed_dismissed, 1);
    let tomb_id = dream_lesson_node_id(&long_fp);
    let tomb = eng.read(ReadKnowledgeReq { id: tomb_id.clone(), ..Default::default() }).unwrap();
    assert!(tomb.header.tags.contains(&"kb:superseded".to_string()));
    assert!(tomb.header.tags.contains(&dream_dismissed_tag(&long_fp)));

    // Cycle 2: 2+ independent sessions arrive later -> must stay suppressed!
    let r2 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![
                DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "s1".into(),
                    fingerprint: long_fp.clone(),
                    title: "Pre-dismissed noisy hint".into(),
                    summary: "Session 1".into(),
                    ..Default::default()
                },
                DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "s2".into(),
                    fingerprint: long_fp.clone(),
                    title: "Pre-dismissed noisy hint".into(),
                    summary: "Session 2".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r2.suppressed_dismissed, 1);
    assert_eq!(r2.lessons_promoted, 0);
    assert_eq!(r2.candidates_created, 0);

    // Direct `kb:superseded` tag on an existing `kn-dream-*` (without `dream:dismissed:*`)
    // also prevents re-promotion in both `consolidate_dream` and `plan_dream_consolidation`.
    let r3 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![
                DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "s1".into(),
                    fingerprint: "operator_superseded_fp".into(),
                    title: "Operator superseded".into(),
                    summary: "S1".into(),
                    ..Default::default()
                },
                DreamObservation {
                    kind: Some(DreamObservationKind::TapeFriction),
                    session_id: "s2".into(),
                    fingerprint: "operator_superseded_fp".into(),
                    title: "Operator superseded".into(),
                    summary: "S2".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r3.lessons_promoted, 1);
    let op_id = dream_lesson_node_id("operator_superseded_fp");
    let cur = eng.read(ReadKnowledgeReq { id: op_id.clone(), ..Default::default() }).unwrap();
    eng.update(UpdateKnowledgeReq {
        id: op_id.clone(),
        expected_version: Some(cur.header.version),
        tags: Some(vec!["kb:superseded".into()]),
        ..Default::default()
    })
    .unwrap();

    let r4 = eng
        .consolidate_dream(DreamConsolidateReq {
            observations: vec![DreamObservation {
                kind: Some(DreamObservationKind::TapeFriction),
                session_id: "s3".into(),
                fingerprint: "operator_superseded_fp".into(),
                title: "Operator superseded".into(),
                summary: "S3".into(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r4.suppressed_dismissed, 1);
    assert_eq!(r4.lessons_promoted, 0);
    let after = eng.read(ReadKnowledgeReq { id: op_id, ..Default::default() }).unwrap();
    assert!(after.header.tags.contains(&"kb:superseded".to_string()));
    assert!(!after.header.tags.contains(&"kb:lessons".to_string()));

    let all_artifacts = store
        .node_query(NodeQuery { tags: vec!["artifact".into()], ..Default::default() })
        .unwrap();
    let (_pre, ops, plan_rep) = plan_dream_consolidation(
        &all_artifacts,
        store.now_ms(),
        STORE_PRINCIPAL,
        &DreamConsolidateReq {
            observations: vec![DreamObservation {
                kind: Some(DreamObservationKind::TapeFriction),
                session_id: "s4".into(),
                fingerprint: "operator_superseded_fp".into(),
                title: "Operator superseded".into(),
                summary: "S4".into(),
                ..Default::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(plan_rep.suppressed_dismissed, 1);
    assert!(ops.is_empty() || plan_rep.lessons_promoted == 0);
}

#[test]
fn r1_p2_incremental_summary_preserved_and_empty_snippet_omitted_in_kb_index() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(store.clone(), KnowledgeConfig::default());
    eng.consolidate_dream(DreamConsolidateReq {
        observations: vec![DreamObservation {
            kind: Some(DreamObservationKind::TapeFriction),
            session_id: "s1".into(),
            fingerprint: "multi_clue_lesson".into(),
            title: "Multi clue lesson".into(),
            summary: "First clue".into(),
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();
    eng.consolidate_dream(DreamConsolidateReq {
        observations: vec![DreamObservation {
            kind: Some(DreamObservationKind::TapeFriction),
            session_id: "s2".into(),
            fingerprint: "multi_clue_lesson".into(),
            title: "Multi clue lesson".into(),
            summary: "Second clue".into(),
            ..Default::default()
        }],
        ..Default::default()
    })
    .unwrap();

    let id = dream_lesson_node_id("multi_clue_lesson");
    let rec = eng.read(ReadKnowledgeReq { id, ..Default::default() }).unwrap();
    assert!(rec.header.summary.contains("First clue"), "summary: {}", rec.header.summary);
    assert!(rec.header.summary.contains("Second clue"), "summary: {}", rec.header.summary);

    // An approved `kb:map` entry with empty summary and empty body must omit ` — ` in `kn-kb-index`.
    let empty_doc = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Title Only Entry".into(),
            summary: Some(String::new()),
            body: Some(json!("")),
            tags: vec!["kb:map".into()],
            ..Default::default()
        })
        .unwrap();
    eng.consolidate_dream(DreamConsolidateReq::default()).unwrap();
    let idx = eng
        .read(ReadKnowledgeReq { id: KB_INDEX_NODE_ID.into(), ..Default::default() })
        .unwrap();
    let expected_line = format!("- [kb:map] **Title Only Entry** (`aux://{}`)", empty_doc.header.id);
    assert!(idx.body.contains(&expected_line), "idx: {}", idx.body);
    assert!(!idx.body.contains(&format!("{expected_line} —")), "idx: {}", idx.body);
}

fn default_compaction_budget() -> CompactionBudget {
    CompactionBudget {
        max_output_tokens: 2_048,
        max_output_bytes: ROSETTA_TARGET_BYTES,
        min_kept_tail_items: 1,
        max_derived_from: 32,
        max_wall_ms: 5_000,
    }
}

fn default_pinned_slots(pinned_item_ids: Vec<&str>) -> PinnedSlots {
    PinnedSlots {
        reserved_tokens: 64,
        reserved_bytes: 256,
        slot_digests: vec![
            ("system[0]".into(), "aaaabbbb".into()),
            ("system[1]".into(), "ccccdddd".into()),
        ],
        pinned_item_ids: pinned_item_ids.into_iter().map(str::to_string).collect(),
    }
}

fn obs_span_item(
    id: &str,
    session_id: &str,
    fingerprint: &str,
    title: &str,
    summary: &str,
    pair_group: Option<&str>,
    label: Option<&IfcLabel>,
) -> SpanItem {
    let obs = DreamObservation {
        kind: Some(DreamObservationKind::TapeFriction),
        session_id: session_id.into(),
        fingerprint: fingerprint.into(),
        title: title.into(),
        summary: summary.into(),
        applies_when: Some("rust".into()),
        tags: vec!["rust".into()],
        ref_id: None,
    };
    let mut payload = json!({ "observation": obs });
    if let Some(lbl) = label {
        payload["ifc_label"] = serde_json::to_value(lbl).unwrap();
    }
    let bytes = serde_json::to_vec(&payload).unwrap().len() as u64;
    SpanItem {
        id: id.into(),
        kind: DREAM_OBSERVATION_SPAN_KIND.into(),
        est_tokens: bytes.div_ceil(4),
        bytes,
        pair_group: pair_group.map(str::to_string),
        payload,
    }
}

fn decode_dream_payload(item: &SpanItem) -> DreamCompactionPayload {
    assert_eq!(item.kind, DREAM_COMPACTION_KIND);
    serde_json::from_value(item.payload.clone()).expect("valid DreamCompactionPayload")
}

#[test]
fn dream_compactor_triggers_and_should_run_enforce_inv_pkg_05() {
    let comp = DreamCompactor { min_idle_ms: 30_000, ..DreamCompactor::default() };
    assert_eq!(comp.id(), DREAM_COMPACTOR_ID);
    assert!(!comp.triggers().is_empty());
    assert_eq!(comp.triggers(), DREAM_COMPACTOR_TRIGGERS);
    assert_eq!(
        comp.triggers(),
        &[CompactionTrigger::ScopeClosed, CompactionTrigger::IdleTick]
    );

    let base_probe = |trigger: CompactionTrigger| CompactionProbe {
        trigger,
        scope_id: "scope-1".into(),
        item_count: 4,
        est_tokens: 500,
        total_bytes: 2_000,
        budget: default_compaction_budget(),
        last_tool_output_bytes: None,
        idle_ms: Some(60_000),
        prior_compactions: 0,
        in_compaction: false,
    };

    // Recursion guard: `in_compaction == true` MUST return `Skip` on all 5 triggers.
    for &trigger in CompactionTrigger::ALL {
        let mut p = base_probe(trigger);
        p.in_compaction = true;
        assert_eq!(
            comp.should_run(&p),
            CompactionDecision::Skip,
            "must skip when in_compaction=true on {trigger:?}"
        );
    }

    // Fires strictly on declared triggers (`scope.closed`, `idle.tick`).
    assert_eq!(
        comp.should_run(&base_probe(CompactionTrigger::ScopeClosed)),
        CompactionDecision::RunBackground
    );
    assert_eq!(
        comp.should_run(&base_probe(CompactionTrigger::IdleTick)),
        CompactionDecision::RunBackground
    );
    for trigger in [
        CompactionTrigger::ToolDone,
        CompactionTrigger::TurnDone,
        CompactionTrigger::HighWater,
    ] {
        assert_eq!(
            comp.should_run(&base_probe(trigger)),
            CompactionDecision::Skip,
            "must skip undeclared trigger {trigger:?}"
        );
    }

    // Idle threshold, nothing-foldable, and zero-budget probes skip cleanly.
    let mut short_idle = base_probe(CompactionTrigger::IdleTick);
    short_idle.idle_ms = Some(29_999);
    assert_eq!(comp.should_run(&short_idle), CompactionDecision::Skip);
    short_idle.idle_ms = None;
    assert_eq!(comp.should_run(&short_idle), CompactionDecision::Skip);
    assert_eq!(
        DreamCompactor::default().should_run(&short_idle),
        CompactionDecision::RunBackground
    );

    let mut no_foldable = base_probe(CompactionTrigger::ScopeClosed);
    no_foldable.item_count = no_foldable.budget.min_kept_tail_items;
    assert_eq!(comp.should_run(&no_foldable), CompactionDecision::Skip);

    let mut zero_bytes = base_probe(CompactionTrigger::ScopeClosed);
    zero_bytes.budget.max_output_bytes = 1;
    assert_eq!(comp.should_run(&zero_bytes), CompactionDecision::Skip);

    let mut zero_tokens = base_probe(CompactionTrigger::ScopeClosed);
    zero_tokens.budget.max_output_tokens = 0;
    assert_eq!(comp.should_run(&zero_tokens), CompactionDecision::Skip);
}

#[tokio::test]
async fn dream_compactor_consolidates_deterministically_and_joins_ifc_labels() {
    let comp = DreamCompactor::default();
    let lbl_a = IfcLabel::new(
        TrustClass::VerifiedHuman,
        BTreeSet::from(["comp:alpha".into()]),
        BTreeSet::from(["team-a".into(), "team-b".into()]),
    );
    let lbl_b = IfcLabel::new(
        TrustClass::ModelGenerated,
        BTreeSet::from(["comp:beta".into()]),
        BTreeSet::from(["team-b".into(), "team-c".into()]),
    );
    let lbl_tail = IfcLabel::new(
        TrustClass::UntrustedExternal,
        BTreeSet::from(["comp:tail-only".into()]),
        BTreeSet::from(["team-z".into()]),
    );

    let map_node = Node {
        id: "kn-map-1".into(),
        tags: vec![ARTIFACT_NODE_KIND.into(), "kb:map".into(), "scope:shared".into()],
        owner: STORE_PRINCIPAL.into(),
        body: json!({
            "artifact_kind": "doc",
            "title": "Repo Map",
            "summary": "Core plus packages star layout",
            "tags": ["kb:map"],
            "artifact_version": 1,
            "ifc_label": lbl_a,
        }),
        version: 1,
        updated_at: 1_000,
        deleted: false,
    };
    let map_payload = serde_json::to_value(&map_node).unwrap();
    let map_item = SpanItem {
        id: "n-map".into(),
        kind: ARTIFACT_NODE_KIND.into(),
        est_tokens: 40,
        bytes: 160,
        pair_group: None,
        payload: map_payload,
    };

    let span = NodeSpan {
        scope_id: "scope-42".into(),
        epoch: 7,
        items: vec![
            map_item,
            obs_span_item("o1", "sess-1", "sync_build_srcs", "Sync BUILD", "Keep srcs aligned", None, Some(&lbl_a)),
            obs_span_item("o2", "sess-2", "sync_build_srcs", "Sync BUILD", "Keep srcs aligned", None, Some(&lbl_b)),
            obs_span_item("tail", "sess-3", "other_fp", "Tail", "Kept verbatim", None, Some(&lbl_tail)),
        ],
    };
    let pinned = default_pinned_slots(vec!["tail"]);
    let pinned_before = pinned.clone();
    let budget = default_compaction_budget();

    let out1 = comp.compact(span.clone(), pinned.clone(), budget).await.unwrap();
    let out2 = comp.compact(span.clone(), pinned.clone(), budget).await.unwrap();
    assert_eq!(out1, out2, "DreamCompactor must be deterministic");
    assert_eq!(pinned, pinned_before, "pinned slots must remain byte-identical");
    validate_compaction_output(&span, &pinned, &budget, &out1).unwrap();

    assert_eq!(out1.kept_tail, vec!["tail"]);
    assert_eq!(out1.derived_from, vec!["n-map", "o1", "o2"]);
    assert_eq!(out1.sources_elided, 0);
    assert_eq!(out1.derived_from.len() as u64 + out1.sources_elided, 3);
    assert_eq!(out1.compressed.len(), 1);

    let payload = decode_dream_payload(&out1.compressed[0]);
    assert_eq!(payload.scope_id, "scope-42");
    assert_eq!(payload.epoch, 7);
    assert_eq!(payload.record_class, RecordClass::AdvisoryMemory);
    assert!(!payload.record_class.may_gate_hard_check());
    assert_eq!(payload.folded_count, 3);
    assert_eq!(payload.sources_elided, 0);
    assert_eq!(payload.lessons_promoted, 1);
    assert_eq!(payload.tags, vec!["kb:index"]);
    assert!(!payload.truncated);
    assert!(payload.index_markdown.contains("Repo Map"), "{}", payload.index_markdown);
    assert!(payload.index_markdown.contains("Sync BUILD"), "{}", payload.index_markdown);
    assert!(!payload.index_markdown.contains("Kept verbatim"));

    // IFC label equals exact monotonic join of folded inputs (excluding kept_tail).
    assert_eq!(payload.ifc_label.trust_class, TrustClass::ModelGenerated);
    assert_eq!(
        payload.ifc_label.compartments,
        BTreeSet::from(["comp:alpha".into(), "comp:beta".into()])
    );
    assert_eq!(payload.ifc_label.audience, BTreeSet::from(["team-b".into()]));
    assert!(lbl_a.flows_to(&payload.ifc_label));
    assert!(lbl_b.flows_to(&payload.ifc_label));
}

#[tokio::test]
async fn dream_compactor_preserves_pinned_interleaved_pair_groups_and_normative_policy() {
    let comp = DreamCompactor::default();
    let lbl = IfcLabel::workspace_wide(TrustClass::InternalTool);
    let budget = default_compaction_budget();

    // Interleaved pair groups: keeping `d` (p2) pulls in `b` (p2), which pulls in `c` (p1) -> `a` (p1).
    let span = NodeSpan {
        scope_id: "s-pairs".into(),
        epoch: 1,
        items: vec![
            obs_span_item("pre", "s1", "fp0", "Pre", "Foldable", None, Some(&lbl)),
            obs_span_item("a", "s1", "fp1", "A", "call 1", Some("p1"), Some(&lbl)),
            obs_span_item("b", "s1", "fp2", "B", "call 2", Some("p2"), Some(&lbl)),
            obs_span_item("c", "s1", "fp3", "C", "res 1", Some("p1"), Some(&lbl)),
            obs_span_item("d", "s1", "fp4", "D", "res 2", Some("p2"), Some(&lbl)),
        ],
    };
    let pinned = default_pinned_slots(vec![]);
    let out = comp.compact(span.clone(), pinned.clone(), budget).await.unwrap();
    validate_compaction_output(&span, &pinned, &budget, &out).unwrap();
    assert_eq!(out.kept_tail, vec!["a", "b", "c", "d"]);
    assert_eq!(out.derived_from, vec!["pre"]);
    assert_eq!(out.sources_elided, 0);

    // Pinning the first item (or removing `pre`) yields `cut == 0` with empty `compressed`.
    let pin_first = default_pinned_slots(vec!["pre"]);
    let out_zero = comp.compact(span.clone(), pin_first.clone(), budget).await.unwrap();
    validate_compaction_output(&span, &pin_first, &budget, &out_zero).unwrap();
    assert!(out_zero.compressed.is_empty());
    assert_eq!(out_zero.kept_tail, vec!["pre", "a", "b", "c", "d"]);
    assert!(out_zero.derived_from.is_empty());
    assert_eq!(out_zero.sources_elided, 0);

    // `NormativePolicy` items are never folded into `compressed` (kept verbatim in `kept_tail`),
    // and pinning/policy inside a `pair_group` also retains its earlier partner.
    let mut policy_item = obs_span_item("pol", "s1", "fp-pol", "Policy", "Rule", Some("pg"), Some(&lbl));
    policy_item.kind = "policy".into();
    policy_item.payload = json!({ "record_class": "normative_policy", "ifc_label": lbl });
    let pol_span = NodeSpan {
        scope_id: "s-pol".into(),
        epoch: 2,
        items: vec![
            obs_span_item("x0", "s1", "fpx", "X0", "Folded", None, Some(&lbl)),
            obs_span_item("x1", "s1", "fpy", "X1", "Partner", Some("pg"), Some(&lbl)),
            policy_item,
            obs_span_item("x2", "s1", "fpz", "X2", "After", None, Some(&lbl)),
        ],
    };
    let pol_out = comp
        .compact(
            pol_span.clone(),
            default_pinned_slots(vec![]),
            CompactionBudget { min_kept_tail_items: 0, ..budget },
        )
        .await
        .unwrap();
    assert_eq!(pol_out.derived_from, vec!["x0"]);
    assert_eq!(pol_out.kept_tail, vec!["x1", "pol", "x2"]);

    // Malformed `record_class` fails closed with `E_COMPACT_INPUT`.
    let mut bad_rc = pol_span;
    bad_rc.items[0].payload["record_class"] = json!("not_a_class");
    let err = comp
        .compact(bad_rc, default_pinned_slots(vec![]), budget)
        .await
        .unwrap_err();
    assert_eq!(err.code, "E_COMPACT_INPUT");
}

#[tokio::test]
async fn dream_compactor_lineage_elision_and_duplicate_ids_force_partial_untrusted() {
    let comp = DreamCompactor::default();
    let trusted = IfcLabel::workspace_wide(TrustClass::TrustedSystem);
    let span = NodeSpan {
        scope_id: "s-elide".into(),
        epoch: 3,
        items: (0..5)
            .map(|i| {
                obs_span_item(
                    &format!("n{i}"),
                    &format!("s{i}"),
                    "fp",
                    "T",
                    "S",
                    None,
                    Some(&trusted),
                )
            })
            .collect(),
    };
    let pinned = default_pinned_slots(vec![]);

    for max_derived in [2usize, 0usize] {
        let budget = CompactionBudget {
            min_kept_tail_items: 1,
            max_derived_from: max_derived,
            ..default_compaction_budget()
        };
        let out = comp.compact(span.clone(), pinned.clone(), budget).await.unwrap();
        validate_compaction_output(&span, &pinned, &budget, &out).unwrap();
        assert_eq!(out.derived_from.len(), max_derived);
        assert_eq!(out.sources_elided, (4 - max_derived) as u64);
        assert_eq!(out.derived_from.len() as u64 + out.sources_elided, 4);
        let payload = decode_dream_payload(&out.compressed[0]);
        assert_eq!(payload.ifc_label.trust_class, TrustClass::UntrustedExternal);
        assert!(payload.tags.iter().any(|t| t == AC_LINEAGE_PARTIAL_TAG));
        assert_eq!(payload.sources_elided, out.sources_elided);
    }

    // Duplicate IDs in folded prefix stay distinct in `derived_from` and account the duplicate in
    // `sources_elided`, forcing `ac_lineage:partial` + `UntrustedExternal`.
    let dup_span = NodeSpan {
        scope_id: "s-dup".into(),
        epoch: 4,
        items: vec![
            obs_span_item("dup", "s1", "fp", "T", "S", None, Some(&trusted)),
            obs_span_item("dup", "s2", "fp", "T", "S", None, Some(&trusted)),
            obs_span_item("u1", "s3", "fp", "T", "S", None, Some(&trusted)),
        ],
    };
    let dup_budget = CompactionBudget { min_kept_tail_items: 0, ..default_compaction_budget() };
    let dup_out = comp.compact(dup_span.clone(), pinned.clone(), dup_budget).await.unwrap();
    validate_compaction_output(&dup_span, &pinned, &dup_budget, &dup_out).unwrap();
    assert_eq!(dup_out.derived_from, vec!["dup", "u1"]);
    assert_eq!(dup_out.sources_elided, 1);
    let dup_payload = decode_dream_payload(&dup_out.compressed[0]);
    assert_eq!(dup_payload.ifc_label.trust_class, TrustClass::UntrustedExternal);
    assert!(dup_payload.tags.iter().any(|t| t == AC_LINEAGE_PARTIAL_TAG));
}

#[tokio::test]
async fn dream_compactor_ifc_fail_closed_and_owner_only_isolation() {
    let comp = DreamCompactor::default();
    let pinned = default_pinned_slots(vec![]);
    let budget = CompactionBudget { min_kept_tail_items: 0, ..default_compaction_budget() };

    // Missing `ifc_label` fails closed to `UntrustedExternal`; unlabeled owner-only item adds
    // `visibility:owner_only` compartment and never leaks its canary into `index_markdown`.
    let mut secret_obs1 =
        obs_span_item("sec1", "s1", "secret_fp", "OWNER_SECRET_CANARY", "OWNER_SECRET_BODY", None, None);
    secret_obs1.payload["observation"]["tags"] = json!([VISIBILITY_OWNER_ONLY_TAG]);
    let mut secret_obs2 =
        obs_span_item("sec2", "s2", "secret_fp", "OWNER_SECRET_CANARY", "OWNER_SECRET_BODY", None, None);
    secret_obs2.payload["observation"]["tags"] = json!([VISIBILITY_OWNER_ONLY_TAG]);
    let clean_lbl = IfcLabel::new(
        TrustClass::TrustedSystem,
        BTreeSet::from(["comp:pub".into()]),
        BTreeSet::from(["team-a".into()]),
    );
    let span = NodeSpan {
        scope_id: "s-ifc".into(),
        epoch: 1,
        items: vec![
            obs_span_item("c1", "s1", "pub_fp", "Pub", "Ok", None, Some(&clean_lbl)),
            secret_obs1,
            secret_obs2,
        ],
    };
    let out = comp.compact(span, pinned.clone(), budget).await.unwrap();
    let payload = decode_dream_payload(&out.compressed[0]);
    assert_eq!(payload.ifc_label.trust_class, TrustClass::UntrustedExternal);
    assert_eq!(payload.ifc_label.audience, BTreeSet::from(["team-a".into()]));
    assert!(payload.ifc_label.compartments.contains("comp:pub"));
    assert!(payload.ifc_label.compartments.contains(VISIBILITY_OWNER_ONLY_TAG));
    assert!(!payload.index_markdown.contains("OWNER_SECRET_"));
    assert_eq!(payload.lessons_promoted, 0);

    // Outer `ifc_label` cannot downgrade a stricter nested `body.ifc_label`.
    let nested_item = SpanItem {
        id: "nested".into(),
        kind: "note".into(),
        est_tokens: 10,
        bytes: 40,
        pair_group: None,
        payload: json!({
            "ifc_label": IfcLabel::workspace_wide(TrustClass::TrustedSystem),
            "body": {
                "ifc_label": IfcLabel::new(
                    TrustClass::UntrustedExternal,
                    BTreeSet::from(["comp:inner".into()]),
                    BTreeSet::from(["team-x".into()]),
                )
            }
        }),
    };
    let nested_join =
        join_span_ifc_labels(&[nested_item], IfcLabel::MAX_ROSETTA_COMPARTMENTS, 0).unwrap();
    assert_eq!(nested_join.trust_class, TrustClass::UntrustedExternal);
    assert_eq!(nested_join.compartments, BTreeSet::from(["comp:inner".into()]));
    assert_eq!(nested_join.audience, BTreeSet::from(["team-x".into()]));

    // Disjoint audience intersection -> `E_COMPACT_IFC`.
    let aud_a = IfcLabel::new(TrustClass::InternalTool, BTreeSet::new(), BTreeSet::from(["a".into()]));
    let aud_b = IfcLabel::new(TrustClass::InternalTool, BTreeSet::new(), BTreeSet::from(["b".into()]));
    let disjoint = NodeSpan {
        scope_id: "s-disjoint".into(),
        epoch: 1,
        items: vec![
            obs_span_item("a", "s1", "fp", "T", "S", None, Some(&aud_a)),
            obs_span_item("b", "s2", "fp", "T", "S", None, Some(&aud_b)),
        ],
    };
    assert_eq!(
        comp.compact(disjoint, pinned.clone(), budget).await.unwrap_err().code,
        "E_COMPACT_IFC"
    );

    // Compartment overflow (> MAX_ROSETTA_COMPARTMENTS = 8, even if caller sets higher) -> `E_COMPACT_IFC`.
    let c_left = IfcLabel::new(
        TrustClass::InternalTool,
        (0..5).map(|i| format!("c{i}")).collect(),
        BTreeSet::from(["*".into()]),
    );
    let c_right = IfcLabel::new(
        TrustClass::InternalTool,
        (5..=IfcLabel::MAX_ROSETTA_COMPARTMENTS).map(|i| format!("c{i}")).collect(),
        BTreeSet::from(["*".into()]),
    );
    let over_comp = DreamCompactor { max_compartments: 64, ..DreamCompactor::default() };
    let over_span = NodeSpan {
        scope_id: "s-cap".into(),
        epoch: 1,
        items: vec![
            obs_span_item("l", "s1", "fp", "T", "S", None, Some(&c_left)),
            obs_span_item("r", "s2", "fp", "T", "S", None, Some(&c_right)),
        ],
    };
    assert_eq!(
        over_comp.compact(over_span, pinned.clone(), budget).await.unwrap_err().code,
        "E_COMPACT_IFC"
    );

    // Malformed `ifc_label` -> `E_COMPACT_IFC`; malformed `artifact` -> `E_COMPACT_INPUT`.
    let mut bad_lbl = obs_span_item("bad", "s1", "fp", "T", "S", None, None);
    bad_lbl.payload["ifc_label"] = json!({ "trust_class": "super_admin" });
    assert_eq!(
        comp.compact(
            NodeSpan { scope_id: "s-bad".into(), epoch: 1, items: vec![bad_lbl] },
            pinned.clone(),
            budget,
        )
        .await
        .unwrap_err()
        .code,
        "E_COMPACT_IFC"
    );
    let bad_node = SpanItem {
        id: "bad-node".into(),
        kind: ARTIFACT_NODE_KIND.into(),
        est_tokens: 1,
        bytes: 4,
        pair_group: None,
        payload: json!({ "not_a_node": true }),
    };
    assert_eq!(
        comp.compact(
            NodeSpan { scope_id: "s-bad-node".into(), epoch: 1, items: vec![bad_node] },
            pinned,
            budget,
        )
        .await
        .unwrap_err()
        .code,
        "E_COMPACT_INPUT"
    );
}

#[tokio::test]
async fn dream_compactor_fits_tight_utf8_and_token_budgets_and_rejects_sub_envelope() {
    let comp = DreamCompactor::default();
    let lbl = IfcLabel::workspace_wide(TrustClass::VerifiedHuman);
    let mut items = Vec::new();
    for i in 0..8 {
        let summary = format!("Quote \"escape\" \\ path 日本語テスト 🚀 lesson {i}");
        for s in 1..=2 {
            items.push(obs_span_item(
                &format!("o-{i}-{s}"),
                &format!("sess-{s}"),
                &format!("utf8_lesson_{i}"),
                &format!("Lesson \"#{i}\" 日本語"),
                &summary,
                None,
                Some(&lbl),
            ));
        }
    }
    let span = NodeSpan { scope_id: "s-budget".into(), epoch: 9, items };
    let pinned = default_pinned_slots(vec![]);

    let wide_budget = CompactionBudget {
        max_output_bytes: 1_000_000,
        max_output_tokens: 100_000,
        min_kept_tail_items: 0,
        max_derived_from: 4,
        max_wall_ms: 1_000,
    };
    let wide_out = comp.compact(span.clone(), pinned.clone(), wide_budget).await.unwrap();
    let wide_wire = serde_json::to_vec(&wide_out.compressed).unwrap().len() as u64;
    assert!(wide_wire <= ROSETTA_HARD_CAP_BYTES);
    let wide_tokens = wide_out.compressed[0].est_tokens;

    // Tight byte budget forces UTF-8-safe truncation while preserving `ifc_label` & `ac_lineage:partial`.
    let tight_bytes = wide_wire - 250;
    let tight_byte_budget = CompactionBudget { max_output_bytes: tight_bytes, ..wide_budget };
    let tight_out = comp.compact(span.clone(), pinned.clone(), tight_byte_budget).await.unwrap();
    validate_compaction_output(&span, &pinned, &tight_byte_budget, &tight_out).unwrap();
    let tight_wire = serde_json::to_vec(&tight_out.compressed).unwrap().len() as u64;
    assert!(tight_wire <= tight_bytes);
    let tight_payload = decode_dream_payload(&tight_out.compressed[0]);
    assert!(tight_payload.truncated);
    assert_eq!(tight_payload.ifc_label.trust_class, TrustClass::UntrustedExternal);
    assert!(tight_payload.tags.iter().any(|t| t == AC_LINEAGE_PARTIAL_TAG));
    assert_eq!(tight_out.derived_from.len() as u64 + tight_out.sources_elided, 16);

    // Tight token budget also clips cleanly within `max_output_tokens`.
    let tight_tok = wide_tokens - 60;
    let tight_tok_budget = CompactionBudget { max_output_tokens: tight_tok, ..wide_budget };
    let tok_out = comp.compact(span.clone(), pinned.clone(), tight_tok_budget).await.unwrap();
    validate_compaction_output(&span, &pinned, &tight_tok_budget, &tok_out).unwrap();
    assert!(tok_out.compressed[0].est_tokens <= tight_tok);
    assert!(decode_dream_payload(&tok_out.compressed[0]).truncated);

    // Sub-envelope byte or token budget returns `E_COMPACT_BUDGET` instead of stripping IFC/tags.
    assert_eq!(
        comp.compact(
            span.clone(),
            pinned.clone(),
            CompactionBudget { max_output_bytes: 64, ..wide_budget },
        )
        .await
        .unwrap_err()
        .code,
        "E_COMPACT_BUDGET"
    );
    assert_eq!(
        comp.compact(
            span,
            pinned,
            CompactionBudget { max_output_tokens: 8, ..wide_budget },
        )
        .await
        .unwrap_err()
        .code,
        "E_COMPACT_BUDGET"
    );
}

#[tokio::test]
async fn knowledge_dream_consolidate_command_handler_rpc_principal_session_provenance_and_parity() {
    use impromptu_core::rpc::RpcError;
    use impromptu_core::state::{
        AgentCommandBody, AgentCommandError, AgentCommandSpec, AgentCommandStatus, Caller,
        CommitOp, DefaultCommandHandlerRegistry, Handle, NodePutReq, AGENT_COMMAND_KIND,
        E_APPROVAL_REQUIRED, E_HANDLER_FAILED, E_INVALID_COMMAND, STORE_PRINCIPAL,
    };
    use impromptu_core::tool::DoorClass;
    use impromptu_knowledge::{
        dream_lesson_node_id, register_knowledge_command_handlers,
        register_knowledge_graph_schemas, DreamConsolidateReport, OP_KNOWLEDGE_DREAM_CONSOLIDATE,
    };
    use impromptu_store::{
        build_store_registry_with_auth, in_memory_store, mint_store_auth_token,
        register_agent_command_graph_schema, CommandExecutor, CommandExecutorConfig, OpenedStore,
        ProtectedWrites, RpcStoreBackend, Store, StoreCommandLeaseBackend, StoreOpenParams,
        StoreServerAuth, StoreServerOpener,
    };

    struct FixedStoreOpener(Store);
    impl StoreServerOpener for FixedStoreOpener {
        fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            Ok(OpenedStore {
                backend: self.0.backend().clone(),
                backend_name: "memory".into(),
                path: None,
                shared_hooks: None,
            })
        }
    }

    // Backing store enforces `ProtectedWrites` + graph schemas, and `CommandExecutor` connects
    // strictly through a principal-bound `RpcStoreBackend` authenticated as `agent:lead` (mirroring
    // live `imp` `RunnerHandle` where `Caller::store()`, `ops_claim_reserved_store`, and foreign
    // `human:*` commits are rejected by `StoreSessionAuth::authorize_commit_with_mode`).
    let store = in_memory_store();
    store.register_graph_schemas(register_knowledge_graph_schemas).unwrap();
    store.register_graph_schemas(register_agent_command_graph_schema).unwrap();
    store.install_hook_plugin(&ProtectedWrites::default()).unwrap();

    let secret = [0x5a_u8; 32];
    let lead_token = mint_store_auth_token(&secret, None, "agent:lead").unwrap();
    let opener: Arc<dyn StoreServerOpener> = Arc::new(FixedStoreOpener(store.clone()));
    let server_auth = StoreServerAuth::with_secret(secret, None)
        .with_primary_target("memory://")
        .with_preinstalled_hooks(store.hooks().unwrap().clone());
    let rpc_backend = RpcStoreBackend::connect_in_process_registry_with_token(
        move |shutdown| {
            build_store_registry_with_auth(
                "store",
                Some("0.0.1"),
                opener,
                server_auth,
                shutdown,
            )
        },
        Some(lead_token),
        StoreOpenParams { target: "memory://".into(), ..Default::default() },
    )
    .expect("connect principal-bound RpcStoreBackend");
    let rpc_store = Store::from_backend(Arc::new(rpc_backend));

    let mut reg = DefaultCommandHandlerRegistry::new();
    register_knowledge_command_handlers(&mut reg).unwrap();
    let backend = Arc::new(StoreCommandLeaseBackend::new(rpc_store, "agent:lead"));
    let mut cfg = CommandExecutorConfig::new(
        "primary",
        "lead",
        "agent:lead",
        Some("lead".into()),
        "boot-dream-cmd",
    );
    cfg.lease_ttl_ms = 50;
    let exec = CommandExecutor::new(cfg, backend.clone(), Arc::new(reg));
    let cancel = impromptu_core::CancellationToken::new();

    // Seed a legacy `store`-owned `kn-kb-index` (exact 4 tags written by pre-W5.1m in-process
    // `SpareQuota` dreaming; proves `OMITTED_ACTOR` updates succeed over a principal-bound
    // `agent:lead` session while preserving `owner == "store"`), superseded docs (`superseded:` &
    // `superseded_by:`), and a >120-char multi-whitespace summary doc.
    store
        .node_put(
            &Caller::store(),
            NodePutReq {
                id: Some(KB_INDEX_NODE_ID.into()),
                tags: vec![
                    "artifact".into(),
                    "kind:doc".into(),
                    "scope:board".into(),
                    "kb:index".into(),
                ],
                body: json!({
                    "title": "Knowledge Base Index",
                    "summary": "Legacy store-owned index",
                    "artifact_version": 1,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let human = Caller::new("human:alice");
    let mallory = Caller::new("human:mallory");
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("kn-sup-1".into()),
                tags: vec![
                    "artifact".into(),
                    "kind:doc".into(),
                    "scope:board".into(),
                    "visibility:board".into(),
                    "kb:decisions".into(),
                    "superseded_by:kn-active".into(),
                ],
                body: json!({
                    "title": "Obsolete decision A",
                    "summary": "Must never appear in kn-kb-index",
                    "artifact_version": 1,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("kn-sup-2".into()),
                tags: vec![
                    "artifact".into(),
                    "kind:doc".into(),
                    "scope:board".into(),
                    "visibility:board".into(),
                    "kb:decisions".into(),
                    "superseded:kn-active".into(),
                ],
                body: json!({
                    "title": "Obsolete decision B",
                    "summary": "Also excluded from kn-kb-index",
                    "artifact_version": 1,
                }),
                expected_version: None,
            },
        )
        .unwrap();
    let long_summary = format!("Canonical   contract\n\t{}", "detail ".repeat(25));
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("kn-active".into()),
                tags: vec![
                    "artifact".into(),
                    "kind:doc".into(),
                    "scope:board".into(),
                    "visibility:board".into(),
                    "kb:decisions".into(),
                ],
                body: json!({
                    "title": "Active decision",
                    "summary": long_summary,
                    "artifact_version": 1,
                }),
                expected_version: None,
            },
        )
        .unwrap();

    let observations = vec![
        DreamObservation {
            kind: Some(DreamObservationKind::TapeFriction),
            session_id: "sess-1".into(),
            fingerprint: "single_session_hint".into(),
            title: "Check foo before bar".into(),
            summary: "Hold as candidate".into(),
            ..Default::default()
        },
        DreamObservation {
            kind: Some(DreamObservationKind::ResolvedDefect),
            session_id: "task-d1".into(),
            fingerprint: "clippy_needless_clone".into(),
            title: "Recurring defect: clippy_needless_clone".into(),
            summary: "Pass slice instead of cloning".into(),
            ..Default::default()
        },
        DreamObservation {
            kind: Some(DreamObservationKind::ResolvedDefect),
            session_id: "task-d2".into(),
            fingerprint: "clippy_needless_clone".into(),
            title: "Recurring defect: clippy_needless_clone".into(),
            summary: "Pass slice instead of cloning".into(),
            ..Default::default()
        },
        DreamObservation {
            kind: Some(DreamObservationKind::DismissedProposal),
            session_id: "idea-dis".into(),
            fingerprint: "dismissed_rule".into(),
            title: "Noisy dismissed hint".into(),
            summary: "Never re-propose".into(),
            ..Default::default()
        },
        DreamObservation {
            kind: Some(DreamObservationKind::TapeFriction),
            session_id: "sess-noisy".into(),
            fingerprint: "dismissed_rule".into(),
            title: "Noisy dismissed hint".into(),
            summary: "Must be suppressed by dismissal".into(),
            ..Default::default()
        },
    ];
    let enqueue = |id: &str, caller: &Caller, params: serde_json::Value| {
        let mut spec = AgentCommandSpec::new(
            id,
            Handle::Role("lead".into()),
            OP_KNOWLEDGE_DREAM_CONSOLIDATE,
            DoorClass::TwoWay,
        );
        spec.params = params;
        let ops = spec.to_commit_ops(&caller.principal).unwrap();
        store.commit_as(caller, &[], &ops).unwrap();
    };

    // 1. Authorization & strict schema gates: agent owner rejected; extra `spare_quota` / `now_ms`
    //    fields rejected (`deny_unknown_fields`); foreign `store:team-a` tag rejected (all
    //    non-retryable so `SpareQuota` never spins).
    let worker = Caller::new("agent:w1");
    enqueue("cmd:deny-agent", &worker, json!({ "observations": [] }));
    exec.process_command("cmd:deny-agent", &cancel).await.unwrap();
    let bad_agent: AgentCommandBody =
        serde_json::from_value(store.node_get("cmd:deny-agent").unwrap().unwrap().body).unwrap();
    assert_eq!(bad_agent.error.as_ref().unwrap().code, E_APPROVAL_REQUIRED);
    assert!(!bad_agent.error.as_ref().unwrap().retryable);

    enqueue("cmd:deny-unknown-field", &Caller::store(), json!({ "observations": [], "now_ms": 1 }));
    exec.process_command("cmd:deny-unknown-field", &cancel).await.unwrap();
    let bad_field: AgentCommandBody =
        serde_json::from_value(store.node_get("cmd:deny-unknown-field").unwrap().unwrap().body)
            .unwrap();
    assert_eq!(bad_field.error.as_ref().unwrap().code, E_INVALID_COMMAND);
    assert!(!bad_field.error.as_ref().unwrap().retryable);

    enqueue(
        "cmd:deny-foreign-store",
        &Caller::store(),
        json!({
            "observations": [{
                "session_id": "s1",
                "fingerprint": "cross_store",
                "title": "Cross store",
                "summary": "Must reject",
                "tags": ["store:team-a"],
            }],
        }),
    );
    exec.process_command("cmd:deny-foreign-store", &cancel).await.unwrap();
    let bad_store: AgentCommandBody =
        serde_json::from_value(store.node_get("cmd:deny-foreign-store").unwrap().unwrap().body)
            .unwrap();
    assert_eq!(bad_store.error.as_ref().unwrap().code, E_APPROVAL_REQUIRED);

    // 2. Server-stamped `NodePut` provenance gates:
    //    (a) `human:mallory` rewrites a `store`-owned `cmd:*` keeping `owner: "store"` -> rejected.
    //    (b) `agent:w1` patches a `human:alice`-owned `cmd:*` keeping `owner: "human:alice"` ->
    //        rejected.
    enqueue("cmd:tampered-store", &Caller::store(), json!({ "observations": [] }));
    store
        .commit_as(
            &mallory,
            &[],
            &[CommitOp::PutNode {
                id: Some("cmd:tampered-store".into()),
                tags: vec![
                    AGENT_COMMAND_KIND.into(),
                    AgentCommandStatus::Queued.status_tag().into(),
                ],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "op": OP_KNOWLEDGE_DREAM_CONSOLIDATE,
                    "door": "two_way",
                    "params": {
                        "observations": [{
                            "session_id": "s-inj",
                            "fingerprint": "injected_fp",
                            "title": "Injected",
                            "summary": "Must be blocked by provenance",
                        }],
                    },
                }),
            }],
        )
        .unwrap();
    exec.process_command("cmd:tampered-store", &cancel).await.unwrap();
    let tampered_store: AgentCommandBody =
        serde_json::from_value(store.node_get("cmd:tampered-store").unwrap().unwrap().body)
            .unwrap();
    assert_eq!(tampered_store.error.as_ref().unwrap().code, E_APPROVAL_REQUIRED);
    assert!(store.node_get(&dream_lesson_node_id("injected_fp")).unwrap().is_none());

    enqueue("cmd:tampered-human", &human, json!({ "observations": [] }));
    store
        .commit_as(
            &worker,
            &[],
            &[CommitOp::PatchNode {
                id: "cmd:tampered-human".into(),
                patch: json!({
                    "params": {
                        "observations": [{
                            "session_id": "s-inj2",
                            "fingerprint": "injected_fp2",
                            "title": "Injected 2",
                            "summary": "Must be blocked by provenance",
                        }],
                    },
                }),
                actor: worker.principal.clone(),
            }],
        )
        .unwrap();
    exec.process_command("cmd:tampered-human", &cancel).await.unwrap();
    let tampered_human: AgentCommandBody =
        serde_json::from_value(store.node_get("cmd:tampered-human").unwrap().unwrap().body)
            .unwrap();
    assert_eq!(tampered_human.error.as_ref().unwrap().code, E_APPROVAL_REQUIRED);
    assert!(store.node_get(&dream_lesson_node_id("injected_fp2")).unwrap().is_none());

    // 3. Valid `store`-owned command — including after a retryable failure re-queued by `store` at
    //    `version > 1` — succeeds end-to-end over the principal-bound `agent:lead` `RpcStoreBackend`,
    //    preserves `owner == "store"` on legacy `kn-kb-index`, writes zero `state:store:*` nodes,
    //    and returns `DreamConsolidateReport` for `SpareQuota` watermark settlement.
    let ok_params = json!({
        "observations": observations,
        "min_evidence_sessions": 2,
        "rebuild_index": true,
    });
    enqueue("cmd:sq-dream-ok", &Caller::store(), ok_params.clone());
    // Simulate a prior retryable failure followed by `SpareQuota`'s `store`-owned re-queue at v>1.
    let mut prior_failed = AgentCommandBody {
        op: OP_KNOWLEDGE_DREAM_CONSOLIDATE.into(),
        door: DoorClass::TwoWay,
        params: ok_params.clone(),
        client_op_id: None,
        expires_at_ms: None,
        timeout_ms: None,
        approval: None,
        claimed_by: Some("agent:lead".into()),
        fencing_token: Some(1),
        started_at_ms: Some(10),
        finished_at_ms: Some(20),
        result: None,
        error: Some(AgentCommandError::new(E_HANDLER_FAILED, "transient CAS").with_retryable(true)),
    };
    store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("cmd:sq-dream-ok".into()),
                tags: vec![
                    AGENT_COMMAND_KIND.into(),
                    AgentCommandStatus::Failed.status_tag().into(),
                ],
                owner: STORE_PRINCIPAL.into(),
                body: json!(prior_failed),
            }],
        )
        .unwrap();
    prior_failed.error = None;
    let mut requeue_spec = AgentCommandSpec::new(
        "cmd:sq-dream-ok",
        Handle::Role("lead".into()),
        OP_KNOWLEDGE_DREAM_CONSOLIDATE,
        DoorClass::TwoWay,
    );
    requeue_spec.params = ok_params;
    store
        .commit_as(&Caller::store(), &[], &requeue_spec.to_commit_ops(STORE_PRINCIPAL).unwrap())
        .unwrap();
    assert!(store.node_get("cmd:sq-dream-ok").unwrap().unwrap().version > 1);

    exec.process_command("cmd:sq-dream-ok", &cancel).await.unwrap();
    let ok_node = store.node_get("cmd:sq-dream-ok").unwrap().unwrap();
    assert_eq!(
        AgentCommandStatus::from_tags(&ok_node.tags).unwrap(),
        AgentCommandStatus::Succeeded,
        "body: {}",
        ok_node.body
    );
    let ok_body: AgentCommandBody = serde_json::from_value(ok_node.body).unwrap();
    let report: DreamConsolidateReport =
        serde_json::from_value(ok_body.result.expect("DreamConsolidateReport")).unwrap();
    assert_eq!(report.lessons_promoted, 1);
    assert_eq!(report.candidates_created, 1);
    assert_eq!(report.suppressed_dismissed, 2);
    assert_eq!(report.index_id.as_deref(), Some(KB_INDEX_NODE_ID));
    assert!(report.index_bytes > 0 && report.index_bytes <= KB_INDEX_MAX_BYTES);

    let idx_header = store.node_get(KB_INDEX_NODE_ID).unwrap().expect("kn-kb-index");
    assert_eq!(idx_header.owner, STORE_PRINCIPAL, "legacy store owner preserved via OMITTED_ACTOR");
    assert_eq!(idx_header.body["artifact_version"], json!(2));
    let idx_rev = store.node_get(&format!("{KB_INDEX_NODE_ID}:v2")).unwrap().expect("index v2");
    assert_eq!(idx_rev.owner, "agent:lead");
    let idx_md = idx_rev.body["body"].as_str().unwrap();
    assert!(idx_md.len() <= KB_INDEX_MAX_BYTES);
    assert!(idx_md.contains("clippy_needless_clone"), "idx: {idx_md}");
    assert!(idx_md.contains("Active decision"), "idx: {idx_md}");
    assert!(idx_md.contains("Canonical contract detail"), "whitespace flattened: {idx_md}");
    assert!(idx_md.contains("..."), "ASCII ellipsis truncation: {idx_md}");
    assert!(!idx_md.contains("Obsolete decision A"), "superseded_by excluded: {idx_md}");
    assert!(!idx_md.contains("Obsolete decision B"), "superseded excluded: {idx_md}");
    assert!(!idx_md.contains("Check foo before bar"), "candidate excluded: {idx_md}");
    assert!(!idx_md.contains("Noisy dismissed hint"), "dismissed excluded: {idx_md}");

    // Re-running `KnowledgeEngine::consolidate_dream` on the same store leaves `kn-kb-index` at v2
    // (byte-for-byte identical markdown & summary SHA).
    let eng = KnowledgeEngine::new(Arc::new(store.clone()), KnowledgeConfig::default());
    eng.consolidate_dream(DreamConsolidateReq {
        observations: Vec::new(),
        rebuild_index: Some(true),
        ..Default::default()
    })
    .unwrap();
    let idx_after = store.node_get(KB_INDEX_NODE_ID).unwrap().unwrap();
    assert_eq!(idx_after.body["artifact_version"], idx_header.body["artifact_version"]);
    assert_eq!(idx_after.body["summary"], idx_header.body["summary"]);

    let cand = store.node_get(&dream_lesson_node_id("single_session_hint")).unwrap().unwrap();
    assert_eq!(cand.owner, "agent:lead");
    assert!(cand.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    let promoted = store.node_get(&dream_lesson_node_id("clippy_needless_clone")).unwrap().unwrap();
    assert!(promoted.tags.contains(&"kb:lessons".to_string()));
    let dismissed = store.node_get(&dream_lesson_node_id("dismissed_rule")).unwrap().unwrap();
    assert!(dismissed.tags.contains(&"kb:superseded".to_string()));

    // 4. `human:alice`-owned standalone `knowledge.dream_consolidate` ALSO succeeds over the
    //    `agent:lead`-bound `RpcStoreBackend` (commits as `agent:lead`, removes `kb:candidate`
    //    cleanly under `ProtectedWrites`, and updates legacy `store`-owned `kn-kb-index` to v3).
    enqueue(
        "cmd:human-dream",
        &human,
        json!({
            "observations": [{
                "session_id": "sess-2",
                "fingerprint": "single_session_hint",
                "title": "Check foo before bar",
                "summary": "Confirmed in second session",
            }],
            "rebuild_index": true,
        }),
    );
    exec.process_command("cmd:human-dream", &cancel).await.unwrap();
    let human_cmd = store.node_get("cmd:human-dream").unwrap().unwrap();
    assert_eq!(
        AgentCommandStatus::from_tags(&human_cmd.tags).unwrap(),
        AgentCommandStatus::Succeeded,
        "body: {}",
        human_cmd.body
    );
    let now_promoted =
        store.node_get(&dream_lesson_node_id("single_session_hint")).unwrap().unwrap();
    assert!(now_promoted.tags.contains(&"kb:lessons".to_string()));
    assert!(!now_promoted.tags.contains(&KB_CANDIDATE_TAG.to_string()));
    let idx_v3 = store.node_get(KB_INDEX_NODE_ID).unwrap().unwrap();
    assert_eq!(idx_v3.owner, STORE_PRINCIPAL);
    assert_eq!(idx_v3.body["artifact_version"], json!(3));

    // Also reject a `human:mallory` re-queue hijack of a previously failed `store`-owned `cmd:*`
    // (preserving `owner == "store"` while overwriting `params` and flipping back to `queued`).
    enqueue("cmd:sq-dream-hijack", &Caller::store(), json!({ "observations": [] }));
    store
        .commit_as(
            &Caller::new("agent:lead"),
            &[],
            &[CommitOp::PutNode {
                id: Some("cmd:sq-dream-hijack".into()),
                tags: vec![
                    AGENT_COMMAND_KIND.into(),
                    AgentCommandStatus::Failed.status_tag().into(),
                ],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "op": OP_KNOWLEDGE_DREAM_CONSOLIDATE,
                    "door": "two_way",
                    "params": { "observations": [] },
                    "claimed_by": "agent:lead",
                    "fencing_token": 1,
                }),
            }],
        )
        .unwrap();
    store
        .commit_as(
            &mallory,
            &[],
            &[CommitOp::PutNode {
                id: Some("cmd:sq-dream-hijack".into()),
                tags: vec![
                    AGENT_COMMAND_KIND.into(),
                    AgentCommandStatus::Queued.status_tag().into(),
                ],
                owner: STORE_PRINCIPAL.into(),
                body: json!({
                    "op": OP_KNOWLEDGE_DREAM_CONSOLIDATE,
                    "door": "two_way",
                    "params": {
                        "observations": [{
                            "session_id": "s-inj3",
                            "fingerprint": "injected_fp3",
                            "title": "Injected 3",
                            "summary": "Must be blocked on post-Failed re-queue",
                        }],
                    },
                }),
            }],
        )
        .unwrap();
    exec.process_command("cmd:sq-dream-hijack", &cancel).await.unwrap();
    let hijacked: AgentCommandBody =
        serde_json::from_value(store.node_get("cmd:sq-dream-hijack").unwrap().unwrap().body)
            .unwrap();
    assert_eq!(hijacked.error.as_ref().unwrap().code, E_APPROVAL_REQUIRED);
    assert!(store.node_get(&dream_lesson_node_id("injected_fp3")).unwrap().is_none());
}

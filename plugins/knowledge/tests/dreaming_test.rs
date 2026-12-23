//! Behavioral & OOP RPC tests for offline Dreaming memory consolidation, `>= 2`-session
//! generalization gate, owner-approval override, and `<= 2 KiB` `kb:index` prompt diet.

use impromptu_core::plugin::{
    HelloParams, HostContext, ShutdownParams, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
};
use impromptu_core::rpc::{RpcPeer, RpcRegistry};
use impromptu_knowledge::{
    dream_lesson_node_id, find_knowledge_bin, plan_dream_consolidation, CreateKnowledgeReq,
    DreamConsolidateReport, DreamConsolidateReq, DreamObservation, DreamObservationKind,
    HydrationProfile, KnowledgeConfig, KnowledgeEngine, KnowledgeReadResult, ReadKnowledgeReq,
    SearchKnowledgeReq, UpdateKnowledgeReq, KB_CANDIDATE_TAG, KB_FENCE_CLOSE, KB_FENCE_OPEN,
    KB_INDEX_MAX_BYTES, KB_INDEX_NODE_ID, METHOD_KNOWLEDGE_DREAM_CONSOLIDATE,
    METHOD_KNOWLEDGE_READ, RPC_VERSION,
};
use impromptu_store::{
    in_memory_store, run_unix_store_server, Caller, MemoryStoreServerOpener, NodeQuery,
    STORE_PRINCIPAL, STORE_SOCKET_ENV,
};
use impromptu_turn::TurnState as State;
use serde_json::{json, Value};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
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

#[test]
fn generalization_gate_holds_single_session_as_candidate_and_promotes_on_two_or_owner() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(
        Arc::clone(&store),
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

    // 2. Owner approval override (`provenance:owner-approved:<ref>`) promotes immediately!
    let owner_ok = eng
        .create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: "Owner-approved lesson".into(),
            summary: Some("Use rabbit for heavy builds".into()),
            body: Some(json!("OWNER_APPROVED_LESSON_BODY")),
            tags: vec!["kb:lessons".into(), "provenance:owner-approved:post-99661".into()],
            ..Default::default()
        })
        .unwrap();
    assert!(owner_ok.header.tags.contains(&"kb:lessons".to_string()));
    assert!(!owner_ok.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));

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

    // 3. Updating `one_ev` with a 2nd independent session promotes `kb:candidate` -> `kb:lessons`.
    let promoted = eng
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
    assert!(promoted.header.tags.contains(&"kb:lessons".to_string()));
    assert!(!promoted.header.tags.contains(&KB_CANDIDATE_TAG.to_string()));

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
        Arc::clone(&store),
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
        eng.create(CreateKnowledgeReq {
            kind: Some("doc".into()),
            title: format!("KB {i:02}"),
            summary: Some(format!("Summary {i:02}")),
            body: Some(json!(large_body)),
            tags: vec![
                tag.into(),
                "evidence:seed_s1".into(),
                "evidence:seed_s2".into(),
            ],
            ..Default::default()
        })
        .unwrap();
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
    let dir = TempDir::new().unwrap();
    let sock_path = dir.path().join("store.sock");
    let sock_srv = sock_path.clone();
    let store_task = tokio::spawn(async move {
        let _ = run_unix_store_server(
            "store-test",
            Some("0.1.0"),
            Arc::new(MemoryStoreServerOpener),
            &sock_srv,
        )
        .await;
    });
    for _ in 0..50 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(sock_path.exists(), "store unix socket failed to appear");

    let bin = find_knowledge_bin().expect("impromptu-knowledge binary");
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let peer = RpcPeer::spawn(stdout, stdin, RpcRegistry::new());

    let _hello: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            serde_json::to_value(HelloParams {
                rpc_version: RPC_VERSION,
                agent_id: "lead".into(),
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
    store_task.abort();
}

#[test]
fn r1_p1_untrusted_obs_tags_cannot_bypass_generalization_gate_and_invalid_tags_sanitized() {
    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());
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
fn r1_p1_dismissal_before_creation_persists_tombstone_and_kb_superseded_blocks_repromotion() {
    use impromptu_knowledge::dream::dream_dismissed_tag;

    let store = Arc::new(in_memory_store());
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());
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
    let eng = KnowledgeEngine::new(Arc::clone(&store), KnowledgeConfig::default());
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

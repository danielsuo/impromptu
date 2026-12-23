//! Deterministic property-based tests (`proptest`) covering settled `impromptu_knowledge`
//! invariants: `MAX_REVISIONS` sliding-window retention, CAS `expected_version`, Unicode
//! char-offset pagination, superseded/retired exclusion, `visibility:owner_only` isolation, and
//! KV-cache-safe Turn-1 startup memory freezing.

use impromptu_knowledge::{
    CreateKnowledgeReq, KnowledgeConfig, KnowledgeEngine, ProvenanceMode, ReadKnowledgeReq,
    UpdateKnowledgeReq, MAX_REVISIONS, VISIBILITY_OWNER_ONLY_TAG,
};
use impromptu_store::{in_memory_store, Caller};
use impromptu_turn::TurnState;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::json;
use std::cell::Cell;
use std::sync::Arc;

const SEED_REV: u64 = 0x4E00_0001_2026_1222;
const SEED_PAGE: u64 = 0x4E00_0002_2026_1222;
const SEED_MEM: u64 = 0x4E00_0003_2026_1222;

fn run_seeded<S, F>(name: &str, default_seed: u64, cases: u32, strategy: S, test: F)
where
    S: Strategy,
    F: Fn(S::Value) -> Result<(), TestCaseError>,
{
    let seed = std::env::var("PROPTEST_RNG_SEED")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(default_seed);
    let config = Config {
        cases,
        max_shrink_iters: 256,
        failure_persistence: None,
        rng_algorithm: RngAlgorithm::ChaCha,
        rng_seed: RngSeed::Fixed(seed),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    if let Err(err) = runner.run(&strategy, test) {
        panic!("{name} failed (replay with PROPTEST_RNG_SEED={seed}): {err}");
    }
}

#[derive(Debug, Clone)]
struct RevStep {
    cas: Option<i8>,
    use_aux_ref: bool,
    new_body: Option<String>,
}

fn arb_rev_step() -> impl Strategy<Value = RevStep> {
    (
        prop_oneof![
            3 => Just(None),
            4 => Just(Some(0i8)),
            1 => Just(Some(-1i8)),
            1 => Just(Some(1i8)),
        ],
        any::<bool>(),
        prop::option::of("[a-z0-9 ]{0,16}"),
    )
        .prop_map(|(cas, use_aux_ref, new_body)| RevStep { cas, use_aux_ref, new_body })
}

#[test]
fn knowledge_prop_revision_window_and_cas_invariants() {
    let saw_evicted = Cell::new(0usize);
    let saw_cas_conflict = Cell::new(0usize);

    run_seeded(
        "knowledge_prop_revision_window_and_cas_invariants",
        SEED_REV,
        48,
        prop::collection::vec(arb_rev_step(), 1..=32),
        |steps| {
            let store = Arc::new(in_memory_store());
            let eng = KnowledgeEngine::new(store, KnowledgeConfig::default());
            let created = eng
                .create(CreateKnowledgeReq {
                    kind: Some("doc".into()),
                    title: "Versioned spec".into(),
                    body: Some(json!("body-v1")),
                    ..Default::default()
                })
                .unwrap();
            let id = created.header.id;
            let aux = created.header.aux_ref;
            let mut history = vec!["body-v1".to_string()];

            for (i, step) in steps.into_iter().enumerate() {
                let cur_ver = history.len() as u64;
                let exp = step.cas.map(|d| (cur_ver as i64 + i64::from(d)).max(0) as u64);
                let target_id = if step.use_aux_ref { aux.clone() } else { id.clone() };
                let res = eng.update(UpdateKnowledgeReq {
                    id: target_id,
                    expected_version: exp,
                    body: step.new_body.as_ref().map(|s| json!(format!("{s}#{i}"))),
                    summary: Some(format!("sum-{i}")),
                    ..Default::default()
                });
                if exp.is_some_and(|e| e != cur_ver) {
                    let err = res.expect_err("stale CAS update must fail");
                    prop_assert!(
                        err.contains("version conflict"),
                        "step {}: unexpected error {}",
                        i,
                        err
                    );
                    saw_cas_conflict.set(saw_cas_conflict.get() + 1);
                    let latest =
                        eng.read(ReadKnowledgeReq { id: id.clone(), ..Default::default() }).unwrap();
                    prop_assert_eq!(latest.header.version, cur_ver);
                    prop_assert_eq!(&latest.body, history.last().unwrap());
                } else {
                    let rec = res.unwrap();
                    let next_body = step
                        .new_body
                        .map(|s| format!("{s}#{i}"))
                        .unwrap_or_else(|| history.last().unwrap().clone());
                    history.push(next_body);
                    let new_ver = history.len() as u64;
                    let oldest = new_ver.saturating_sub(MAX_REVISIONS as u64 - 1).max(1);
                    let want_vers: Vec<u64> = (oldest..=new_ver).collect();
                    let got_vers: Vec<u64> = rec.header.revisions.iter().map(|r| r.version).collect();
                    prop_assert_eq!(rec.header.version, new_ver);
                    prop_assert!(got_vers.len() <= MAX_REVISIONS);
                    prop_assert_eq!(got_vers, want_vers);
                }
            }

            let cur_ver = history.len() as u64;
            let oldest = cur_ver.saturating_sub(MAX_REVISIONS as u64 - 1).max(1);
            let r0 = eng.read(ReadKnowledgeReq {
                id: id.clone(),
                version: Some(0),
                ..Default::default()
            });
            prop_assert!(r0.is_err());
            let r_future = eng.read(ReadKnowledgeReq {
                id: id.clone(),
                version: Some(cur_ver + 1),
                ..Default::default()
            });
            prop_assert!(r_future.is_err());
            for v in 1..oldest {
                let err = eng
                    .read(ReadKnowledgeReq { id: id.clone(), version: Some(v), ..Default::default() })
                    .expect_err("evicted revision must not be readable");
                prop_assert!(err.contains("no longer retained"), "v={}: {}", v, err);
                saw_evicted.set(saw_evicted.get() + 1);
            }
            for v in oldest..=cur_ver {
                let ref_id = if v % 2 == 0 { aux.clone() } else { id.clone() };
                let got = eng
                    .read(ReadKnowledgeReq { id: ref_id, version: Some(v), ..Default::default() })
                    .unwrap();
                prop_assert_eq!(got.requested_version, v);
                prop_assert_eq!(&got.body, &history[(v - 1) as usize]);
            }
            Ok(())
        },
    );

    assert!(saw_evicted.get() > 10, "saw_evicted={}", saw_evicted.get());
    assert!(saw_cas_conflict.get() > 15, "saw_cas_conflict={}", saw_cas_conflict.get());
}

fn arb_unicode_body() -> impl Strategy<Value = String> {
    let ch = prop_oneof![
        Just('a'),
        Just(' '),
        Just('\n'),
        Just('α'),
        Just('é'),
        Just('日'),
        Just('本'),
        Just('😀'),
        Just('🚀'),
    ];
    prop::collection::vec(ch, 0..=48).prop_map(|v| v.into_iter().collect())
}

#[test]
fn knowledge_prop_unicode_char_pagination_round_trip() {
    run_seeded(
        "knowledge_prop_unicode_char_pagination_round_trip",
        SEED_PAGE,
        128,
        (
            arb_unicode_body(),
            prop::collection::vec(0usize..=12, 1..=8),
            0usize..=16,
        ),
        |(body, page_sizes, extra_offset)| {
            let store = Arc::new(in_memory_store());
            let eng = KnowledgeEngine::new(store, KnowledgeConfig::default());
            let created = eng
                .create(CreateKnowledgeReq {
                    kind: Some("note".into()),
                    title: "UTF-8 page".into(),
                    body: Some(json!(body)),
                    ..Default::default()
                })
                .unwrap();
            let id = created.header.id;
            let total = body.chars().count();

            let mut offset = 0usize;
            let mut rebuilt = String::new();
            let mut step = 0usize;
            loop {
                let req_max = page_sizes[step % page_sizes.len()];
                let page = eng
                    .read(ReadKnowledgeReq {
                        id: id.clone(),
                        offset_chars: Some(offset),
                        max_chars: Some(req_max),
                        ..Default::default()
                    })
                    .unwrap();
                prop_assert_eq!(page.total_chars, total);
                prop_assert_eq!(page.max_chars, req_max.max(1));
                prop_assert!(page.body.chars().count() <= page.max_chars);
                prop_assert_eq!(page.has_more, page.next_offset_chars.is_some());
                rebuilt.push_str(&page.body);
                step += 1;
                prop_assert!(step <= total + 2, "pagination failed to terminate");
                match page.next_offset_chars {
                    Some(next) => {
                        prop_assert!(next > offset && next < total);
                        offset = next;
                    }
                    None => break,
                }
            }
            prop_assert_eq!(&rebuilt, &body);

            let past = eng
                .read(ReadKnowledgeReq {
                    id,
                    offset_chars: Some(total + extra_offset),
                    max_chars: Some(4),
                    ..Default::default()
                })
                .unwrap();
            prop_assert!(past.body.is_empty());
            prop_assert!(!past.has_more);
            prop_assert_eq!(past.next_offset_chars, None);
            Ok(())
        },
    );
}

#[derive(Debug, Clone)]
enum RetireMarker {
    Active,
    TitlePrefix,
    Tag(&'static str),
}

#[derive(Debug, Clone)]
struct DocSpec {
    is_decision: bool,
    retire: RetireMarker,
    owner_only: bool,
}

fn arb_doc_spec() -> impl Strategy<Value = DocSpec> {
    let retire = prop_oneof![
        4 => Just(RetireMarker::Active),
        1 => Just(RetireMarker::TitlePrefix),
        1 => Just(RetireMarker::Tag("superseded")),
        1 => Just(RetireMarker::Tag("retired")),
        1 => Just(RetireMarker::Tag("kb:superseded")),
        1 => Just(RetireMarker::Tag("status:retired")),
        1 => Just(RetireMarker::Tag("superseded_by:kn-999999")),
    ];
    (any::<bool>(), retire, any::<bool>())
        .prop_map(|(is_decision, retire, owner_only)| DocSpec { is_decision, retire, owner_only })
}

fn create_spec_doc(eng: &KnowledgeEngine, token: &str, spec: &DocSpec) -> String {
    let mut tags = if spec.is_decision { vec!["arch".to_string()] } else { vec!["kb:map".to_string()] };
    let title = match spec.retire {
        RetireMarker::Active => format!("Item {token}"),
        RetireMarker::TitlePrefix => format!("[SUPERSEDED] Item {token}"),
        RetireMarker::Tag(t) => {
            tags.push(t.to_string());
            format!("Item {token}")
        }
    };
    if spec.owner_only {
        tags.push(VISIBILITY_OWNER_ONLY_TAG.to_string());
    }
    eng.create(CreateKnowledgeReq {
        kind: Some(if spec.is_decision { "decision" } else { "doc" }.into()),
        scope: Some(if spec.is_decision { "shared" } else { "board" }.into()),
        title,
        summary: Some(format!("summary {token}")),
        body: Some(json!(format!("body {token}"))),
        tags,
        ..Default::default()
    })
    .unwrap()
    .header
    .id
}

#[test]
fn knowledge_prop_hydration_freeze_superseded_and_owner_isolation() {
    let saw_active_hydrated = Cell::new(0usize);
    let saw_delta = Cell::new(0usize);

    run_seeded(
        "knowledge_prop_hydration_freeze_superseded_and_owner_isolation",
        SEED_MEM,
        64,
        (
            prop::collection::vec(arb_doc_spec(), 1..=8),
            prop::collection::vec(arb_doc_spec(), 0..=4),
        ),
        |(initial, later)| {
            let store = Arc::new(in_memory_store());
            let base_cfg = KnowledgeConfig {
                role: Some("lead".into()),
                provenance_mode: Some(ProvenanceMode::SingleUser),
                owners: vec!["human:owner".into()],
                inject_shared_decisions: true,
                ..Default::default()
            };
            let owner_eng = KnowledgeEngine::with_caller(
                Arc::clone(&store),
                base_cfg.clone(),
                Caller::new("human:owner"),
            );
            let lead_eng =
                KnowledgeEngine::with_caller(store, base_cfg, Caller::new("agent:lead"));

            let mut forbidden_tokens = Vec::new();
            let mut active_tokens = Vec::new();
            for (i, spec) in initial.iter().enumerate() {
                let tok = format!("INITTOK_{i}_XYZ");
                let doc_id = create_spec_doc(&owner_eng, &tok, spec);
                if spec.owner_only {
                    let denied =
                        lead_eng.read(ReadKnowledgeReq { id: doc_id, ..Default::default() });
                    prop_assert!(denied.is_err());
                }
                if spec.owner_only || !matches!(spec.retire, RetireMarker::Active) {
                    forbidden_tokens.push(tok);
                } else {
                    active_tokens.push(tok);
                }
            }

            let mut st = TurnState { system_prompt: "BASE".into(), ..Default::default() };
            let p1 = lead_eng.turn_start_memory_patch(&st).unwrap();
            let sys1 = p1.append_system.clone().unwrap_or_default();
            for bad in &forbidden_tokens {
                prop_assert!(!sys1.contains(bad), "Turn 1 leaked forbidden token {}", bad);
            }
            if active_tokens.iter().any(|t| sys1.contains(t)) {
                saw_active_hydrated.set(saw_active_hydrated.get() + 1);
            }
            st.apply_patch(p1);
            let frozen_prompt = st.system_prompt.clone();

            for (i, spec) in later.iter().enumerate() {
                let tok = format!("LATERTOK_{i}_XYZ");
                create_spec_doc(&owner_eng, &tok, spec);
                if spec.owner_only || !matches!(spec.retire, RetireMarker::Active) {
                    forbidden_tokens.push(tok);
                }
            }

            // Turn 2 with system_prompt already frozen: never mutates system_prompt.
            let p2_kept = lead_eng.turn_start_memory_patch(&st).unwrap();
            prop_assert!(p2_kept.append_system.is_none() && p2_kept.prepend_system.is_none());

            // Turn 2 with system_prompt reset to base: replays exact Turn-1 frozen bytes.
            let mut st_reset = st.clone();
            st_reset.system_prompt = "BASE".into();
            let p2_reset = lead_eng.turn_start_memory_patch(&st_reset).unwrap();
            for msg in &p2_reset.append_messages {
                saw_delta.set(saw_delta.get() + 1);
                for bad in &forbidden_tokens {
                    prop_assert!(
                        !msg.content.contains(bad),
                        "Turn 2 delta leaked forbidden token {}",
                        bad
                    );
                }
            }
            st_reset.apply_patch(p2_reset);
            prop_assert_eq!(&st_reset.system_prompt, &frozen_prompt);

            // Turn 3 with no new docs: no duplicate decision delta emitted.
            let p3 = lead_eng.turn_start_memory_patch(&st_reset).unwrap();
            prop_assert!(p3.append_messages.is_empty());
            prop_assert!(p3.append_system.is_none());

            // compaction.done: zero-freed is a no-op; non-zero never alters system_prompt or leaks.
            let c0 = lead_eng.compaction_done_patch(&json!({"freed_tokens": 0})).unwrap();
            prop_assert!(c0.append_system.is_none() && c0.append_messages.is_empty());
            let c1 = lead_eng.compaction_done_patch(&json!({"freed_tokens": 256})).unwrap();
            prop_assert!(c1.append_system.is_none() && c1.prepend_system.is_none());
            for msg in &c1.append_messages {
                for bad in &forbidden_tokens {
                    prop_assert!(
                        !msg.content.contains(bad),
                        "compaction.done leaked forbidden token {}",
                        bad
                    );
                }
            }
            Ok(())
        },
    );

    assert!(saw_active_hydrated.get() > 10, "active={}", saw_active_hydrated.get());
    assert!(saw_delta.get() > 5, "delta={}", saw_delta.get());
}

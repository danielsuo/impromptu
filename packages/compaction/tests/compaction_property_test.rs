//! Deterministic property-based tests (`proptest`) covering `impromptu_compaction` cut alignment,
//! tool-call/result pairing, `CachePreserving` exact prefix preservation across all strategies,
//! and `handle_step_start` / `handle_step_done` hysteresis, cooldown, and system-prompt invariants.

use impromptu_compaction::strategies::ensure_leading_user_turn;
use impromptu_compaction::{
    align_cut_backward, compact_slice_with_strategy, compact_slice_with_strategy_and_pinned,
    handle_step_done, handle_step_start, tool_pairing_is_valid, CompactionConfig,
    CompactionStrategy, COMPACTION_STATE_KEY,
};
use impromptu_compaction::TurnState;
use impromptu_core::agent::{Message, ToolCall, ToolResult};
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, RngSeed, TestRunner};
use serde_json::{json, Value};
use std::cell::Cell;
use std::sync::Arc;

const SEED_CUT: u64 = 0xC040_0001_2026_1222;
const SEED_STRAT: u64 = 0xC040_0002_2026_1222;
const SEED_HYST: u64 = 0xC040_0003_2026_1222;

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
enum TurnChunk {
    User(usize),
    Model(usize),
    ToolPair { count: usize, out_len: usize, is_err: bool },
}

fn arb_chunk() -> impl Strategy<Value = TurnChunk> {
    prop_oneof![
        3 => prop_oneof![Just(24usize), Just(200), Just(1200)].prop_map(TurnChunk::User),
        2 => prop_oneof![Just(24usize), Just(200), Just(800)].prop_map(TurnChunk::Model),
        4 => (
            1usize..=2,
            prop_oneof![Just(32usize), Just(400), Just(2600)],
            any::<bool>(),
        )
            .prop_map(|(count, out_len, is_err)| TurnChunk::ToolPair { count, out_len, is_err }),
    ]
}

fn append_chunk(msgs: &mut Vec<Message>, idx: usize, chunk: &TurnChunk) {
    match *chunk {
        TurnChunk::User(len) => {
            msgs.push(Message::user(format!("u{idx}:{}", "a".repeat(len))));
        }
        TurnChunk::Model(len) => {
            msgs.push(Message {
                role: "model".into(),
                content: format!("m{idx}:{}", "b".repeat(len)),
                ..Default::default()
            });
        }
        TurnChunk::ToolPair { count, out_len, is_err } => {
            let mut calls = Vec::with_capacity(count);
            let mut results = Vec::with_capacity(count);
            for k in 0..count {
                let id = format!("c-{idx}-{k}");
                calls.push(ToolCall {
                    id: id.clone(),
                    name: "read_file".into(),
                    args: json!({"file_path": format!("src/f{idx}_{k}.rs")}),
                    signature: None,
                });
                let payload = "x".repeat(out_len);
                results.push(ToolResult {
                    id,
                    name: "read_file".into(),
                    output: if is_err { Err(payload) } else { Ok(payload) },
                    parts: Vec::new(),
                });
            }
            msgs.push(Message { role: "model".into(), calls, ..Default::default() });
            msgs.push(Message { results, ..Message::user("") });
        }
    }
}

fn build_messages(chunks: &[TurnChunk]) -> Vec<Message> {
    let mut out = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        append_chunk(&mut out, i, c);
    }
    out
}

fn arb_strategy() -> impl Strategy<Value = CompactionStrategy> {
    (0usize..CompactionStrategy::ALL.len()).prop_map(|i| CompactionStrategy::ALL[i])
}

#[test]
fn compaction_prop_align_cut_backward_and_leading_user_invariants() {
    run_seeded(
        "compaction_prop_align_cut_backward_and_leading_user_invariants",
        SEED_CUT,
        256,
        (
            0usize..=2,
            prop::collection::vec(arb_chunk(), 0..=14),
            0usize..=32,
            0usize..=32,
        ),
        |(sys_n, chunks, cut_a, cut_b)| {
            let msgs = build_messages(&chunks);
            prop_assert!(tool_pairing_is_valid(&msgs));

            let (lo, hi) = (cut_a.min(cut_b), cut_a.max(cut_b));
            let c_lo = align_cut_backward(&msgs, lo);
            let c_hi = align_cut_backward(&msgs, hi);
            prop_assert!(c_lo <= lo.min(msgs.len()));
            prop_assert!(c_hi <= hi.min(msgs.len()));
            prop_assert!(c_lo <= c_hi, "align_cut_backward not monotonic");
            prop_assert_eq!(align_cut_backward(&msgs, c_lo), c_lo);
            prop_assert!(tool_pairing_is_valid(&msgs[..c_lo]));
            prop_assert!(tool_pairing_is_valid(&msgs[c_lo..]));

            for k in (c_lo + 1)..=lo.min(msgs.len()) {
                let safe = k == msgs.len()
                    || (msgs[k].results.is_empty() && msgs[k - 1].calls.is_empty());
                prop_assert!(!safe, "align_cut_backward missed larger safe cut {}", k);
            }

            let mut with_sys: Vec<Message> = (0..sys_n)
                .map(|i| Message {
                    role: "system".into(),
                    content: format!("sys-{i}"),
                    ..Default::default()
                })
                .collect();
            with_sys.extend(msgs);
            ensure_leading_user_turn(&mut with_sys);
            if let Some(first_ns) = with_sys.iter().find(|m| m.role != "system") {
                prop_assert_ne!(first_ns.role.as_str(), "model");
            }
            prop_assert!(tool_pairing_is_valid(&with_sys[sys_n..]));
            let once = with_sys.clone();
            ensure_leading_user_turn(&mut with_sys);
            prop_assert_eq!(with_sys, once);
            Ok(())
        },
    );
}

#[test]
fn compaction_prop_strategies_preserve_pairing_and_pinned_prefix() {
    let saw_freed = Cell::new(0usize);
    let saw_prefix_preserved = Cell::new(0usize);

    run_seeded(
        "compaction_prop_strategies_preserve_pairing_and_pinned_prefix",
        SEED_STRAT,
        160,
        (
            arb_strategy(),
            any::<bool>(),
            0usize..=1600,
            128u32..=4000,
            0u32..=4000,
            0usize..=10,
            prop::collection::vec(arb_chunk(), 1..=14),
        ),
        |(strategy, emerg, sys_len, thresh, extra_tok, pinned_prefix, chunks)| {
            let mut msgs = vec![Message::user("initial goal")];
            msgs.extend(build_messages(&chunks));
            prop_assert!(tool_pairing_is_valid(&msgs));

            let cfg = CompactionConfig {
                strategy,
                threshold_tokens: Some(thresh as usize),
                write_segments: false,
                ..Default::default()
            };
            let eff_tok = thresh.saturating_add(extra_tok);
            let (out, freed, after, used_pinned) = compact_slice_with_strategy_and_pinned(
                sys_len,
                &msgs,
                eff_tok,
                thresh,
                emerg,
                &cfg,
                pinned_prefix,
            );
            let (out2, freed2, after2, preserved2) = compact_slice_with_strategy(
                sys_len,
                &msgs,
                eff_tok,
                thresh,
                emerg,
                &cfg,
                pinned_prefix,
            );
            prop_assert_eq!(&out, &out2);
            prop_assert_eq!((freed, after, used_pinned > 0), (freed2, after2, preserved2));

            prop_assert!(
                tool_pairing_is_valid(&out),
                "strategy {:?} broke tool pairing",
                strategy
            );
            if let Some(first) = out.first() {
                prop_assert_ne!(first.role.as_str(), "model");
            }
            if used_pinned > 0 {
                prop_assert_eq!(strategy, CompactionStrategy::CachePreserving);
                prop_assert!(used_pinned <= out.len() && used_pinned <= msgs.len());
                prop_assert_eq!(
                    &out[..used_pinned],
                    &msgs[..used_pinned],
                    "pinned prefix was mutated"
                );
                prop_assert_eq!(align_cut_backward(&msgs, used_pinned), used_pinned);
                if pinned_prefix > 0 {
                    prop_assert!(used_pinned <= pinned_prefix);
                }
                saw_prefix_preserved.set(saw_prefix_preserved.get() + 1);
            }
            if freed > 0 {
                saw_freed.set(saw_freed.get() + 1);
            }
            Ok(())
        },
    );

    assert!(saw_freed.get() > 30, "saw_freed={}", saw_freed.get());
    assert!(
        saw_prefix_preserved.get() > 10,
        "saw_prefix_preserved={}",
        saw_prefix_preserved.get()
    );
}

#[derive(Debug, Clone)]
enum StepEvent {
    Append(TurnChunk),
    StepStart,
    StepDone { tokens_in: u64, with_error: bool },
    ClearNonSystem,
}

fn arb_step_event() -> impl Strategy<Value = StepEvent> {
    prop_oneof![
        4 => arb_chunk().prop_map(StepEvent::Append),
        4 => Just(StepEvent::StepStart),
        3 => (prop_oneof![Just(0u64), 100u64..=8000], any::<bool>())
            .prop_map(|(tokens_in, with_error)| StepEvent::StepDone { tokens_in, with_error }),
        1 => Just(StepEvent::ClearNonSystem),
    ]
}

fn hook_u64(st: &TurnState, field: &str) -> u64 {
    st.plugin_state
        .get(COMPACTION_STATE_KEY)
        .and_then(|v| v.get(field))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

#[test]
fn compaction_prop_step_hysteresis_cooldown_and_system_preservation() {
    let saw_compacted = Cell::new(0usize);
    let saw_cooldown_active = Cell::new(0usize);

    run_seeded(
        "compaction_prop_step_hysteresis_cooldown_and_system_preservation",
        SEED_HYST,
        120,
        (
            arb_strategy(),
            0usize..=2,
            250usize..=1800,
            prop::option::of(1usize..=4),
            prop::collection::vec(arb_step_event(), 4..=18),
        ),
        |(strategy, sys_n, thresh, compaction_limit, events)| {
            let cfg = CompactionConfig {
                strategy,
                threshold_tokens: Some(thresh),
                compaction_limit,
                write_segments: false,
                ..Default::default()
            };
            let sys_msgs: Vec<Message> = (0..sys_n)
                .map(|i| Message {
                    role: "system".into(),
                    content: format!("system-invariant-{i}"),
                    ..Default::default()
                })
                .collect();
            let mut st = TurnState {
                system_prompt: "base prompt".into(),
                messages: Arc::new(sys_msgs.clone()),
                ..Default::default()
            };
            Arc::make_mut(&mut st.messages).push(Message::user("start"));

            let mut chunk_seq = 0usize;
            for (i, ev) in events.into_iter().enumerate() {
                match ev {
                    StepEvent::Append(chunk) => {
                        append_chunk(Arc::make_mut(&mut st.messages), chunk_seq, &chunk);
                        chunk_seq += 1;
                    }
                    StepEvent::ClearNonSystem => {
                        Arc::make_mut(&mut st.messages).truncate(sys_n);
                        if let Some(p) = handle_step_start(&cfg, &json!({}), &st).unwrap() {
                            prop_assert!(p.replace_messages.is_none());
                            st.apply_patch(p);
                        }
                        prop_assert_eq!(hook_u64(&st, "cooldown"), 0);
                    }
                    StepEvent::StepStart => {
                        let before_count = hook_u64(&st, "compaction_count");
                        let patch = handle_step_start(&cfg, &json!({}), &st).unwrap();
                        let compacted = patch.as_ref().is_some_and(|p| p.replace_messages.is_some());
                        if let Some(p) = patch {
                            st.apply_patch(p);
                        }
                        let after_count = hook_u64(&st, "compaction_count");
                        prop_assert_eq!(
                            after_count,
                            before_count + u64::from(compacted),
                            "step {}: compaction_count drift",
                            i
                        );
                        if compacted {
                            saw_compacted.set(saw_compacted.get() + 1);
                        }
                        if hook_u64(&st, "cooldown") > 0 {
                            saw_cooldown_active.set(saw_cooldown_active.get() + 1);
                        }

                        // Hysteresis: an immediate repeat step.start with no new messages must
                        // never re-compact (either est <= threshold or cooldown suppresses it).
                        let repeat = handle_step_start(&cfg, &json!({}), &st).unwrap();
                        prop_assert!(
                            repeat.as_ref().is_none_or(|p| p.replace_messages.is_none()),
                            "step {}: immediate repeat step.start re-compacted ({:?})",
                            i,
                            strategy
                        );
                    }
                    StepEvent::StepDone { tokens_in, with_error } => {
                        let payload = if with_error {
                            json!({"tokens_in": tokens_in, "error": "transient"})
                        } else {
                            json!({"tokens_in": tokens_in})
                        };
                        let patch = handle_step_done(&payload, &st);
                        if with_error {
                            prop_assert!(patch.is_none());
                        } else if let Some(p) = patch {
                            prop_assert!(p.replace_messages.is_none());
                            st.apply_patch(p);
                        }
                    }
                }

                prop_assert!(st.messages.len() >= sys_n);
                prop_assert_eq!(&st.messages[..sys_n], &sys_msgs[..]);
                prop_assert!(
                    tool_pairing_is_valid(&st.messages[sys_n..]),
                    "step {}: invalid tool pairing after event",
                    i
                );
            }
            Ok(())
        },
    );

    assert!(saw_compacted.get() > 15, "saw_compacted={}", saw_compacted.get());
    assert!(
        saw_cooldown_active.get() > 5,
        "saw_cooldown_active={}",
        saw_cooldown_active.get()
    );
}

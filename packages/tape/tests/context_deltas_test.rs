//! Behavioral and failure-mode oracle tests for non-destructive context deltas (`Step 5`,
//! `specs/multiplayer-and-durable-turns.md` §4.1 & §4.3).

use impromptu_core::Event;
use impromptu_tape::{
    align_compaction_boundary_on_log, canonical_tool_digests, fold_system_checkpoint_through,
    is_uuid_v7, mint_uuid_v7, read_tape_log, reconstruct_model_context,
    reconstruct_model_context_from_log, reconstruct_ui_transcript,
    reconstruct_ui_transcript_from_log, ContextEditOp, ContextEditReason, ContextEditRecord,
    SystemCheckpointRecord, SystemDeltaRecord, Tape, TapeHeader, TapeLog, TapeRecorder,
    ToolDeclDigest, KIND_COMPACTION_CHECKPOINT,
};
use impromptu_core::agent::{Message, ModelReply, ToolCall, ToolResult, TurnState as State};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use tempfile::TempDir;

fn open_test_recorder(dir: &TempDir, session: &str) -> (std::path::PathBuf, TapeRecorder) {
    let tape_path = dir.path().join(format!("{session}.jsonl"));
    let spec = Tape::new(&tape_path).into_spec(false).expect("tape spec");
    let mut rec = TapeRecorder::new(spec, Vec::new(), None, Some("test-model".into()));
    let init = State {
        system_prompt: "Base system prompt.".to_string(),
        ..Default::default()
    };
    rec.on_app_start(
        1,
        &init,
        vec![json!({"name": "read_file", "description": "Read a file"})],
        Vec::new(),
        None,
        Some("test-model".into()),
    );
    (tape_path, rec)
}

fn record_turn(
    rec: &mut TapeRecorder,
    st: &State,
    turn_num: u64,
    user_text: &str,
    model_reply: ModelReply,
    tool_results: Vec<ToolResult>,
    final_reply: Option<&str>,
) -> (String, String, Vec<String>, String) {
    rec.on_event(
        "trace.event",
        json!({
            "input": {"mid_turn": false},
            "output": Event::new("external", json!({"source": "cli", "text": user_text})),
            "ms": 0
        }),
        st,
    );
    let user_id = rec.active_head_id().unwrap().to_string();
    rec.on_event(
        "trace.config",
        json!({"input": {}, "output": {"prompt": st.system_prompt}, "ms": 0}),
        st,
    );
    let mut model_id = String::new();
    if !model_reply.calls.is_empty() || !model_reply.text.is_empty() || final_reply.is_none() {
        rec.on_event(
            "trace.model",
            json!({
                "input": {"messages": []},
                "output": {"Ok": model_reply},
                "ms": 5
            }),
            st,
        );
        model_id = rec.active_head_id().unwrap().to_string();
    }

    let mut tool_ids = Vec::new();
    for tr in tool_results {
        rec.on_event(
            "trace.tool",
            json!({"input": {"id": tr.id}, "output": tr, "ms": 2}),
            st,
        );
        tool_ids.push(rec.active_head_id().unwrap().to_string());
    }

    if let Some(reply_txt) = final_reply {
        rec.on_event(
            "trace.model",
            json!({
                "input": {"messages": []},
                "output": {"Ok": ModelReply { text: reply_txt.to_string(), ..Default::default() }},
                "ms": 3
            }),
            st,
        );
        if model_id.is_empty() {
            model_id = rec.active_head_id().unwrap().to_string();
        }
    }

    rec.on_event(
        "trace.turn.done",
        json!({
            "turn": turn_num,
            "steps": 1,
            "status": "completed",
            "reply": final_reply.unwrap_or("")
        }),
        st,
    );
    let done_id = rec.active_head_id().unwrap().to_string();
    (user_id, model_id, tool_ids, done_id)
}

#[test]
fn context_edit_preserves_raw_tape_and_pairing() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "ctx-edit");
    let st = State {
        system_prompt: "Base system prompt.".to_string(),
        ..Default::default()
    };

    let ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "Base system prompt.".into())]),
        canonical_tool_digests(&[json!({"name": "read_file"})]),
    );
    assert!(is_uuid_v7(&ckpt.provider_cache_uuid));
    rec.append_system_checkpoint(&ckpt, &st).unwrap();

    let huge_payload = "X".repeat(20 * 1024);
    let (_u1, model1_id, tool1_ids, _done1) = record_turn(
        &mut rec,
        &st,
        1,
        "Read huge file and inspect small file",
        ModelReply {
            text: "Calling read_file twice.".into(),
            calls: vec![
                ToolCall {
                    id: "call_huge".into(),
                    name: "read_file".into(),
                    args: json!({"path": "huge.txt"}),
                    signature: None,
                },
                ToolCall {
                    id: "call_stale".into(),
                    name: "read_file".into(),
                    args: json!({"path": "stale.txt"}),
                    signature: None,
                },
            ],
            ..Default::default()
        },
        vec![
            ToolResult {
                id: "call_huge".into(),
                name: "read_file".into(),
                output: Ok(huge_payload.clone()),
                parts: vec![],
            },
            ToolResult {
                id: "call_stale".into(),
                name: "read_file".into(),
                output: Ok("old contents v1".into()),
                parts: vec![],
            },
        ],
        Some("Done reading both files."),
    );

    rec.flush().unwrap();
    let raw_before_edits = fs::read(&tape_path).unwrap();

    // Omit the 20 KiB ToolResult and replace the stale read (testing newest-wins too).
    rec.append_context_edit(
        &ContextEditRecord {
            target_record_id: tool1_ids[0].clone(),
            target_call_id: Some("call_huge".into()),
            op: ContextEditOp::Omit,
            replacement_text: None,
            reason: ContextEditReason::OversizedToolOutput,
        },
        &st,
    )
    .unwrap();
    rec.append_context_edit(
        &ContextEditRecord {
            target_record_id: tool1_ids[1].clone(),
            target_call_id: Some("call_stale".into()),
            op: ContextEditOp::Replace,
            replacement_text: Some("[superseded v1]".into()),
            reason: ContextEditReason::StaleRead,
        },
        &st,
    )
    .unwrap();
    rec.append_context_edit(
        &ContextEditRecord {
            target_record_id: tool1_ids[1].clone(),
            target_call_id: Some("call_stale".into()),
            op: ContextEditOp::Replace,
            replacement_text: Some("[superseded v2 latest wins]".into()),
            reason: ContextEditReason::StaleRead,
        },
        &st,
    )
    .unwrap();
    rec.flush().unwrap();

    // Raw tape file must be strictly append-only (prefix bytes identical).
    let raw_after_edits = fs::read(&tape_path).unwrap();
    assert!(raw_after_edits.starts_with(&raw_before_edits));

    // UI transcript preserves the full 20 KiB output and v1 stale output verbatim (`INV-MP-09`).
    let ui = reconstruct_ui_transcript(&tape_path, None).unwrap();
    assert_eq!(ui.context_edits.len(), 3);
    let ui_results: Vec<&ToolResult> = ui
        .state
        .messages
        .iter()
        .flat_map(|m| m.results.iter())
        .collect();
    assert_eq!(ui_results.len(), 2);
    assert_eq!(ui_results[0].output.as_ref().unwrap(), &huge_payload);
    assert_eq!(ui_results[1].output.as_ref().unwrap(), "old contents v1");

    // Model context emits deterministic `[omitted: oversized_tool_output]`, newest-wins replacement,
    // and passes `tool_pairing_is_valid()` (`INV-MP-10`).
    let model_ctx = reconstruct_model_context(&tape_path, None).unwrap();
    assert!(model_ctx.tool_pairing_is_valid());
    let model_results: Vec<&ToolResult> = model_ctx
        .messages
        .iter()
        .flat_map(|m| m.results.iter())
        .collect();
    assert_eq!(model_results.len(), 2);
    assert_eq!(
        model_results[0].output.as_ref().unwrap(),
        "[omitted: oversized_tool_output]"
    );
    assert_eq!(
        model_results[1].output.as_ref().unwrap(),
        "[superseded v2 latest wins]"
    );

    // Whole-message omit of a model message that issued tool calls also drops paired tool results so
    // `tool_pairing_is_valid()` stays true without modifying UI history.
    rec.append_context_edit(
        &ContextEditRecord {
            target_record_id: model1_id,
            target_call_id: None,
            op: ContextEditOp::Omit,
            replacement_text: None,
            reason: ContextEditReason::UserPrune,
        },
        &st,
    )
    .unwrap();
    rec.flush().unwrap();
    let model_ctx_whole = reconstruct_model_context(&tape_path, None).unwrap();
    assert!(model_ctx_whole.tool_pairing_is_valid());
    assert!(
        model_ctx_whole
            .messages
            .iter()
            .all(|m| m.calls.is_empty() && m.results.is_empty()),
        "omitting whole tool-calling model message must omit paired ToolResults"
    );
    let ui_after_whole = reconstruct_ui_transcript(&tape_path, None).unwrap();
    assert_eq!(
        ui_after_whole
            .state
            .messages
            .iter()
            .flat_map(|m| m.results.iter())
            .count(),
        2
    );
}

#[test]
fn context_edit_stays_strictly_branch_relative() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "branch-edit");
    let st = State {
        system_prompt: "Base system prompt.".to_string(),
        ..Default::default()
    };

    let ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "Base system prompt.".into())]),
        Vec::new(),
    );
    rec.append_system_checkpoint(&ckpt, &st).unwrap();

    let (_u1, _m1, tool1_ids, done1) = record_turn(
        &mut rec,
        &st,
        1,
        "Common ancestor turn",
        ModelReply {
            text: "Running tool".into(),
            calls: vec![ToolCall {
                id: "c_shared".into(),
                name: "read_file".into(),
                args: json!({"path": "shared.txt"}),
                signature: None,
            }],
            ..Default::default()
        },
        vec![ToolResult {
            id: "c_shared".into(),
            name: "read_file".into(),
            output: Ok("shared ancestor payload".into()),
            parts: vec![],
        }],
        Some("Ancestor complete."),
    );

    // Branch A: append ContextEditRecord omitting `c_shared` + turn 2A.
    rec.append_context_edit(
        &ContextEditRecord {
            target_record_id: tool1_ids[0].clone(),
            target_call_id: Some("c_shared".into()),
            op: ContextEditOp::Omit,
            replacement_text: None,
            reason: ContextEditReason::UserPrune,
        },
        &st,
    )
    .unwrap();
    let (_u2a, _m2a, _t2a, branch_a_tip) = record_turn(
        &mut rec,
        &st,
        2,
        "Branch A follow-up",
        ModelReply::default(),
        Vec::new(),
        Some("Branch A reply."),
    );

    // Branch B: fork from `done1` (before branch A's ContextEditRecord) and append turn 2B.
    rec.set_branch_head(Some(done1)).unwrap();
    let (_u2b, _m2b, _t2b, branch_b_tip) = record_turn(
        &mut rec,
        &st,
        2,
        "Branch B follow-up",
        ModelReply::default(),
        Vec::new(),
        Some("Branch B reply."),
    );
    rec.flush().unwrap();

    let ctx_a = reconstruct_model_context(&tape_path, Some(&branch_a_tip)).unwrap();
    let ctx_b = reconstruct_model_context(&tape_path, Some(&branch_b_tip)).unwrap();

    let res_a = ctx_a
        .messages
        .iter()
        .flat_map(|m| m.results.iter())
        .next()
        .unwrap();
    let res_b = ctx_b
        .messages
        .iter()
        .flat_map(|m| m.results.iter())
        .next()
        .unwrap();

    assert_eq!(res_a.output.as_ref().unwrap(), "[omitted: user_prune]");
    assert_eq!(res_b.output.as_ref().unwrap(), "shared ancestor payload");
    assert!(ctx_a.applied_edits.len() == 1 && ctx_b.applied_edits.is_empty());
}

#[test]
fn positional_system_delta_preserves_prefix() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "sys-delta");
    let st = State {
        system_prompt: "Base prompt.".to_string(),
        ..Default::default()
    };

    let branch_uuid = mint_uuid_v7();
    assert!(is_uuid_v7(&branch_uuid));
    let sys_ckpt = SystemCheckpointRecord::with_uuid(
        branch_uuid.clone(),
        BTreeMap::from([("system".into(), "Base prompt.".into())]),
        canonical_tool_digests(&[json!({"name": "read_file"})]),
    )
    .unwrap();
    rec.append_system_checkpoint(&sys_ckpt, &st).unwrap();

    // Turns 1..=3.
    for t in 1..=3 {
        record_turn(
            &mut rec,
            &st,
            t,
            &format!("Turn {t} question"),
            ModelReply::default(),
            Vec::new(),
            Some(&format!("Turn {t} answer")),
        );
    }
    rec.flush().unwrap();

    let ctx_before = reconstruct_model_context(&tape_path, None).unwrap();
    let prefix_len = ctx_before.messages.len();
    let prefix_bytes_before: Vec<Vec<u8>> = ctx_before
        .messages
        .iter()
        .map(|m| serde_json::to_vec(m).unwrap())
        .collect();
    assert_eq!(ctx_before.provider_cache_uuid, branch_uuid);

    // Append SystemDeltaRecord after turn 3 (skill load + new tool digest).
    let delta = SystemDeltaRecord {
        record_id: "delta-skill-1".into(),
        parent_id: rec.active_head_id().map(String::from),
        section_patches: BTreeMap::from([(
            "skill:verify".into(),
            Some("Run cargo test before reporting done.".into()),
        )]),
        tool_patches: BTreeMap::from([(
            "run_shell".into(),
            Some(ToolDeclDigest::from_value(&json!({"name": "run_shell"}))),
        )]),
    };
    rec.append_system_delta(&delta, &st).unwrap();

    // Turn 4 (including a mid-tool-call SystemDeltaRecord to verify tool pairing never splits!).
    rec.on_event(
        "trace.event",
        json!({
            "input": {"mid_turn": false},
            "output": Event::new("external", json!({"source": "cli", "text": "Turn 4 question"})),
            "ms": 0
        }),
        &st,
    );
    rec.on_event(
        "trace.config",
        json!({"input": {}, "output": {"prompt": "Mutated prompt should NOT overwrite index 0"}, "ms": 0}),
        &st,
    );
    rec.on_event(
        "trace.model",
        json!({
            "input": {"messages": []},
            "output": {"Ok": ModelReply {
                text: "Calling read_file".into(),
                calls: vec![ToolCall {
                    id: "c4".into(),
                    name: "read_file".into(),
                    args: json!({}),
                    signature: None,
                }],
                ..Default::default()
            }},
            "ms": 1
        }),
        &st,
    );
    // Mid-tool-call SystemDeltaRecord must defer until after ToolResult c4!
    rec.append_system_delta(
        &SystemDeltaRecord {
            record_id: "delta-mid-tool".into(),
            parent_id: rec.active_head_id().map(String::from),
            section_patches: BTreeMap::from([("mode".into(), Some("strict".into()))]),
            tool_patches: BTreeMap::new(),
        },
        &st,
    )
    .unwrap();
    rec.on_event(
        "trace.tool",
        json!({
            "input": {"id": "c4"},
            "output": ToolResult {
                id: "c4".into(),
                name: "read_file".into(),
                output: Ok("file body".into()),
                parts: vec![],
            },
            "ms": 1
        }),
        &st,
    );
    rec.on_event(
        "trace.turn.done",
        json!({"turn": 4, "steps": 1, "status": "completed", "reply": "Turn 4 done"}),
        &st,
    );
    rec.flush().unwrap();

    let ctx_after = reconstruct_model_context(&tape_path, None).unwrap();
    assert!(ctx_after.tool_pairing_is_valid());
    assert_eq!(ctx_after.provider_cache_uuid, branch_uuid);

    // Leading prefix [0..prefix_len] MUST be byte-for-byte identical (`INV-MP-10`).
    let prefix_bytes_after: Vec<Vec<u8>> = ctx_after.messages[..prefix_len]
        .iter()
        .map(|m| serde_json::to_vec(m).unwrap())
        .collect();
    assert_eq!(prefix_bytes_before, prefix_bytes_after);

    // Positional delta after turn 3 appears right at `prefix_len`.
    assert_eq!(ctx_after.messages[prefix_len].role, "system");
    assert!(ctx_after.messages[prefix_len]
        .content
        .contains("record_id=\"delta-skill-1\""));
    assert!(ctx_after.messages[prefix_len]
        .content
        .contains("Run cargo test before reporting done."));
}

#[test]
fn compaction_checkpoint_dual_pointer_preserves_history_and_concurrent_tail() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "dual-ptr");
    let st = State {
        system_prompt: "Base system prompt.".to_string(),
        ..Default::default()
    };

    let sys_ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "Base system prompt.".into())]),
        canonical_tool_digests(&[json!({"name": "read_file"})]),
    );
    let orig_uuid = sys_ckpt.provider_cache_uuid.clone();
    rec.append_system_checkpoint(&sys_ckpt, &st).unwrap();

    // Turns 1..=2 (`rec_1 .. rec_cut`).
    record_turn(
        &mut rec,
        &st,
        1,
        "Turn 1 prompt",
        ModelReply::default(),
        Vec::new(),
        Some("Turn 1 reply"),
    );
    rec.append_system_delta(
        &SystemDeltaRecord {
            record_id: "delta-pre-cut".into(),
            parent_id: rec.active_head_id().map(String::from),
            section_patches: BTreeMap::from([("skill:rust".into(), Some("Use cargo.".into()))]),
            tool_patches: BTreeMap::new(),
        },
        &st,
    )
    .unwrap();
    let (_u2, _m2, _t2, boundary_id) = record_turn(
        &mut rec,
        &st,
        2,
        "Turn 2 prompt",
        ModelReply::default(),
        Vec::new(),
        Some("Turn 2 reply"),
    );

    // Concurrent tail turns 3..=4 appended while background summarizer runs!
    let (head_id, _m3, _t3, _d3) = record_turn(
        &mut rec,
        &st,
        3,
        "Turn 3 concurrent prompt",
        ModelReply::default(),
        Vec::new(),
        Some("Turn 3 concurrent reply"),
    );
    record_turn(
        &mut rec,
        &st,
        4,
        "Turn 4 concurrent prompt",
        ModelReply::default(),
        Vec::new(),
        Some("Turn 4 concurrent reply"),
    );

    rec.flush().unwrap();
    let raw_before_ckpt = fs::read(&tape_path).unwrap();

    // Emit `compaction.done` RPC/event carrying checkpoint metadata (zero `impromptu_tape` dep
    // from `packages/compaction`!). TapeRecorder folds `delta-pre-cut` into `system_checkpoint`
    // while keeping `orig_uuid` and persisting `CompactionCheckpointRecord`.
    rec.on_event(
        "compaction.done",
        json!({
            "compaction_count": 1,
            "freed_tokens": 900,
            "est_tokens_after": 120,
            "messages_before": 6,
            "messages_after": 1,
            "reason": "background",
            "strategy": "cache_preserving",
            "checkpoint": {
                "boundary_record_id": boundary_id,
                "head_record_id": head_id,
                "summary_message": Message::user("[Compacted history] Summary of turns 1..2"),
                "strategy": "cache_preserving",
                "pre_tokens": 1020,
                "post_tokens": 120
            }
        }),
        &st,
    );
    rec.flush().unwrap();

    let raw_after_ckpt = fs::read(&tape_path).unwrap();
    assert!(raw_after_ckpt.starts_with(&raw_before_ckpt));

    let log = read_tape_log(&tape_path).unwrap();
    assert_eq!(
        log.nodes.last().unwrap().record.kind,
        KIND_COMPACTION_CHECKPOINT
    );

    // UI transcript still observes all 4 turns verbatim (`INV-MP-09`).
    let ui = reconstruct_ui_transcript(&tape_path, None).unwrap();
    assert_eq!(ui.compaction_badges.len(), 1);
    assert_eq!(ui.compaction_badges[0].boundary_record_id, boundary_id);
    assert_eq!(ui.compaction_badges[0].head_record_id.as_deref(), Some(head_id.as_str()));
    let ui_user_texts: Vec<&str> = ui
        .state
        .messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        ui_user_texts,
        [
            "Turn 1 prompt",
            "Turn 2 prompt",
            "Turn 3 concurrent prompt",
            "Turn 4 concurrent prompt"
        ]
    );

    // Model context starts with folded `system_checkpoint` (retaining `orig_uuid` and folded
    // `skill:rust` section!) + `summary_message` + concurrent tail turns 3..4 with zero lost msgs!
    let model_ctx = reconstruct_model_context(&tape_path, None).unwrap();
    assert!(model_ctx.tool_pairing_is_valid());
    assert_eq!(model_ctx.provider_cache_uuid, orig_uuid);
    assert_eq!(
        model_ctx.system_checkpoint.baseline_sections.get("skill:rust").map(String::as_str),
        Some("Use cargo.")
    );
    assert_eq!(model_ctx.messages[0].role, "system");
    assert!(model_ctx.messages[0].content.contains("Use cargo."));
    assert_eq!(
        model_ctx.messages[1].content,
        "[Compacted history] Summary of turns 1..2"
    );
    let tail_texts: Vec<&str> = model_ctx.messages[2..]
        .iter()
        .map(|m| m.content.as_str())
        .collect();
    assert_eq!(
        tail_texts,
        [
            "Turn 3 concurrent prompt",
            "Turn 3 concurrent reply",
            "Turn 4 concurrent prompt",
            "Turn 4 concurrent reply",
        ]
    );
}

#[test]
fn align_compaction_boundary_never_splits_tool_pairs() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "align-cut");
    let st = State::default();

    let (_u1, _m1, _t1, done1) = record_turn(
        &mut rec,
        &st,
        1,
        "Turn 1",
        ModelReply::default(),
        Vec::new(),
        Some("Reply 1"),
    );
    let (_u2, model2_id, tool2_ids, _done2) = record_turn(
        &mut rec,
        &st,
        2,
        "Turn 2 tool",
        ModelReply {
            text: "calling".into(),
            calls: vec![ToolCall {
                id: "call_split".into(),
                name: "read_file".into(),
                args: json!({}),
                signature: None,
            }],
            ..Default::default()
        },
        vec![ToolResult {
            id: "call_split".into(),
            name: "read_file".into(),
            output: Ok("tool output".into()),
            parts: vec![],
        }],
        Some("Reply 2"),
    );
    rec.flush().unwrap();

    let log = read_tape_log(&tape_path).unwrap();
    let (aligned, head) = align_compaction_boundary_on_log(&log, None, &model2_id).unwrap();
    assert_ne!(aligned, model2_id, "must align backward off ToolCall node");
    assert_ne!(aligned, tool2_ids[0], "must not land inside ToolCall/ToolResult pair");
    assert_eq!(head.as_deref(), Some(model2_id.as_str()));
    let _ = done1;

    // Also verify `fold_system_checkpoint_through` folds only deltas up to `boundary_record_id`.
    let sc = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "sys".into())]),
        Vec::new(),
    );
    let synthetic = TapeLog {
        header: TapeHeader::default(),
        nodes: vec![
            impromptu_tape::TapeNode {
                id: Some("n0".into()),
                parent_id: None,
                record: impromptu_tape::system_checkpoint_record(1, 0, &sc),
            },
            impromptu_tape::TapeNode {
                id: Some("n1".into()),
                parent_id: Some("n0".into()),
                record: impromptu_tape::system_delta_record(
                    2,
                    1,
                    &SystemDeltaRecord {
                        record_id: "d1".into(),
                        parent_id: Some("n0".into()),
                        section_patches: BTreeMap::from([("a".into(), Some("1".into()))]),
                        tool_patches: BTreeMap::new(),
                    },
                ),
            },
            impromptu_tape::TapeNode {
                id: Some("n2".into()),
                parent_id: Some("n1".into()),
                record: impromptu_tape::system_delta_record(
                    3,
                    2,
                    &SystemDeltaRecord {
                        record_id: "d2".into(),
                        parent_id: Some("n1".into()),
                        section_patches: BTreeMap::from([("b".into(), Some("2".into()))]),
                        tool_patches: BTreeMap::new(),
                    },
                ),
            },
        ],
    };
    let folded = fold_system_checkpoint_through(&synthetic, None, "n1").unwrap();
    assert_eq!(folded.provider_cache_uuid, sc.provider_cache_uuid);
    assert_eq!(folded.baseline_sections.get("a").map(String::as_str), Some("1"));
    assert!(!folded.baseline_sections.contains_key("b"));
    assert!(reconstruct_ui_transcript_from_log(&synthetic, None).is_ok());
    assert!(reconstruct_model_context_from_log(&synthetic, None).is_ok());
}

#[test]
fn tape_recorder_compaction_done_resolves_boundary_seq_strictly_and_survives_reopen() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "strict-boundary");
    let st = State {
        system_prompt: "Base.".into(),
        ..Default::default()
    };

    let sys_ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "Base.".into())]),
        Vec::new(),
    );
    let expected_uuid = sys_ckpt.provider_cache_uuid.clone();
    let sc_id = rec.append_system_checkpoint(&sys_ckpt, &st).unwrap();
    rec.append_system_delta(
        &SystemDeltaRecord {
            record_id: "d_before".into(),
            parent_id: Some(sc_id),
            section_patches: BTreeMap::from([("env".into(), Some("before".into()))]),
            tool_patches: BTreeMap::new(),
        },
        &st,
    )
    .unwrap();
    let (_u1, _m1, _t1, done1) = record_turn(
        &mut rec,
        &st,
        1,
        "Turn 1",
        ModelReply::default(),
        Vec::new(),
        Some("Answer 1"),
    );
    // Delta recorded AFTER `done1` must NOT be folded into a compaction checkpoint whose
    // `boundary_record_id` is `done1`!
    rec.append_system_delta(
        &SystemDeltaRecord {
            record_id: "d_after".into(),
            parent_id: Some(done1.clone()),
            section_patches: BTreeMap::from([("env".into(), Some("after".into()))]),
            tool_patches: BTreeMap::new(),
        },
        &st,
    )
    .unwrap();
    let (_u2, _m2, _t2, done2) = record_turn(
        &mut rec,
        &st,
        2,
        "Turn 2",
        ModelReply::default(),
        Vec::new(),
        Some("Answer 2"),
    );

    // Mismatched branch_id must fail closed (no checkpoint written).
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "branch_id": "wrong-branch",
                "boundary_record_id": done1,
                "boundary_seq": 3,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "sum" },
                "pre_tokens": 100,
                "post_tokens": 20,
                "freed_tokens": 80
            }
        }),
        &st,
    );
    rec.flush().unwrap();
    let log_after_bad_branch = read_tape_log(&tape_path).unwrap();
    assert_eq!(
        log_after_bad_branch
            .nodes
            .iter()
            .filter(|n| n.record.kind == KIND_COMPACTION_CHECKPOINT)
            .count(),
        0,
        "mismatched branch_id must fail closed"
    );

    // Unknown boundary_record_id must fail closed (never fall back to `..=u64::MAX`).
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "nonexistent_node",
                "boundary_seq": 3,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "sum" },
                "pre_tokens": 100,
                "post_tokens": 20,
                "freed_tokens": 80
            }
        }),
        &st,
    );
    rec.flush().unwrap();
    let log_after_bad_boundary = read_tape_log(&tape_path).unwrap();
    assert_eq!(
        log_after_bad_boundary
            .nodes
            .iter()
            .filter(|n| n.record.kind == KIND_COMPACTION_CHECKPOINT)
            .count(),
        0,
        "unknown boundary_record_id must fail closed"
    );

    // Reopen existing tape with `is_append: true` (simulating daemon restart) before firing
    // `compaction.done` for `done1`.
    drop(rec);
    let mut spec = Tape::append(&tape_path).into_spec(false).expect("append spec");
    spec.parent_node_id = Some(done2.clone());
    let mut reopened = TapeRecorder::new(spec, Vec::new(), None, Some("test-model".into()));
    reopened.on_app_start(1, &st, Vec::new(), Vec::new(), None, Some("test-model".into()));
    reopened.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": done1,
                "boundary_seq": 3,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "Summary up to done1" },
                "pre_tokens": 120,
                "post_tokens": 25,
                "freed_tokens": 95
            }
        }),
        &st,
    );
    let ckpt_tip = reopened.active_head_id().unwrap().to_string();
    reopened.flush().unwrap();
    let log_after_reopen = read_tape_log(&tape_path).unwrap();
    assert_eq!(
        log_after_reopen
            .nodes
            .iter()
            .filter(|n| n.record.kind == KIND_COMPACTION_CHECKPOINT)
            .count(),
        1,
        "compaction.done after reopen must resolve boundary_record_id and append checkpoint"
    );

    let ctx = reconstruct_model_context(&tape_path, Some(&ckpt_tip)).unwrap();
    assert_eq!(ctx.boundary_record_id.as_deref(), Some(done1.as_str()));
    assert_eq!(ctx.provider_cache_uuid, expected_uuid);
    assert_eq!(
        ctx.system_checkpoint.baseline_sections.get("env").map(String::as_str),
        Some("before"),
        "deltas after boundary_record_id must NOT be folded into compaction checkpoint"
    );
}

#[test]
fn context_edit_selects_latest_by_chronological_position_and_isolates_record_call_pairs() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "edit-order");
    let st = State::default();

    // Two distinct tool records that happen to reuse the same `call_id = "shared_call"`.
    let (_u1, _m1, tool_a_ids, _d1) = record_turn(
        &mut rec,
        &st,
        1,
        "Run 1",
        ModelReply {
            text: "".into(),
            calls: vec![ToolCall {
                id: "shared_call".into(),
                name: "sh".into(),
                args: json!({"cmd": "a"}),
                signature: None,
            }],
            ..Default::default()
        },
        vec![ToolResult {
            id: "shared_call".into(),
            name: "sh".into(),
            output: Ok("output A".into()),
            parts: vec![],
        }],
        Some("Done A"),
    );
    let tool_a = tool_a_ids[0].clone();

    let (_u2, _m2, _tool_b_ids, _d2) = record_turn(
        &mut rec,
        &st,
        2,
        "Run 2",
        ModelReply {
            text: "".into(),
            calls: vec![ToolCall {
                id: "shared_call".into(),
                name: "sh".into(),
                args: json!({"cmd": "b"}),
                signature: None,
            }],
            ..Default::default()
        },
        vec![ToolResult {
            id: "shared_call".into(),
            name: "sh".into(),
            output: Ok("output B".into()),
            parts: vec![],
        }],
        Some("Done B"),
    );

    // Edit ONLY `(tool_a, Some("shared_call"))` -> `tool_b` must remain intact.
    rec.append_context_edit(
        &ContextEditRecord {
            target_record_id: tool_a.clone(),
            target_call_id: Some("shared_call".into()),
            op: ContextEditOp::Replace,
            reason: ContextEditReason::StaleRead,
            replacement_text: Some("replaced A".into()),
        },
        &st,
    )
    .unwrap();
    // Then append a newer whole-record Omit on `(tool_a, None)` -> must override `replaced A`
    // because whole-record edit landed AFTER the call-level edit.
    let tip_omit = rec
        .append_context_edit(
            &ContextEditRecord {
                target_record_id: tool_a.clone(),
                target_call_id: None,
                op: ContextEditOp::Omit,
                reason: ContextEditReason::UserPrune,
                replacement_text: None,
            },
            &st,
        )
        .unwrap();
    rec.flush().unwrap();

    let ctx_omit_wins = reconstruct_model_context(&tape_path, Some(&tip_omit)).unwrap();
    let results: Vec<&ToolResult> = ctx_omit_wins
        .messages
        .iter()
        .flat_map(|m| m.results.iter())
        .collect();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0].output.as_ref().unwrap(), "[omitted: user_prune]");
    assert_eq!(results[1].output.as_ref().unwrap(), "output B");

    // Now append an even newer call-level Replace on `(tool_a, Some("shared_call"))` -> must
    // override the earlier whole-record Omit!
    let tip_call_wins = rec
        .append_context_edit(
            &ContextEditRecord {
                target_record_id: tool_a,
                target_call_id: Some("shared_call".into()),
                op: ContextEditOp::Replace,
                reason: ContextEditReason::StaleRead,
                replacement_text: Some("newer call edit".into()),
            },
            &st,
        )
        .unwrap();
    rec.flush().unwrap();

    let ctx_call_wins = reconstruct_model_context(&tape_path, Some(&tip_call_wins)).unwrap();
    let results2: Vec<&ToolResult> = ctx_call_wins
        .messages
        .iter()
        .flat_map(|m| m.results.iter())
        .collect();
    assert_eq!(results2[0].output.as_ref().unwrap(), "newer call edit");
    assert_eq!(results2[1].output.as_ref().unwrap(), "output B");
}

#[test]
fn resume_and_rewind_ignore_missing_unrelated_blobs() {
    let tmp = TempDir::new().unwrap();
    let tape_path = tmp.path().join("dangling-unrelated-blobs.jsonl");
    let st = State {
        system_prompt: "Base.".into(),
        ..Default::default()
    };

    let sys_ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "Base.".into())]),
        Vec::new(),
    );
    let expected_uuid = sys_ckpt.provider_cache_uuid.clone();
    let compacted_ckpt_sc = SystemCheckpointRecord {
        provider_cache_uuid: expected_uuid.clone(),
        baseline_sections: BTreeMap::from([
            ("system".into(), "Base.".into()),
            ("env".into(), "v1".into()),
        ]),
        baseline_tools: Vec::new(),
    };
    let delta_before = SystemDeltaRecord {
        record_id: "d_before".into(),
        parent_id: Some("s:r1".into()),
        section_patches: BTreeMap::from([("env".into(), Some("v1".into()))]),
        tool_patches: BTreeMap::new(),
    };
    let delta_after = SystemDeltaRecord {
        record_id: "d_after".into(),
        parent_id: Some("s:r4".into()),
        section_patches: BTreeMap::from([("env".into(), Some("v2".into()))]),
        tool_patches: BTreeMap::new(),
    };
    let existing_compaction = impromptu_tape::CompactionCheckpointRecord {
        boundary_record_id: "s:r4".into(),
        head_record_id: None,
        summary_message: Message::user("Earlier compaction at r4"),
        system_checkpoint: compacted_ckpt_sc,
        strategy: "background".into(),
        pre_tokens: 90,
        post_tokens: 15,
    };

    // Synthetic tape with `system.checkpoint` + `system.delta` + `compaction.checkpoint`
    // alongside dangling `$blob` references on unrelated `event`/`model`/`tool` input/output and
    // `plugin_state` fields. Reloading context-delta tracking on resume and `set_branch_head`
    // must never read those unrelated blobs.
    let lines = [
        json!({"header": {"session_id": "s", "branch_id": "main"}}),
        json!({
            "id": "s:r1",
            "seq": 1,
            "ts_ms": 1,
            "kind": impromptu_tape::KIND_SYSTEM_CHECKPOINT,
            "input": {},
            "output": serde_json::to_value(&sys_ckpt).unwrap(),
            "duration_ms": 0,
            "plugin_state": {"huge_ps": {"$blob": "deadbeef_missing_ps"}}
        }),
        json!({
            "id": "s:r2",
            "parent_id": "s:r1",
            "seq": 2,
            "ts_ms": 2,
            "kind": impromptu_tape::KIND_SYSTEM_DELTA,
            "input": {},
            "output": serde_json::to_value(&delta_before).unwrap(),
            "duration_ms": 0,
            "plugin_state_delta": {}
        }),
        json!({
            "id": "s:r3",
            "parent_id": "s:r2",
            "seq": 3,
            "ts_ms": 3,
            "kind": "model",
            "input": {"$blob": "deadbeef_missing_model_in"},
            "output": {"$blob": "deadbeef_missing_model_out"},
            "duration_ms": 5,
            "plugin_state_delta": {}
        }),
        json!({
            "id": "s:r4",
            "parent_id": "s:r3",
            "seq": 4,
            "ts_ms": 4,
            "kind": "turn.done",
            "input": {"turn": 1, "steps": 1, "status": "completed"},
            "output": {"$blob": "deadbeef_missing_done_out"},
            "duration_ms": 0,
            "plugin_state_delta": {}
        }),
        json!({
            "id": "s:r5",
            "parent_id": "s:r4",
            "seq": 5,
            "ts_ms": 5,
            "kind": impromptu_tape::KIND_SYSTEM_DELTA,
            "input": {},
            "output": serde_json::to_value(&delta_after).unwrap(),
            "duration_ms": 0,
            "plugin_state_delta": {}
        }),
        json!({
            "id": "s:r6",
            "parent_id": "s:r5",
            "seq": 6,
            "ts_ms": 6,
            "kind": "tool",
            "input": {"$blob": "deadbeef_missing_tool_in"},
            "output": {"$blob": "deadbeef_missing_tool_out"},
            "duration_ms": 1,
            "plugin_state_delta": {}
        }),
        json!({
            "id": "s:r7",
            "parent_id": "s:r6",
            "seq": 7,
            "ts_ms": 7,
            "kind": KIND_COMPACTION_CHECKPOINT,
            "input": {},
            "output": serde_json::to_value(&existing_compaction).unwrap(),
            "duration_ms": 0,
            "plugin_state_delta": {}
        }),
        json!({
            "id": "s:r8",
            "parent_id": "s:r7",
            "seq": 8,
            "ts_ms": 8,
            "kind": "event",
            "input": {"$blob": "deadbeef_missing_event_in"},
            "output": {"$blob": "deadbeef_missing_event_out"},
            "duration_ms": 0,
            "plugin_state_delta": {}
        }),
    ];
    fs::write(
        &tape_path,
        lines.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();

    // 1. Reopen in append mode (`--resume`) at `s:r8` (past `s:r7` compaction.checkpoint whose
    //    boundary is `s:r4`): `d_after` (ordinal 5 > 4) must still be pending, so compacting at
    //    `s:r6` folds `d_after` into `s:r7`'s checkpoint -> `"v2"`.
    let spec = Tape::append(&tape_path).parent_node(Some("s:r8".into())).into_spec(false).unwrap();
    let mut rec = TapeRecorder::new(spec, Vec::new(), None, Some("test-model".into()));
    rec.on_app_start(1, &st, Vec::new(), Vec::new(), None, Some("test-model".into()));
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "s:r6",
                "boundary_seq": 6,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "Summary at r6" },
                "pre_tokens": 100,
                "post_tokens": 20,
                "freed_tokens": 80
            }
        }),
        &st,
    );
    assert_eq!(
        rec.error(),
        None,
        "compaction.done after resume with dangling unrelated blobs must succeed"
    );
    let ckpt_id = rec.active_head_id().unwrap().to_string();
    rec.flush().unwrap();

    let raw = fs::read_to_string(&tape_path).unwrap();
    let last_line: serde_json::Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    assert_eq!(last_line["id"], ckpt_id);
    assert_eq!(last_line["kind"], KIND_COMPACTION_CHECKPOINT);
    assert_eq!(last_line["output"]["boundary_record_id"], "s:r6");
    assert_eq!(
        last_line["output"]["system_checkpoint"]["provider_cache_uuid"],
        expected_uuid
    );
    assert_eq!(
        last_line["output"]["system_checkpoint"]["baseline_sections"]["env"],
        "v2"
    );

    // 2. Rewind via `set_branch_head` back to `s:r6` (before `s:r7`) and compact at `s:r4`:
    //    only `d_before` (ordinal <= 4) may fold -> `"v1"`.
    rec.set_branch_head(Some("s:r6".into())).unwrap();
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "s:r4",
                "boundary_seq": 4,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "Summary at r4" },
                "pre_tokens": 120,
                "post_tokens": 25,
                "freed_tokens": 95
            }
        }),
        &st,
    );
    assert_eq!(
        rec.error(),
        None,
        "compaction.done after set_branch_head with dangling unrelated blobs must succeed"
    );
    rec.flush().unwrap();
    let raw2 = fs::read_to_string(&tape_path).unwrap();
    let last_line2: serde_json::Value = serde_json::from_str(raw2.lines().last().unwrap()).unwrap();
    assert_eq!(last_line2["kind"], KIND_COMPACTION_CHECKPOINT);
    assert_eq!(last_line2["output"]["boundary_record_id"], "s:r4");
    assert_eq!(
        last_line2["output"]["system_checkpoint"]["baseline_sections"]["env"],
        "v1"
    );
}

#[cfg(target_os = "linux")]
fn current_vm_rss_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

#[test]
fn resume_and_rewind_bound_memory_on_large_inherited_plugin_state() {
    use std::io::{BufWriter, Write as _};

    let tmp = TempDir::new().unwrap();
    let tape_path = tmp.path().join("large-inherited-ps.jsonl");
    let st = State { system_prompt: "Base.".into(), ..Default::default() };

    let sys_ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "Base.".into())]),
        Vec::new(),
    );
    let expected_uuid = sys_ckpt.provider_cache_uuid.clone();
    let delta = SystemDeltaRecord {
        record_id: "d_mid".into(),
        parent_id: Some("big:r1".into()),
        section_patches: BTreeMap::from([("mode".into(), Some("fast".into()))]),
        tool_patches: BTreeMap::new(),
    };

    // 1,500 nodes inheriting a 512 KiB `plugin_state` via `plugin_state_delta: {}` plus
    // `input_messages_prefix` chains. Naive `read_tape_log` + `extract_branch` would allocate
    // `~1.5 GiB` (`2 x 1,500 x 512 KiB`) plus quadratic message prefix copies.
    let huge_ps_blob = "P".repeat(512 * 1024);
    let node_count = 1500usize;
    {
        let f = fs::File::create(&tape_path).unwrap();
        let mut w = BufWriter::new(f);
        writeln!(w, "{}", json!({"header": {"session_id": "big", "branch_id": "main"}})).unwrap();
        writeln!(
            w,
            "{}",
            json!({
                "id": "big:r1",
                "seq": 1,
                "ts_ms": 1,
                "kind": impromptu_tape::KIND_SYSTEM_CHECKPOINT,
                "input": {},
                "output": serde_json::to_value(&sys_ckpt).unwrap(),
                "duration_ms": 0,
                "plugin_state": {"heavy_state": huge_ps_blob}
            })
        )
        .unwrap();
        writeln!(
            w,
            "{}",
            json!({
                "id": "big:r2",
                "parent_id": "big:r1",
                "seq": 2,
                "ts_ms": 2,
                "kind": impromptu_tape::KIND_SYSTEM_DELTA,
                "input": {},
                "output": serde_json::to_value(&delta).unwrap(),
                "duration_ms": 0,
                "plugin_state_delta": {}
            })
        )
        .unwrap();
        writeln!(
            w,
            "{}",
            json!({
                "id": "big:r3",
                "parent_id": "big:r2",
                "seq": 3,
                "ts_ms": 3,
                "kind": "model",
                "input": {"messages": [{"role": "user", "content": "hello"}]},
                "output": {"Ok": {"text": "hi"}},
                "duration_ms": 1,
                "plugin_state_delta": {}
            })
        )
        .unwrap();
        for i in 4..=node_count {
            let prev = format!("big:r{}", i - 1);
            let id = format!("big:r{i}");
            writeln!(
                w,
                "{}",
                json!({
                    "id": id,
                    "parent_id": prev,
                    "seq": i,
                    "ts_ms": i,
                    "kind": "model",
                    "input": {"messages": [{"role": "user", "content": "step"}]},
                    "input_messages_prefix": {"base": "big:r3", "len": 1},
                    "output": {"Ok": {"text": "ok"}},
                    "duration_ms": 1,
                    "plugin_state_delta": {}
                })
            )
            .unwrap();
        }
        w.flush().unwrap();
    }

    #[cfg(target_os = "linux")]
    let rss_before_kib = current_vm_rss_kib();

    let tip = format!("big:r{node_count}");
    let spec = Tape::append(&tape_path).parent_node(Some(tip.clone())).into_spec(false).unwrap();
    let mut rec = TapeRecorder::new(spec, Vec::new(), None, None);
    rec.on_app_start(1, &st, Vec::new(), Vec::new(), None, None);
    rec.set_branch_head(Some("big:r1000".into())).unwrap();
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "big:r1000",
                "boundary_seq": 1000,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "Compacted 1000" },
                "pre_tokens": 5000,
                "post_tokens": 200,
                "freed_tokens": 4800
            }
        }),
        &st,
    );
    assert_eq!(rec.error(), None);
    rec.flush().unwrap();

    #[cfg(target_os = "linux")]
    if let (Some(before), Some(after)) = (rss_before_kib, current_vm_rss_kib()) {
        let delta_kib = after.saturating_sub(before);
        assert!(
            delta_kib < 128 * 1024,
            "VmRSS delta {delta_kib} KiB exceeded 128 MiB budget on 1,500-node inherited plugin_state tape"
        );
    }

    let raw = fs::read_to_string(&tape_path).unwrap();
    let last: serde_json::Value = serde_json::from_str(raw.lines().last().unwrap()).unwrap();
    assert_eq!(last["kind"], KIND_COMPACTION_CHECKPOINT);
    assert_eq!(last["output"]["system_checkpoint"]["provider_cache_uuid"], expected_uuid);
    assert_eq!(last["output"]["system_checkpoint"]["baseline_sections"]["mode"], "fast");
}

#[test]
fn resume_and_rewind_resolve_spilled_delta_blobs_and_fail_closed_on_missing_delta_blob() {
    let tmp = TempDir::new().unwrap();
    let (tape_path, mut rec) = open_test_recorder(&tmp, "spilled-deltas");
    let st = State { system_prompt: "Base.".into(), ..Default::default() };

    let pad = "Z".repeat(3000);
    let sys_ckpt = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), format!("sys-{pad}"))]),
        Vec::new(),
    );
    let expected_uuid = sys_ckpt.provider_cache_uuid.clone();
    let sc_id = rec.append_system_checkpoint(&sys_ckpt, &st).unwrap();
    rec.append_system_delta(
        &SystemDeltaRecord {
            record_id: "d_before".into(),
            parent_id: Some(sc_id.clone()),
            section_patches: BTreeMap::from([("env".into(), Some(format!("before-{pad}")))]),
            tool_patches: BTreeMap::new(),
        },
        &st,
    )
    .unwrap();
    let (_u1, _m1, _t1, done1) =
        record_turn(&mut rec, &st, 1, "Turn 1", ModelReply::default(), Vec::new(), Some("Ok 1"));
    rec.append_system_delta(
        &SystemDeltaRecord {
            record_id: "d_after".into(),
            parent_id: Some(done1.clone()),
            section_patches: BTreeMap::from([("env".into(), Some(format!("after-{pad}")))]),
            tool_patches: BTreeMap::new(),
        },
        &st,
    )
    .unwrap();
    let (_u2, _m2, _t2, done2) =
        record_turn(&mut rec, &st, 2, "Turn 2", ModelReply::default(), Vec::new(), Some("Ok 2"));
    rec.flush().unwrap();
    drop(rec);

    // Add a sibling branch with a missing delta `$blob` off `sc_id`.
    {
        use std::io::Write as _;
        let mut f = fs::File::options().append(true).open(&tape_path).unwrap();
        writeln!(
            f,
            "{}",
            json!({
                "id": "spilled-deltas:sibling_missing",
                "parent_id": sc_id,
                "seq": 50,
                "ts_ms": 50,
                "kind": impromptu_tape::KIND_SYSTEM_DELTA,
                "input": {},
                "output": {"$blob": "missing_sibling_blob_sha"},
                "duration_ms": 0,
                "plugin_state_delta": {}
            })
        )
        .unwrap();
    }

    // Reopen at `done2` (ignoring unselected sibling's missing delta blob) and compact at `done1`.
    let spec = Tape::append(&tape_path).parent_node(Some(done2.clone())).into_spec(false).unwrap();
    let mut reopened = TapeRecorder::new(spec, Vec::new(), None, None);
    reopened.on_app_start(1, &st, Vec::new(), Vec::new(), None, None);
    reopened.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": done1,
                "boundary_seq": 3,
                "strategy": "background",
                "summary_message": { "role": "user", "content": format!("Summary-{pad}") },
                "pre_tokens": 100,
                "post_tokens": 20,
                "freed_tokens": 80
            }
        }),
        &st,
    );
    assert_eq!(reopened.error(), None);
    let ckpt_id = reopened.active_head_id().unwrap().to_string();
    reopened.flush().unwrap();
    drop(reopened);

    // Verify all 3 delta kinds were spilled and a second reopen at `ckpt_id` resolves the spilled
    // `compaction.checkpoint` + keeps `d_after` pending (`*s > bord`).
    let lines: Vec<serde_json::Value> = fs::read_to_string(&tape_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let ckpt_line = lines.iter().find(|v| v["id"] == ckpt_id).unwrap();
    let ckpt_sha = ckpt_line["output"]["$blob"].as_str().expect("compaction checkpoint must spill");

    let spec2 = Tape::append(&tape_path).parent_node(Some(ckpt_id.clone())).into_spec(false).unwrap();
    let mut reopened2 = TapeRecorder::new(spec2, Vec::new(), None, None);
    reopened2.on_app_start(2, &st, Vec::new(), Vec::new(), None, None);
    reopened2.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": done2,
                "boundary_seq": 6,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "Second compaction" },
                "pre_tokens": 100,
                "post_tokens": 20,
                "freed_tokens": 80
            }
        }),
        &st,
    );
    assert_eq!(reopened2.error(), None);
    let ckpt2_id = reopened2.active_head_id().unwrap().to_string();
    reopened2.flush().unwrap();
    let ctx = reconstruct_model_context(&tape_path, Some(&ckpt2_id)).unwrap();
    assert_eq!(ctx.provider_cache_uuid, expected_uuid);
    assert_eq!(
        ctx.system_checkpoint.baseline_sections.get("env").map(String::as_str),
        Some(format!("after-{pad}").as_str()),
        "d_after must remain pending across spilled compaction checkpoint reload"
    );
    drop(reopened2);

    // Delete the spilled `compaction.checkpoint` blob on the selected branch -> must fail closed
    // (reset tracking cleanly so `compaction.done` rejects `done2` instead of keeping stale state).
    let blobs_root = tmp.path().join("blobs").join(format!("{ckpt_sha}.json"));
    fs::remove_file(&blobs_root).unwrap();

    let spec3 = Tape::append(&tape_path).parent_node(Some(ckpt_id)).into_spec(false).unwrap();
    let mut broken = TapeRecorder::new(spec3, Vec::new(), None, None);
    broken.on_app_start(3, &st, Vec::new(), Vec::new(), None, None);
    broken.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": done2,
                "boundary_seq": 6,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "Must fail closed" },
                "pre_tokens": 100,
                "post_tokens": 20,
                "freed_tokens": 80
            }
        }),
        &st,
    );
    assert!(
        broken.error().is_some(),
        "missing selected-branch delta blob must reset tracking cleanly and fail closed"
    );
}

#[test]
fn resume_and_rewind_match_branch_lineage_fork_header_and_error_reset() {
    let tmp = TempDir::new().unwrap();
    let st = State { system_prompt: "Base.".into(), ..Default::default() };

    let sc_root = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "root".into())]),
        Vec::new(),
    );
    let sc_branch_b = SystemCheckpointRecord::new(
        BTreeMap::from([("system".into(), "branch-b".into())]),
        Vec::new(),
    );
    let d_a = SystemDeltaRecord {
        record_id: "d_a".into(),
        parent_id: Some("f:a1".into()),
        section_patches: BTreeMap::from([("branch".into(), Some("A".into()))]),
        tool_patches: BTreeMap::new(),
    };
    let d_b = SystemDeltaRecord {
        record_id: "d_b".into(),
        parent_id: Some("f:b1".into()),
        section_patches: BTreeMap::from([("branch".into(), Some("B".into()))]),
        tool_patches: BTreeMap::new(),
    };

    // 1. Forked tape with `header.parent_node_id = "upstream:root"` referenced at BOTH `idx == 0`
    //    AND `idx != 0`, plus two sibling branches A (older `turn.done`) and B (newer `turn.done`)
    //    plus a trailing non-`turn.done` node on A to test default-tip selection.
    let forked_path = tmp.path().join("forked-branched.jsonl");
    let forked_lines = [
        json!({"header": {"session_id": "f", "branch_id": "main", "parent_node_id": "upstream:root"}}),
        json!({
            "id": "f:a1",
            "parent_id": "upstream:root",
            "seq": 1,
            "kind": impromptu_tape::KIND_SYSTEM_CHECKPOINT,
            "output": serde_json::to_value(&sc_root).unwrap()
        }),
        json!({
            "id": "f:a2",
            "parent_id": "f:a1",
            "seq": 2,
            "kind": impromptu_tape::KIND_SYSTEM_DELTA,
            "output": serde_json::to_value(&d_a).unwrap()
        }),
        json!({
            "id": "f:a_done",
            "parent_id": "f:a2",
            "seq": 3,
            "kind": "turn.done",
            "input": {"turn": 1, "steps": 1, "status": "completed"},
            "output": {"reply": "A"}
        }),
        // Sibling root at `idx == 3 != 0` referencing `header.parent_node_id`!
        json!({
            "id": "f:b1",
            "parent_id": "upstream:root",
            "seq": 4,
            "kind": impromptu_tape::KIND_SYSTEM_CHECKPOINT,
            "output": serde_json::to_value(&sc_branch_b).unwrap()
        }),
        json!({
            "id": "f:b2",
            "parent_id": "f:b1",
            "seq": 5,
            "kind": impromptu_tape::KIND_SYSTEM_DELTA,
            "output": serde_json::to_value(&d_b).unwrap()
        }),
        json!({
            "id": "f:b_done",
            "parent_id": "f:b2",
            "seq": 6,
            "kind": "turn.done",
            "input": {"turn": 2, "steps": 1, "status": "completed"},
            "output": {"reply": "B"}
        }),
        // Trailing non-`turn.done` node on branch A so the file tail is on A, while the last
        // `turn.done` with `id` is `f:b_done` on branch B.
        json!({
            "id": "f:a_tail",
            "parent_id": "f:a_done",
            "seq": 7,
            "kind": "event",
            "output": {"kind": "external", "payload": {"text": "trailing"}}
        }),
    ];
    fs::write(
        &forked_path,
        forked_lines.iter().map(serde_json::Value::to_string).collect::<Vec<_>>().join("\n") + "\n",
    )
    .unwrap();

    // Default-tip selection (`parent_node_id: None`) must pick `f:b_done` (last `turn.done` with
    // `id` on branched tape), NOT `f:a_tail`, and accept `f:b1`'s `header.parent_node_id` at
    // `idx != 0`.
    let spec_default = Tape::append(&forked_path).into_spec(false).unwrap();
    let mut rec = TapeRecorder::new(spec_default, Vec::new(), None, None);
    rec.on_app_start(1, &st, Vec::new(), Vec::new(), None, None);
    // `f:a_done` is NOT on branch B; `f:b_done` IS on branch B.
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "f:a_done",
                "boundary_seq": 3,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "wrong branch" },
                "pre_tokens": 10,
                "post_tokens": 5,
                "freed_tokens": 5
            }
        }),
        &st,
    );
    assert!(rec.error().is_some(), "default tip must select branch B, excluding f:a_done");

    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "f:b_done",
                "boundary_seq": 6,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "branch B summary" },
                "pre_tokens": 10,
                "post_tokens": 5,
                "freed_tokens": 5
            }
        }),
        &st,
    );
    assert_eq!(rec.error(), None);
    rec.flush().unwrap();
    let raw_b = fs::read_to_string(&forked_path).unwrap();
    let last_b: serde_json::Value = serde_json::from_str(raw_b.lines().last().unwrap()).unwrap();
    assert_eq!(last_b["output"]["system_checkpoint"]["baseline_sections"]["system"], "branch-b");
    assert_eq!(last_b["output"]["system_checkpoint"]["baseline_sections"]["branch"], "B");

    // Switching via `set_branch_head` to sibling branch A (`f:a_done`) must drop B's checkpoint
    // and delta and restore A's checkpoint + `d_a`.
    rec.set_branch_head(Some("f:a_done".into())).unwrap();
    rec.on_event(
        "compaction.done",
        json!({
            "checkpoint": {
                "boundary_record_id": "f:a_done",
                "boundary_seq": 3,
                "strategy": "background",
                "summary_message": { "role": "user", "content": "branch A summary" },
                "pre_tokens": 10,
                "post_tokens": 5,
                "freed_tokens": 5
            }
        }),
        &st,
    );
    assert_eq!(rec.error(), None);
    rec.flush().unwrap();
    let raw_a = fs::read_to_string(&forked_path).unwrap();
    let last_a: serde_json::Value = serde_json::from_str(raw_a.lines().last().unwrap()).unwrap();
    assert_eq!(last_a["output"]["system_checkpoint"]["baseline_sections"]["system"], "root");
    assert_eq!(last_a["output"]["system_checkpoint"]["baseline_sections"]["branch"], "A");

    // 2. Malformed JSON, missing `parent_id`, cycle in `parent_id`, and empty tape all reset
    //    tracking cleanly without panicking.
    let bad_cases: [(&str, String); 4] = [
        ("empty.jsonl", String::new()),
        (
            "malformed.jsonl",
            format!("{}\n{{not-json\n", json!({"header": {"session_id": "m"}})),
        ),
        (
            "missing-parent.jsonl",
            [
                json!({"header": {"session_id": "mp"}}),
                json!({"id": "mp:r1", "kind": "event", "output": {}}),
                json!({"id": "mp:r2", "parent_id": "mp:nonexistent", "kind": "event", "output": {}}),
            ]
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
                + "\n",
        ),
        (
            "cycle.jsonl",
            [
                json!({"header": {"session_id": "cy"}}),
                json!({"id": "cy:r1", "parent_id": "cy:r2", "kind": "event", "output": {}}),
                json!({"id": "cy:r2", "parent_id": "cy:r1", "kind": "event", "output": {}}),
            ]
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
                + "\n",
        ),
    ];

    for (name, contents) in bad_cases {
        let p = tmp.path().join(name);
        fs::write(&p, contents).unwrap();
        let spec = Tape::append(&p).into_spec(false).unwrap();
        let mut bad_rec = TapeRecorder::new(spec, Vec::new(), None, None);
        bad_rec.on_app_start(1, &st, Vec::new(), Vec::new(), None, None);
        // Either open failed (malformed JSON) or tracking was cleanly reset so compaction fails
        // closed on any node id.
        bad_rec.on_event(
            "compaction.done",
            json!({
                "checkpoint": {
                    "boundary_record_id": "mp:r2",
                    "boundary_seq": 2,
                    "strategy": "background",
                    "summary_message": { "role": "user", "content": "x" },
                    "pre_tokens": 10,
                    "post_tokens": 5,
                    "freed_tokens": 5
                }
            }),
            &st,
        );
        assert!(bad_rec.error().is_some(), "case {name} must reset tracking cleanly");
    }
}

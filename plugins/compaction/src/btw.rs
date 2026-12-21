//! Ephemeral read-only `/btw <question>` side-question builder and runner.

use crate::{
    compact_slice, msgs_bytes, sys_text, threshold_for, tok, CompactionConfig,
};
use impromptu_turn::{Message, Model, TurnState as State};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

const BTW_SYSTEM_DIRECTIVE: &str = "Answer the user's ephemeral /btw side-question concisely using only the existing conversation context above. Do not invoke tools, mutate state, or continue the main task.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwRequest {
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BtwPreparedRequest {
    pub question: String,
    pub system_prompt: String,
    pub messages: Vec<Message>,
    pub tools: Vec<Value>,
    pub model: Option<String>,
    pub snapshot_messages: usize,
    pub compacted_snapshot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwReply {
    pub question: String,
    pub answer: String,
    pub model: Option<String>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub snapshot_messages: usize,
    pub compacted_snapshot: bool,
}

/// Parses an ephemeral `/btw <question>` slash command. Returns `None` for non-`/btw` input,
/// `Some(Err(...))` for bare `/btw` without a question, and `Some(Ok(BtwRequest))` otherwise.
pub fn parse_btw_command(input: &str) -> Option<Result<BtwRequest, String>> {
    let trimmed = input.trim();
    let rest = trimmed.strip_prefix("/btw")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let question = rest.trim();
    if question.is_empty() {
        return Some(Err("/btw requires a question (usage: /btw <question>)".into()));
    }
    Some(Ok(BtwRequest {
        question: question.to_string(),
        max_context_tokens: None,
    }))
}

/// Builds a read-only, tool-free [`BtwPreparedRequest`] over an immutable snapshot of `st`
/// without mutating `State.messages`, `State.plugin_state`, or `.segments.jsonl`.
pub fn build_btw_model_request(
    st: &State,
    cfg: &CompactionConfig,
    req: &BtwRequest,
) -> Result<BtwPreparedRequest, String> {
    let question = req.question.trim();
    if question.is_empty() {
        return Err("/btw question must not be empty".into());
    }
    let mut eff_cfg = cfg.effective_for_state(st)?;
    eff_cfg.write_segments = false;
    if let Some(max_toks) = req.max_context_tokens {
        eff_cfg.threshold_tokens = Some(max_toks);
    }

    let sys_n = st.messages.iter().take_while(|m| m.role == "system").count();
    let base_sys = sys_text(&st.messages[..sys_n], &st.system_prompt);
    let ns = &st.messages[sys_n..];
    let b = base_sys.len() + msgs_bytes(ns);
    let eff_tok = tok(b).max(u32::from(b > 0));
    let thresh = threshold_for(&eff_cfg, &base_sys, &[]);

    let (snapshot, compacted_snapshot) = if thresh > 0 && eff_tok > thresh && !ns.is_empty() {
        let (after, freed, _) = compact_slice(base_sys.len(), ns, eff_tok, thresh, false, &eff_cfg);
        (after, freed > 0)
    } else {
        (ns.to_vec(), false)
    };

    let system_prompt = if base_sys.is_empty() {
        BTW_SYSTEM_DIRECTIVE.to_string()
    } else {
        format!("{base_sys}\n\n{BTW_SYSTEM_DIRECTIVE}")
    };
    let snapshot_messages = snapshot.len();
    let mut messages = Vec::with_capacity(snapshot.len() + 2);
    messages.push(Message {
        role: "system".into(),
        content: system_prompt.clone(),
        ..Default::default()
    });
    messages.extend(snapshot);
    messages.push(Message::user(question));

    Ok(BtwPreparedRequest {
        question: question.to_string(),
        system_prompt,
        messages,
        tools: Vec::new(),
        model: eff_cfg.model,
        snapshot_messages,
        compacted_snapshot,
    })
}

/// Executes an ephemeral `/btw` side-question against `model` with zero tools and zero state
/// mutation.
pub async fn run_btw(
    st: &State,
    cfg: &CompactionConfig,
    req: &BtwRequest,
    model: &dyn Model,
    cancel: CancellationToken,
) -> Result<BtwReply, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let prepared = build_btw_model_request(st, cfg, req)?;
    let mut sink = |_chunk: impromptu_turn::StreamChunk| {};
    let reply = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".into()),
        res = model.complete(&prepared.messages, &prepared.tools, &mut sink) => res?,
    };
    Ok(BtwReply {
        question: prepared.question,
        answer: reply.text,
        model: prepared.model,
        tokens_in: reply.meta.get("tokens_in").and_then(Value::as_u64).unwrap_or(0),
        tokens_out: reply.meta.get("tokens_out").and_then(Value::as_u64).unwrap_or(0),
        snapshot_messages: prepared.snapshot_messages,
        compacted_snapshot: prepared.compacted_snapshot,
    })
}

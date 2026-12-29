//! Claude Code `stream-json` stdin framing, `control_request`/`control_response` protocol codecs,
//! fail-closed `DoorClass` and scope classification, and typed turn failure mapping.

use crate::usage::{LiteralRedactor, ParsedRateLimit};
use impromptu_core::agent::wire::{
    AgentEvent, AgentUsageEvent, ContentBlock, DiffFileStatus, DiffFileSummary, DoorClass,
    HookPhase, InteractionDecision, InteractionRequest, InteractionVerdict, QuestionOption,
    QuestionPrompt, SteerInput, SubagentStatus, TurnFailureCode, TurnInput,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Hard ceiling on a single stdout NDJSON line (8 MiB); longer lines are drained and skipped.
pub const MAX_NDJSON_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum streamed `input_json_delta` bytes buffered for a single tool call block (1 MiB).
pub(crate) const MAX_STREAMED_TOOL_JSON_BYTES: usize = 1024 * 1024;
/// Maximum stderr tail retained per child process for crash diagnostics (32 KiB).
pub const MAX_STDERR_TAIL_BYTES: usize = 32 * 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum ControlRequestKind {
    CanUseTool {
        tool_name: String,
        door: DoorClass,
        scope: Option<String>,
        original_input: Value,
        permission_suggestions: Vec<Value>,
    },
    AskUserQuestion {
        original_input: Value,
        question_ids: Vec<String>,
    },
    Elicitation {
        server_name: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingControlRequest {
    pub interaction_id: String,
    pub request_id: String,
    pub kind: ControlRequestKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProtocolOutput {
    Event(AgentEvent),
    OpenInteraction {
        pending: PendingControlRequest,
        request: InteractionRequest,
    },
    CancelInteraction {
        request_id: String,
    },
    ImmediateStdin(String),
    ControlReply {
        request_id: String,
        ok: bool,
        payload: Value,
        error: Option<String>,
    },
    InitObserved {
        native_session_id: Option<String>,
        model: Option<String>,
        version: Option<String>,
        api_key_source: Option<String>,
    },
    CheckpointObserved {
        runtime_ref: String,
        files: Vec<String>,
    },
    RateLimitObserved(ParsedRateLimit),
    SecondaryUsage(AgentUsageEvent),
    Diagnostic(String),
}

pub(crate) fn to_ndjson_line(value: &Value) -> Result<String, String> {
    let mut line = serde_json::to_string(value).map_err(|e| format!("encode stream-json: {e}"))?;
    line.push('\n');
    Ok(line)
}

/// Encodes a user turn into a Claude Code `--input-format stream-json` NDJSON frame.
pub fn encode_user_message(native_session_id: &str, input: &TurnInput) -> Result<String, String> {
    let content = if input.attachments.is_empty() {
        Value::String(input.prompt.clone())
    } else {
        let mut blocks = Vec::with_capacity(1 + input.attachments.len());
        if !input.prompt.is_empty() {
            blocks.push(json!({ "type": "text", "text": input.prompt }));
        }
        for att in &input.attachments {
            match att {
                ContentBlock::Text { text } => {
                    blocks.push(json!({ "type": "text", "text": text }));
                }
                ContentBlock::FileRef { path, media_type } => {
                    let label = match media_type.as_deref() {
                        Some(mt) if !mt.is_empty() => format!("[attached file: {path} ({mt})]"),
                        _ => format!("[attached file: {path}]"),
                    };
                    blocks.push(json!({ "type": "text", "text": label }));
                }
                ContentBlock::BlobRef { sha256, media_type } => {
                    blocks.push(json!({
                        "type": "text",
                        "text": format!("[attached blob: sha256:{sha256} ({media_type})]")
                    }));
                }
            }
        }
        Value::Array(blocks)
    };
    to_ndjson_line(&json!({
        "type": "user",
        "session_id": native_session_id,
        "message": {
            "role": "user",
            "content": content,
        },
        "parent_tool_use_id": Value::Null,
    }))
}

/// Encodes a mid-turn steering prompt into a Claude Code `stream-json` user frame.
pub fn encode_steer_message(native_session_id: &str, input: &SteerInput) -> Result<String, String> {
    to_ndjson_line(&json!({
        "type": "user",
        "session_id": native_session_id,
        "message": {
            "role": "user",
            "content": input.prompt,
        },
        "parent_tool_use_id": Value::Null,
    }))
}

/// Encodes a soft turn interrupt `control_request` frame.
pub fn encode_control_interrupt(request_id: &str) -> Result<String, String> {
    to_ndjson_line(&json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "interrupt",
        },
    }))
}

/// Encodes a dynamic model switch `control_request` frame.
pub fn encode_control_set_model(request_id: &str, model: &str) -> Result<String, String> {
    to_ndjson_line(&json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "set_model",
            "model": model,
        },
    }))
}

/// Encodes a file-checkpoint rewind `control_request` frame (`rewind_files`).
pub fn encode_control_rewind_files(
    request_id: &str,
    user_message_id: &str,
) -> Result<String, String> {
    to_ndjson_line(&json!({
        "type": "control_request",
        "request_id": request_id,
        "request": {
            "subtype": "rewind_files",
            "user_message_id": user_message_id,
        },
    }))
}

pub(crate) fn encode_control_success(request_id: &str, response: Value) -> Result<String, String> {
    to_ndjson_line(&json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": response,
        },
    }))
}

pub fn encode_hook_callback_response(
    request_id: &str,
    allow_continue: bool,
    stop_reason: Option<&str>,
    redactor: &LiteralRedactor,
) -> Result<String, String> {
    let payload = if allow_continue {
        json!({ "continue": true })
    } else {
        json!({
            "continue": false,
            "stopReason": redactor.scrub_str(stop_reason.unwrap_or("stop hook circuit breaker")),
        })
    };
    encode_control_success(request_id, payload)
}

pub(crate) fn ensure_object_input(v: Value) -> Value {
    if v.is_object() {
        v
    } else {
        json!({})
    }
}

pub(crate) fn flatten_answers_map(answers: &BTreeMap<String, Vec<String>>) -> Value {
    let mut map = Map::with_capacity(answers.len());
    for (k, vals) in answers {
        map.insert(k.clone(), Value::String(vals.join(", ")));
    }
    Value::Object(map)
}

const EXACT_BASH_SCOPE_PREFIX: &str = "exact:";

const SHELL_LAUNCHER_HEADS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "ksh", "fish", "eval", "exec", "env", "sudo", "xargs", "nohup",
    "command", "builtin", "timeout",
];

/// Returns `true` when `cmd` contains shell chaining, piping, backgrounding, subshell,
/// substitution, redirection, or multi-line metacharacters that must never collapse to a
/// leading-token `AlwaysAllow` scope.
pub(crate) fn is_compound_bash_command(cmd: &str) -> bool {
    cmd.chars().any(|c| {
        matches!(
            c,
            ';' | '|' | '&' | '\n' | '\r' | '`' | '$' | '>' | '<' | '(' | ')'
        )
    })
}

fn has_recursive_force_rm(cmd: &str) -> bool {
    for seg in cmd.split([';', '|', '&', '\n', '\r', '(', ')', '`']) {
        let mut tokens = seg.split_whitespace().peekable();
        while let Some(tok) = tokens.peek().copied() {
            let base = tok.rsplit('/').next().unwrap_or(tok);
            if matches!(base, "sudo" | "env" | "command" | "nohup") || tok.contains('=') {
                tokens.next();
            } else {
                break;
            }
        }
        let Some(prog) = tokens.next() else {
            continue;
        };
        let prog_base = prog.rsplit('/').next().unwrap_or(prog);
        if prog_base != "rm" {
            continue;
        }
        let (mut has_rec, mut has_force) = (false, false);
        for arg in tokens {
            if arg == "--" {
                break;
            }
            if arg == "--recursive" {
                has_rec = true;
            } else if arg == "--force" {
                has_force = true;
            } else if let Some(flags) = arg.strip_prefix('-').filter(|f| !f.starts_with('-')) {
                if flags.bytes().any(|b| b == b'r' || b == b'R') {
                    has_rec = true;
                }
                if flags.bytes().any(|b| b == b'f') {
                    has_force = true;
                }
            }
        }
        if has_rec && has_force {
            return true;
        }
    }
    false
}

pub(crate) fn session_allow_permissions(
    tool_name: &str,
    scope: Option<&str>,
    suggestions: &[Value],
) -> Vec<Value> {
    let is_exact_bash =
        tool_name == "Bash" && scope.is_some_and(|s| s.starts_with(EXACT_BASH_SCOPE_PREFIX));
    if !is_exact_bash && !suggestions.is_empty() {
        return suggestions.to_vec();
    }
    let mut rule = Map::new();
    rule.insert("toolName".to_string(), Value::String(tool_name.to_string()));
    if let Some(sc) = scope.filter(|s| !s.is_empty()) {
        let rule_content = sc.strip_prefix(EXACT_BASH_SCOPE_PREFIX).unwrap_or(sc);
        rule.insert(
            "ruleContent".to_string(),
            Value::String(rule_content.to_string()),
        );
    }
    vec![json!({
        "type": "addRules",
        "rules": [Value::Object(rule)],
        "behavior": "allow",
        "destination": "session",
    })]
}

/// Encodes an [`InteractionDecision`] into a Claude Code `control_response` NDJSON frame.
/// Unapproved verdicts (`Deny`, `Decline`, `Cancel`, `Timeout`) always fail closed.
pub fn encode_control_response(
    pending: &PendingControlRequest,
    decision: &InteractionDecision,
    redactor: &LiteralRedactor,
) -> Result<String, String> {
    let default_deny = match decision.verdict {
        InteractionVerdict::Cancel => "Interaction cancelled",
        InteractionVerdict::Timeout => "Interaction timed out",
        InteractionVerdict::Decline => "Interaction declined",
        _ => "Permission denied by user",
    };
    let deny_msg = redactor.scrub_str(decision.reason.as_deref().unwrap_or(default_deny));
    let is_interrupt = matches!(decision.verdict, InteractionVerdict::Cancel);

    let body = match &pending.kind {
        ControlRequestKind::CanUseTool {
            tool_name,
            door,
            scope,
            original_input,
            permission_suggestions,
        } => match decision.verdict {
            InteractionVerdict::AllowOnce | InteractionVerdict::Accept => {
                let updated = ensure_object_input(
                    decision
                        .updated_input
                        .clone()
                        .unwrap_or_else(|| original_input.clone()),
                );
                json!({
                    "behavior": "allow",
                    "updatedInput": updated,
                })
            }
            InteractionVerdict::AlwaysAllow => {
                let updated = ensure_object_input(
                    decision
                        .updated_input
                        .clone()
                        .unwrap_or_else(|| original_input.clone()),
                );
                // `DoorClass::OneWay` actions never receive sticky session allow rules.
                if *door == DoorClass::OneWay {
                    json!({
                        "behavior": "allow",
                        "updatedInput": updated,
                    })
                } else {
                    let perms = session_allow_permissions(
                        tool_name,
                        scope.as_deref(),
                        permission_suggestions,
                    );
                    json!({
                        "behavior": "allow",
                        "updatedInput": updated,
                        "updatedPermissions": perms,
                    })
                }
            }
            InteractionVerdict::Answer => {
                let mut updated = ensure_object_input(
                    decision
                        .updated_input
                        .clone()
                        .unwrap_or_else(|| original_input.clone()),
                );
                if !decision.answers.is_empty() {
                    if let Some(obj) = updated.as_object_mut() {
                        obj.insert(
                            "answers".to_string(),
                            flatten_answers_map(&decision.answers),
                        );
                    }
                }
                json!({
                    "behavior": "allow",
                    "updatedInput": updated,
                })
            }
            InteractionVerdict::Deny
            | InteractionVerdict::Decline
            | InteractionVerdict::Cancel
            | InteractionVerdict::Timeout => json!({
                "behavior": "deny",
                "message": deny_msg,
                "interrupt": is_interrupt,
            }),
        },
        ControlRequestKind::AskUserQuestion { original_input, .. } => match decision.verdict {
            InteractionVerdict::Answer
            | InteractionVerdict::AllowOnce
            | InteractionVerdict::AlwaysAllow
            | InteractionVerdict::Accept => {
                let mut updated = ensure_object_input(
                    decision
                        .updated_input
                        .clone()
                        .unwrap_or_else(|| original_input.clone()),
                );
                if !decision.answers.is_empty() {
                    if let Some(obj) = updated.as_object_mut() {
                        obj.insert(
                            "answers".to_string(),
                            flatten_answers_map(&decision.answers),
                        );
                    }
                } else if let Some(content) = &decision.content {
                    if let Some(obj) = updated.as_object_mut() {
                        obj.entry("answers".to_string())
                            .or_insert_with(|| content.clone());
                    }
                }
                json!({
                    "behavior": "allow",
                    "updatedInput": updated,
                })
            }
            InteractionVerdict::Deny
            | InteractionVerdict::Decline
            | InteractionVerdict::Cancel
            | InteractionVerdict::Timeout => json!({
                "behavior": "deny",
                "message": deny_msg,
                "interrupt": is_interrupt,
            }),
        },
        ControlRequestKind::Elicitation { .. } => match decision.verdict {
            InteractionVerdict::Accept
            | InteractionVerdict::AllowOnce
            | InteractionVerdict::AlwaysAllow => {
                let content = decision
                    .content
                    .clone()
                    .or_else(|| decision.updated_input.clone())
                    .unwrap_or_else(|| json!({}));
                json!({
                    "action": "accept",
                    "content": content,
                })
            }
            InteractionVerdict::Answer => {
                let content = decision
                    .content
                    .clone()
                    .unwrap_or_else(|| flatten_answers_map(&decision.answers));
                json!({
                    "action": "accept",
                    "content": content,
                })
            }
            InteractionVerdict::Decline => json!({ "action": "decline" }),
            InteractionVerdict::Cancel | InteractionVerdict::Deny | InteractionVerdict::Timeout => {
                json!({ "action": "cancel" })
            }
        },
    };

    encode_control_success(&pending.request_id, body)
}

const ONE_WAY_BASH_PATTERNS: &[&str] = &[
    "rm -rf",
    "rm -fr",
    "git push",
    "git reset --hard",
    "git clean -f",
    "sudo ",
    "mkfs",
    "dd if=",
    "shutdown",
    "reboot",
    "kubectl delete",
    "terraform destroy",
    "drop table",
    "drop database",
];

/// Classifies Claude Code built-in and MCP tools into Impromptu [`DoorClass`] tiers.
pub fn classify_claude_tool_door(tool_name: &str, input: Option<&Value>) -> DoorClass {
    let trimmed = tool_name.trim();
    match trimmed {
        "Read"
        | "Glob"
        | "Grep"
        | "LS"
        | "WebSearch"
        | "WebFetch"
        | "TodoRead"
        | "TaskList"
        | "TaskGet"
        | "TaskOutput"
        | "ToolSearch"
        | "ListMcpResourcesTool"
        | "ReadMcpResourceTool"
        | "AskUserQuestion"
        | "EnterPlanMode"
        | "ExitPlanMode" => DoorClass::Read,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "TodoWrite" | "Task" | "Agent"
        | "TaskCreate" | "TaskUpdate" | "Skill" | "EnterWorktree" | "ExitWorktree"
        | "CronCreate" | "CronDelete" | "CronList" | "ScheduleWakeup" => DoorClass::TwoWay,
        "Bash" => {
            let raw_cmd = input
                .and_then(|v| v.get("command"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let cmd = raw_cmd.to_ascii_lowercase();
            if ONE_WAY_BASH_PATTERNS.iter().any(|p| cmd.contains(p))
                || has_recursive_force_rm(raw_cmd)
            {
                DoorClass::OneWay
            } else {
                DoorClass::TwoWay
            }
        }
        other => {
            let lower = other.to_ascii_lowercase();
            if lower.contains("delete")
                || lower.contains("destroy")
                || lower.contains("publish")
                || lower.contains("deploy")
                || lower.contains("submit")
            {
                DoorClass::OneWay
            } else {
                DoorClass::TwoWay
            }
        }
    }
}

pub(crate) fn is_file_edit_tool(tool_name: &str) -> bool {
    matches!(tool_name, "Edit" | "MultiEdit" | "Write" | "NotebookEdit")
}

pub(crate) fn is_subagent_tool(tool_name: &str) -> bool {
    matches!(tool_name, "Task" | "Agent")
}

pub(crate) fn extract_tool_scope(
    tool_name: &str,
    input: &Value,
    blocked_path: Option<&str>,
) -> Option<String> {
    if tool_name == "Bash" {
        if let Some(raw_cmd) = input
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let head = raw_cmd.split_whitespace().next().unwrap_or(raw_cmd);
            let head_base = head.rsplit('/').next().unwrap_or(head);
            // Never collapse compound/chained/subshell/redirected commands or shell-wrapper
            // launchers to a bare leading token (`echo`, `git`, `bash`, ...), preventing an
            // `AlwaysAllow` on `echo ok` or `git status` from auto-approving `echo ok && ...`.
            let is_find_action = head_base.eq_ignore_ascii_case("find")
                && raw_cmd.split_whitespace().any(|t| {
                    matches!(
                        t,
                        "-exec" | "-execdir" | "-ok" | "-okdir" | "-delete" | "-fprint"
                    )
                });
            let is_script_interpreter = head_base.to_ascii_lowercase().starts_with("python")
                || matches!(
                    head_base.to_ascii_lowercase().as_str(),
                    "node" | "deno" | "bun" | "perl" | "ruby" | "php" | "lua" | "awk" | "gawk"
                );
            if head.contains('=')
                || is_compound_bash_command(raw_cmd)
                || is_find_action
                || is_script_interpreter
                || SHELL_LAUNCHER_HEADS
                    .iter()
                    .any(|h| head_base.eq_ignore_ascii_case(h))
            {
                return Some(format!("{EXACT_BASH_SCOPE_PREFIX}{raw_cmd}"));
            }
            return Some(head.to_string());
        }
    }
    if let Some(bp) = blocked_path.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(bp.to_string());
    }
    if let Some(fp) = input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))
        .or_else(|| input.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(fp.to_string());
    }
    None
}

pub(crate) fn parse_questions(input: &Value, redactor: &LiteralRedactor) -> Vec<QuestionPrompt> {
    let Some(arr) = input.get("questions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for (idx, q) in arr.iter().enumerate() {
        let Some(qobj) = q.as_object() else {
            continue;
        };
        let prompt_raw = qobj
            .get("question")
            .or_else(|| qobj.get("prompt"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(prompt_raw) = prompt_raw else {
            continue;
        };
        let id = qobj
            .get("id")
            .or_else(|| qobj.get("header"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("q{}", idx + 1));
        let options = qobj
            .get("options")
            .and_then(Value::as_array)
            .map(|opts| {
                opts.iter()
                    .enumerate()
                    .filter_map(|(oi, ov)| {
                        let o = ov.as_object()?;
                        let label = o.get("label").and_then(Value::as_str)?.trim();
                        if label.is_empty() {
                            return None;
                        }
                        let oid = o
                            .get("id")
                            .or_else(|| o.get("value"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .unwrap_or_else(|| format!("opt{}", oi + 1));
                        let description = o
                            .get("description")
                            .and_then(Value::as_str)
                            .map(|d| redactor.scrub_str(d));
                        Some(QuestionOption {
                            id: oid,
                            label: redactor.scrub_str(label),
                            description,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let multi_select = qobj
            .get("multiSelect")
            .or_else(|| qobj.get("multi_select"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let allow_free_text = qobj
            .get("allow_free_text")
            .or_else(|| qobj.get("allowFreeText"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        out.push(QuestionPrompt {
            id,
            prompt: redactor.scrub_str(prompt_raw),
            options,
            multi_select,
            allow_free_text,
        });
    }
    out
}

pub(crate) fn count_nonempty_lines(s: &str) -> u32 {
    if s.is_empty() {
        0
    } else {
        s.lines().count().max(1) as u32
    }
}

pub(crate) fn build_diff_from_tool(
    tool_name: &str,
    input: Option<&Value>,
    tool_use_result: Option<&Value>,
    redactor: &LiteralRedactor,
) -> Option<(Vec<DiffFileSummary>, Option<String>)> {
    let path = tool_use_result
        .and_then(|r| r.get("filePath").or_else(|| r.get("file_path")))
        .or_else(|| {
            input.and_then(|i| {
                i.get("file_path")
                    .or_else(|| i.get("notebook_path"))
                    .or_else(|| i.get("path"))
            })
        })
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let clean_path = redactor.scrub_str(path);

    let status = match tool_use_result
        .and_then(|r| r.get("type"))
        .and_then(Value::as_str)
    {
        Some("create" | "created" | "added") => DiffFileStatus::Added,
        Some("delete" | "deleted" | "removed") => DiffFileStatus::Deleted,
        Some("rename" | "renamed") => DiffFileStatus::Renamed,
        _ => DiffFileStatus::Modified,
    };

    // Prefer structuredPatch hunks emitted by Claude Code when present.
    if let Some(hunks) = tool_use_result
        .and_then(|r| {
            r.get("structuredPatch")
                .or_else(|| r.get("structured_patch"))
        })
        .and_then(Value::as_array)
        .filter(|h| !h.is_empty())
    {
        let mut additions = 0u32;
        let mut deletions = 0u32;
        let mut patch = format!("--- a/{clean_path}\n+++ b/{clean_path}\n");
        for hunk in hunks {
            let old_s = hunk.get("oldStart").and_then(Value::as_u64).unwrap_or(1);
            let old_l = hunk.get("oldLines").and_then(Value::as_u64).unwrap_or(0);
            let new_s = hunk.get("newStart").and_then(Value::as_u64).unwrap_or(1);
            let new_l = hunk.get("newLines").and_then(Value::as_u64).unwrap_or(0);
            patch.push_str(&format!("@@ -{old_s},{old_l} +{new_s},{new_l} @@\n"));
            if let Some(lines) = hunk.get("lines").and_then(Value::as_array) {
                for lv in lines {
                    if let Some(ls) = lv.as_str() {
                        if ls.starts_with('+') {
                            additions = additions.saturating_add(1);
                        } else if ls.starts_with('-') {
                            deletions = deletions.saturating_add(1);
                        }
                        patch.push_str(&redactor.scrub_str(ls));
                        patch.push('\n');
                    }
                }
            }
        }
        return Some((
            vec![DiffFileSummary {
                path: clean_path,
                status,
                additions,
                deletions,
            }],
            Some(patch),
        ));
    }

    match tool_name {
        "Edit" => {
            let old_s = input
                .and_then(|i| i.get("old_string"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let new_s = input
                .and_then(|i| i.get("new_string"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let deletions = count_nonempty_lines(old_s);
            let additions = count_nonempty_lines(new_s);
            let unified = if !old_s.is_empty() || !new_s.is_empty() {
                let mut p = format!(
                    "--- a/{clean_path}\n+++ b/{clean_path}\n@@ -1,{deletions} +1,{additions} @@\n"
                );
                for l in old_s.lines() {
                    p.push('-');
                    p.push_str(&redactor.scrub_str(l));
                    p.push('\n');
                }
                for l in new_s.lines() {
                    p.push('+');
                    p.push_str(&redactor.scrub_str(l));
                    p.push('\n');
                }
                Some(p)
            } else {
                None
            };
            Some((
                vec![DiffFileSummary {
                    path: clean_path,
                    status,
                    additions,
                    deletions,
                }],
                unified,
            ))
        }
        "MultiEdit" => {
            let edits = input.and_then(|i| i.get("edits")).and_then(Value::as_array);
            let (mut additions, mut deletions) = (0u32, 0u32);
            if let Some(arr) = edits {
                for e in arr {
                    deletions = deletions.saturating_add(count_nonempty_lines(
                        e.get("old_string").and_then(Value::as_str).unwrap_or(""),
                    ));
                    additions = additions.saturating_add(count_nonempty_lines(
                        e.get("new_string").and_then(Value::as_str).unwrap_or(""),
                    ));
                }
            }
            Some((
                vec![DiffFileSummary {
                    path: clean_path,
                    status,
                    additions,
                    deletions,
                }],
                None,
            ))
        }
        "Write" | "NotebookEdit" => {
            let content = input
                .and_then(|i| i.get("content").or_else(|| i.get("new_source")))
                .and_then(Value::as_str)
                .unwrap_or("");
            let additions = count_nonempty_lines(content);
            Some((
                vec![DiffFileSummary {
                    path: clean_path,
                    status,
                    additions,
                    deletions: 0,
                }],
                None,
            ))
        }
        _ => None,
    }
}

pub fn classify_failure_code(
    subtype: Option<&str>,
    assistant_error: Option<&str>,
    message: &str,
    rate_limited: bool,
) -> TurnFailureCode {
    if rate_limited {
        return TurnFailureCode::QuotaBlocked;
    }
    let st = subtype.unwrap_or("").to_ascii_lowercase();
    let ae = assistant_error.unwrap_or("").to_ascii_lowercase();
    let lower = message.to_ascii_lowercase();

    if ae.contains("auth")
        || st.contains("auth")
        || lower.contains("authentication_failed")
        || lower.contains("authentication failed")
        || lower.contains("invalid api key")
        || lower.contains("invalid x-api-key")
        || lower.contains("not logged in")
        || lower.contains("please run `claude auth login`")
        || lower.contains("please run /login")
        || lower.contains("oauth token has expired")
        || lower.contains("http 401")
        || lower.contains("status 401")
    {
        return TurnFailureCode::AuthRequired;
    }
    if ae.contains("billing")
        || st == "error_max_budget_usd"
        || lower.contains("credit balance is too low")
        || lower.contains("billing_error")
        || lower.contains("insufficient credits")
        || lower.contains("exceeded max budget")
    {
        return TurnFailureCode::BillingExhausted;
    }
    if ae.contains("rate_limit")
        || st.contains("rate_limit")
        || lower.contains("rate_limit")
        || lower.contains("rate limit")
        || lower.contains("usage limit")
        || lower.contains("quota exceeded")
        || lower.contains("429")
    {
        return TurnFailureCode::QuotaBlocked;
    }
    if lower.contains("one_way_denied") || lower.contains("one-way door denied") {
        return TurnFailureCode::OneWayDenied;
    }
    if lower.contains("prompt is too long")
        || lower.contains("context_length_exceeded")
        || lower.contains("context window exceeded")
    {
        return TurnFailureCode::ContextOverflow;
    }
    if st.contains("timeout") || lower.contains("timed out") {
        return TurnFailureCode::Timeout;
    }
    TurnFailureCode::RuntimeError
}

pub(crate) fn parse_hook_phase(subtype: &str, obj: &Map<String, Value>) -> (HookPhase, bool) {
    let blocked = obj
        .get("blocked")
        .and_then(Value::as_bool)
        .or_else(|| {
            obj.get("outcome")
                .and_then(Value::as_str)
                .map(|o| matches!(o, "block" | "blocked" | "deny" | "denied"))
        })
        .or_else(|| obj.get("exit_code").and_then(Value::as_i64).map(|c| c == 2))
        .unwrap_or(false);
    let failed = matches!(subtype, "hook_failed" | "failed" | "error")
        || obj
            .get("outcome")
            .and_then(Value::as_str)
            .is_some_and(|o| matches!(o, "error" | "failed"))
        || obj
            .get("exit_code")
            .and_then(Value::as_i64)
            .is_some_and(|c| c != 0 && c != 2);
    let phase = if matches!(subtype, "hook_started" | "hook_progress" | "started") {
        HookPhase::Started
    } else if failed {
        HookPhase::Failed
    } else {
        HookPhase::Completed
    };
    (phase, blocked)
}

pub(crate) fn parse_subagent_status(raw: &str) -> SubagentStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "spawned" | "started" | "task_started" | "subagent_started" | "created" => {
            SubagentStatus::Spawned
        }
        "running" | "in_progress" | "progress" | "task_progress" | "active" => {
            SubagentStatus::Running
        }
        "completed" | "done" | "success" | "succeeded" | "stopped" | "subagent_completed"
        | "subagent_stopped" => SubagentStatus::Completed,
        "failed" | "error" | "errored" => SubagentStatus::Failed,
        "cancelled" | "canceled" | "killed" | "interrupted" => SubagentStatus::Cancelled,
        _ => SubagentStatus::Running,
    }
}

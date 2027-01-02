//! Pure canonical `decision:v1` Store wire mapping for [`InteractionRequest`] and
//! [`InteractionDecision`] (zero sibling plugin dependencies; mirrors the contract
//! enforced by `packages/services::decision` and `InboxResponseValidator`).

use crate::inbox_broker::{
    validate_decision, InteractionContext, INBOX_ATTENTION_DECISION, INBOX_KIND_INPUT_REQUEST,
    INBOX_KIND_TOOL_ACCESS_REQUEST, INBOX_NODE_KIND,
};
use crate::wire::{
    DoorClass, ElicitationMode, InteractionDecision, InteractionPayload, InteractionRequest,
    InteractionVerdict, QuestionPrompt,
};
use impromptu_core::redact::{redact_json, redact_secrets};
use impromptu_core::state::{
    is_human_principal, next_numbered_id, normalize_tags, CommitOp, Handle, Node, NodeQuery,
    Precondition, StoreBackend, StoreBackendExt,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub const INBOX_KIND_DECISION_REQUEST: &str = "decision_request";
pub const DECISION_NODE_TAG: &str = "decision:v1";
pub const DECISION_PACKET_FIELD: &str = "decision_packet";
pub const DECISION_STATUS_FIELD: &str = "decision_status";

pub(crate) const DECISION_STATUS_OPEN: &str = "open";
pub(crate) const DECISION_STATUS_ANSWERED: &str = "answered";
pub(crate) const DECISION_STATUS_RESOLVED: &str = "resolved";
pub(crate) const DECISION_STATUS_SUPERSEDED: &str = "superseded";
pub(crate) const DECISION_STATUS_CANCELLED: &str = "cancelled";

pub(crate) const INBOX_STATUS_PENDING: &str = "pending";
pub(crate) const INBOX_STATUS_RESPONDED: &str = "responded";
pub(crate) const INBOX_STATUS_CANCELLED: &str = "cancelled";

pub(crate) const EVENT_DECISION_REQUESTED: &str = "decision.requested";
pub(crate) const EVENT_DECISION_ANSWERED: &str = "decision.answered";
pub(crate) const EVENT_DECISION_RESOLVED: &str = "decision.resolved";
pub(crate) const EVENT_DECISION_APPLIED: &str = "decision.applied";
pub(crate) const EVENT_DECISION_CLOSED: &str = "decision.closed";

pub(crate) const OPT_ALLOW_ONCE: &str = "allow_once";
pub(crate) const OPT_ALWAYS_ALLOW: &str = "always_allow";
pub(crate) const OPT_DENY: &str = "deny";
pub(crate) const OPT_ACCEPT: &str = "accept";
pub(crate) const OPT_DECLINE: &str = "decline";

const DOOR_TWO_WAY: &str = "two_way";
const DOOR_ONE_WAY: &str = "one_way";

#[derive(Debug, Clone, PartialEq, Eq)]
struct MappedOption {
    id: String,
    raw_value: String,
    label: String,
    summary: Option<String>,
    door: &'static str,
}

impl MappedOption {
    fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("id".into(), Value::String(self.id.clone()));
        obj.insert("label".into(), Value::String(self.label.clone()));
        if let Some(ref summary) = self.summary {
            obj.insert("summary".into(), Value::String(summary.clone()));
        }
        obj.insert("door".into(), Value::String(self.door.into()));
        Value::Object(obj)
    }
}

#[derive(Debug, Clone)]
struct ChoiceProp {
    key: String,
    is_array: bool,
    title: Option<String>,
    description: Option<String>,
    options: Vec<MappedOption>,
    recommended_option_id: Option<String>,
}

#[derive(Debug, Clone)]
struct TextProp {
    key: String,
    title: Option<String>,
    description: Option<String>,
}

#[derive(Debug, Clone)]
enum ElicitationFormShape {
    /// Single choice property (`oneOf`/`enum` or array `items.anyOf`/`enum`) with an
    /// optional companion free-text write-in string property and no other required keys.
    Choice {
        choice: ChoiceProp,
        write_in_key: Option<String>,
    },
    /// Single unconstrained string property and no other required keys.
    SingleText(TextProp),
    /// No schema or empty object schema with no required keys.
    Open { has_schema: bool },
    /// Multi-field or non-string form schema; accepts valid JSON objects or declines with guidance.
    General,
}

/// Built canonical `decision:v1` fields ready to embed into an `inbox` node body.
pub(crate) struct BuiltDecisionSpec {
    pub(crate) blocked_kind: &'static str,
    pub(crate) interaction_kind: &'static str,
    pub(crate) decision_kind: &'static str,
    pub(crate) headline: String,
    pub(crate) context: String,
    pub(crate) packet: Value,
    pub(crate) options: Option<Value>,
}

/// Canonical answer fields written on `open | clarifying -> answered`.
pub(crate) struct EncodedDecisionAnswer {
    pub(crate) chosen_option_id: Option<String>,
    pub(crate) answer_text: Option<String>,
    pub(crate) legacy_answer: String,
}

pub(crate) fn is_canonical_decision_body(body: &Value) -> bool {
    body.get("inbox_kind")
        .and_then(Value::as_str)
        .is_some_and(|k| k.trim().eq_ignore_ascii_case(INBOX_KIND_DECISION_REQUEST))
        && body.get(DECISION_PACKET_FIELD).is_some_and(Value::is_object)
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn redacted_non_empty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(redact_secrets)
        .and_then(|s| non_empty_trimmed(Some(&s)))
}

fn is_uuid_token(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() == 32 {
        return b.iter().all(u8::is_ascii_hexdigit);
    }
    b.len() == 36
        && b.iter().enumerate().all(|(i, ch)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *ch == b'-'
            } else {
                ch.is_ascii_hexdigit()
            }
        })
}

fn is_epoch_ts_token(s: &str) -> bool {
    let mut parts = s.split('-');
    let Some(first) = parts.next() else {
        return false;
    };
    first.len() >= 10
        && first.bytes().all(|b| b.is_ascii_digit())
        && parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn find_raw_machine_id(text: &str) -> Option<&str> {
    for raw in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_')) {
        let tok = raw.trim_matches('-');
        if tok.len() > 4 && tok[..4].eq_ignore_ascii_case("msg-") {
            let rest = &tok[4..];
            if is_uuid_token(rest) || is_epoch_ts_token(rest) {
                return Some(tok);
            }
        } else if tok.len() > 5
            && tok[..5].eq_ignore_ascii_case("node-")
            && is_epoch_ts_token(&tok[5..])
        {
            return Some(tok);
        }
    }
    None
}

fn collapse_controls(s: &str) -> String {
    s.split(char::is_control)
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Flattens control characters (required by `validate_non_empty` on `decision_packet`
/// `headline`/`context`) and replaces raw `msg-<uuid>` / `msg-<ts>` / `node-<ts>` tokens in
/// already-redacted prose so `InboxResponseValidator` accepts real multi-line agent prompts,
/// preserving the original redacted text in `displaced` for `technical_details`.
fn sanitize_prose(
    label: &str,
    text: &str,
    fallback: &str,
    first_line_only: bool,
    displaced: &mut Vec<String>,
) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return fallback.to_string();
    }
    let has_ctrl = trimmed.chars().any(char::is_control);
    let has_machine_id = find_raw_machine_id(trimmed).is_some();
    if !has_ctrl && !has_machine_id {
        return trimmed.to_string();
    }
    displaced.push(format!("Original {label}: {trimmed}"));
    let mut out = if has_ctrl {
        if first_line_only {
            trimmed
                .lines()
                .map(collapse_controls)
                .find(|line| !line.is_empty())
                .unwrap_or_default()
        } else {
            collapse_controls(trimmed)
        }
    } else {
        trimmed.to_string()
    };
    while let Some(tok) = find_raw_machine_id(&out).map(str::to_string) {
        let placeholder = if tok.len() > 4 && tok[..4].eq_ignore_ascii_case("msg-") {
            "[message]"
        } else {
            "[node]"
        };
        out = out.replace(&tok, placeholder);
    }
    impromptu_core::state::validate_non_empty(label, &out)
        .unwrap_or(fallback)
        .to_string()
}

fn is_safe_http_url(url: &str) -> bool {
    let compact: String = url
        .chars()
        .filter(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    compact.starts_with("https://") || compact.starts_with("http://")
}

fn build_unique_options(
    raw_items: impl IntoIterator<Item = (String, String, Option<String>)>,
) -> Vec<MappedOption> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (idx, (raw_value, raw_label, raw_summary)) in raw_items.into_iter().enumerate() {
        let redacted_id = redact_secrets(raw_value.trim());
        let candidate = redacted_id.trim();
        let id = if !candidate.is_empty() && !seen.contains(candidate) {
            candidate.to_string()
        } else {
            let mut n = idx;
            loop {
                let gen = format!("opt_{n}");
                if !seen.contains(&gen) {
                    break gen;
                }
                n += 1;
            }
        };
        seen.insert(id.clone());
        let label = redacted_non_empty(Some(&raw_label)).unwrap_or_else(|| id.clone());
        let summary = redacted_non_empty(raw_summary.as_deref());
        out.push(MappedOption {
            id,
            raw_value,
            label,
            summary,
            door: DOOR_TWO_WAY,
        });
    }
    out
}

fn permission_options(tool_name: &str, door: DoorClass, scope: Option<&str>) -> Vec<MappedOption> {
    let safe_tool = redact_secrets(tool_name.trim());
    let mut opts = vec![MappedOption {
        id: OPT_ALLOW_ONCE.into(),
        raw_value: OPT_ALLOW_ONCE.into(),
        label: "Allow once".into(),
        summary: Some(format!("Approve this single call to '{safe_tool}'.")),
        door: if door == DoorClass::OneWay {
            DOOR_ONE_WAY
        } else {
            DOOR_TWO_WAY
        },
    }];
    if door != DoorClass::OneWay {
        let summary = match redacted_non_empty(scope) {
            Some(sc) => format!("Approve '{safe_tool}' (scope: {sc}) for this session."),
            None => format!("Approve '{safe_tool}' for the rest of this session."),
        };
        opts.push(MappedOption {
            id: OPT_ALWAYS_ALLOW.into(),
            raw_value: OPT_ALWAYS_ALLOW.into(),
            label: "Always allow".into(),
            summary: Some(summary),
            door: DOOR_TWO_WAY,
        });
    }
    opts.push(MappedOption {
        id: OPT_DENY.into(),
        raw_value: OPT_DENY.into(),
        label: "Deny".into(),
        summary: Some("Reject this tool call.".into()),
        door: DOOR_TWO_WAY,
    });
    opts
}

fn question_options(q: &QuestionPrompt) -> Vec<MappedOption> {
    build_unique_options(
        q.options
            .iter()
            .map(|o| (o.id.clone(), o.label.clone(), o.description.clone())),
    )
}

fn extract_schema_enum_items(obj: &Map<String, Value>) -> Vec<(String, String, Option<String>)> {
    for key in ["oneOf", "anyOf"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            let mut items = Vec::with_capacity(arr.len());
            let mut all_const_strings = !arr.is_empty();
            for entry in arr {
                let Some(eo) = entry.as_object() else {
                    all_const_strings = false;
                    break;
                };
                let Some(c) = eo.get("const").and_then(Value::as_str) else {
                    all_const_strings = false;
                    break;
                };
                let label = eo
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(c)
                    .to_string();
                let desc = eo
                    .get("description")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                items.push((c.to_string(), label, desc));
            }
            if all_const_strings {
                return items;
            }
        }
    }
    if let Some(arr) = obj.get("enum").and_then(Value::as_array) {
        if !arr.is_empty() && arr.iter().all(Value::is_string) {
            let names = obj.get("enumNames").and_then(Value::as_array);
            return arr
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let s = v.as_str()?;
                    let label = names
                        .and_then(|ns| ns.get(i))
                        .and_then(Value::as_str)
                        .unwrap_or(s);
                    Some((s.to_string(), label.to_string(), None))
                })
                .collect();
        }
    }
    Vec::new()
}

fn classify_elicitation_form(requested_schema: Option<&Value>) -> ElicitationFormShape {
    let Some(schema) = requested_schema else {
        return ElicitationFormShape::Open { has_schema: false };
    };
    let Some(obj) = schema.as_object() else {
        return ElicitationFormShape::General;
    };
    let required: BTreeSet<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = obj
        .get("properties")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    else {
        return if required.is_empty() {
            ElicitationFormShape::Open { has_schema: true }
        } else {
            ElicitationFormShape::General
        };
    };

    let mut choices = Vec::new();
    let mut free_texts = Vec::new();
    for (key, prop_val) in props {
        let Some(prop) = prop_val.as_object() else {
            continue;
        };
        let ty = prop.get("type").and_then(Value::as_str);
        let title = redacted_non_empty(prop.get("title").and_then(Value::as_str));
        let description = redacted_non_empty(prop.get("description").and_then(Value::as_str));
        if matches!(ty, Some("string") | None) {
            let items = extract_schema_enum_items(prop);
            if !items.is_empty() {
                let options = build_unique_options(items);
                let recommended_option_id = prop
                    .get("default")
                    .and_then(Value::as_str)
                    .and_then(|def| options.iter().find(|o| o.raw_value == def))
                    .map(|o| o.id.clone());
                choices.push(ChoiceProp {
                    key: key.clone(),
                    is_array: false,
                    title,
                    description,
                    options,
                    recommended_option_id,
                });
                continue;
            }
        }
        if ty == Some("array") {
            if let Some(items_obj) = prop.get("items").and_then(Value::as_object) {
                let items = extract_schema_enum_items(items_obj);
                if !items.is_empty() {
                    let options = build_unique_options(items);
                    choices.push(ChoiceProp {
                        key: key.clone(),
                        is_array: true,
                        title,
                        description,
                        options,
                        recommended_option_id: None,
                    });
                    continue;
                }
            }
        }
        if ty == Some("string")
            && !prop.contains_key("enum")
            && !prop.contains_key("oneOf")
            && !prop.contains_key("anyOf")
            && !prop.contains_key("const")
        {
            free_texts.push(TextProp {
                key: key.clone(),
                title,
                description,
            });
            continue;
        }
    }

    if choices.len() == 1 && free_texts.len() <= 1 {
        let choice_key = choices[0].key.as_str();
        if required.iter().all(|k| *k == choice_key) {
            if let Some(choice) = choices.pop() {
                return ElicitationFormShape::Choice {
                    choice,
                    write_in_key: free_texts.pop().map(|w| w.key),
                };
            }
        }
    }
    if choices.is_empty() && free_texts.len() == 1 {
        let text_key = free_texts[0].key.as_str();
        if required.iter().all(|k| *k == text_key) {
            if let Some(field) = free_texts.pop() {
                return ElicitationFormShape::SingleText(field);
            }
        }
    }
    ElicitationFormShape::General
}

fn accept_decline_options(accept_label: &str, accept_summary: &str) -> Vec<MappedOption> {
    vec![
        MappedOption {
            id: OPT_ACCEPT.into(),
            raw_value: OPT_ACCEPT.into(),
            label: accept_label.into(),
            summary: Some(accept_summary.into()),
            door: DOOR_TWO_WAY,
        },
        decline_option(),
    ]
}

fn decline_option() -> MappedOption {
    MappedOption {
        id: OPT_DECLINE.into(),
        raw_value: OPT_DECLINE.into(),
        label: "Decline".into(),
        summary: Some("Decline this request without submitting input.".into()),
        door: DOOR_TWO_WAY,
    }
}

fn format_multi_question_context(questions: &[QuestionPrompt]) -> String {
    let mut lines = Vec::with_capacity(questions.len());
    for (idx, q) in questions.iter().enumerate() {
        let prompt = redacted_non_empty(Some(&q.prompt)).unwrap_or_else(|| redact_secrets(&q.id));
        if q.options.is_empty() {
            lines.push(format!("{}. {prompt}", idx + 1));
        } else {
            let labels: Vec<String> = q
                .options
                .iter()
                .map(|o| redacted_non_empty(Some(&o.label)).unwrap_or_else(|| redact_secrets(&o.id)))
                .collect();
            lines.push(format!("{}. {prompt} ({})", idx + 1, labels.join(", ")));
        }
    }
    lines.join("\n")
}

pub(crate) const GRANT_DIGEST_LINE_PREFIX: &str = "Permission grant_digest: ";

/// Extracts the immutable `grant_digest` pinned inside `decision_packet.technical_details`.
pub(crate) fn extract_packet_grant_digest(body: &Value) -> Option<&str> {
    let details = body
        .get(DECISION_PACKET_FIELD)?
        .get("technical_details")?
        .as_str()?;
    details
        .lines()
        .next_back()?
        .strip_prefix(GRANT_DIGEST_LINE_PREFIX)
        .map(str::trim)
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Builds a validated, secret-redacted canonical `decision:v1` packet for `request`.
pub(crate) fn build_decision_spec(
    ctx: &InteractionContext,
    request: &InteractionRequest,
    timeout_ms: u64,
    resumable_grant_digest: Option<&str>,
) -> BuiltDecisionSpec {
    let safe_title =
        redacted_non_empty(Some(&request.title)).unwrap_or_else(|| "Agent request".into());
    let mut details = Vec::new();
    let mut evidence = Vec::new();
    let mut recommended_option_id = None;

    let (blocked_kind, interaction_kind, raw_headline, raw_context, options, is_approval) =
        match &request.payload {
            InteractionPayload::Permission {
                tool_name,
                door,
                scope,
                input_preview,
                reason,
            } => {
                let safe_tool = redact_secrets(tool_name.trim());
                let raw_ctx = redacted_non_empty(reason.as_deref()).unwrap_or_else(|| {
                    let base = format!(
                        "Agent '{}' ({}) requested permission to run '{safe_tool}'.",
                        redact_secrets(&ctx.agent_id),
                        redact_secrets(&ctx.runtime_id),
                    );
                    match redacted_non_empty(scope.as_deref()) {
                        Some(sc) => format!("{base} Scope: {sc}."),
                        None => base,
                    }
                });
                let preview = redact_json(input_preview);
                let has_preview = match &preview {
                    Value::Null => false,
                    Value::Object(m) => !m.is_empty(),
                    Value::Array(a) => !a.is_empty(),
                    _ => true,
                };
                if has_preview {
                    if let Ok(s) = serde_json::to_string(&preview) {
                        details.push(format!("Input preview: {s}"));
                    }
                }
                let opts = permission_options(tool_name, *door, scope.as_deref());
                if *door == DoorClass::Read {
                    recommended_option_id = Some(OPT_ALLOW_ONCE.to_string());
                }
                (
                    INBOX_KIND_TOOL_ACCESS_REQUEST,
                    "permission",
                    safe_title,
                    raw_ctx,
                    opts,
                    true,
                )
            }
            InteractionPayload::Question { questions } => {
                let (raw_ctx, opts) = if questions.len() == 1 {
                    let q = &questions[0];
                    let c = redacted_non_empty(Some(&q.prompt)).unwrap_or_else(|| safe_title.clone());
                    (c, question_options(q))
                } else {
                    (format_multi_question_context(questions), Vec::new())
                };
                (
                    INBOX_KIND_INPUT_REQUEST,
                    "question",
                    safe_title,
                    raw_ctx,
                    opts,
                    false,
                )
            }
            InteractionPayload::Elicitation {
                server_name,
                message,
                mode,
                requested_schema,
                url,
            } => {
                let safe_server = redact_secrets(server_name.trim());
                let safe_msg = redacted_non_empty(Some(message))
                    .unwrap_or_else(|| format!("Input requested by '{safe_server}'."));
                let (hl, raw_ctx, opts) = match mode {
                    ElicitationMode::Url => {
                        if let Some(u) = redacted_non_empty(url.as_deref()) {
                            if is_safe_http_url(&u) {
                                evidence.push(json!({
                                    "label": format!("Open {safe_server} link"),
                                    "kind": "link",
                                    "url": u,
                                }));
                            }
                        }
                        (
                            safe_title,
                            safe_msg,
                            accept_decline_options(
                                "Continue",
                                "Confirm completing the requested external step.",
                            ),
                        )
                    }
                    ElicitationMode::Form => match classify_elicitation_form(requested_schema.as_ref())
                    {
                        ElicitationFormShape::Choice { choice, .. } => {
                            recommended_option_id = choice.recommended_option_id;
                            let hl = choice.title.unwrap_or(safe_title);
                            let raw_ctx = match choice.description {
                                Some(desc) if desc != safe_msg => format!("{safe_msg}\n{desc}"),
                                _ => safe_msg,
                            };
                            (hl, raw_ctx, choice.options)
                        }
                        ElicitationFormShape::SingleText(field) => {
                            let hl = field.title.unwrap_or(safe_title);
                            let raw_ctx = match field.description {
                                Some(desc) if desc != safe_msg => format!("{safe_msg}\n{desc}"),
                                _ => safe_msg,
                            };
                            (hl, raw_ctx, Vec::new())
                        }
                        ElicitationFormShape::Open { .. } => (
                            safe_title,
                            safe_msg,
                            accept_decline_options("Accept", "Accept this request."),
                        ),
                        ElicitationFormShape::General => {
                            if let Some(sc) = requested_schema {
                                if let Ok(s) = serde_json::to_string(&redact_json(sc)) {
                                    details.push(format!("Requested schema: {s}"));
                                }
                            }
                            (safe_title, safe_msg, vec![decline_option()])
                        }
                    },
                };
                (
                    INBOX_KIND_INPUT_REQUEST,
                    "elicitation",
                    hl,
                    raw_ctx,
                    opts,
                    false,
                )
            }
        };

    let headline = sanitize_prose("headline", &raw_headline, "Agent request", true, &mut details);
    let context = sanitize_prose(
        "context",
        &raw_context,
        "An agent requested your input.",
        false,
        &mut details,
    );
    let decision_kind = if is_approval {
        "approval"
    } else if options.len() >= 2 {
        "choice"
    } else {
        "question"
    };

    let options_val = (!options.is_empty())
        .then(|| Value::Array(options.iter().map(MappedOption::to_json).collect()));

    let mut packet = Map::new();
    packet.insert("headline".into(), Value::String(headline.clone()));
    packet.insert("context".into(), Value::String(context.clone()));
    let if_ignored = if let Some(digest) = resumable_grant_digest {
        // Pinned as the final line of immutable `decision_packet.technical_details` so
        // `InboxResponseValidator` blocks post-creation tampering of `resume_context`.
        details.push(format!("{GRANT_DIGEST_LINE_PREFIX}{digest}"));
        let dur = crate::inbox_broker::format_timeout_duration(timeout_ms);
        format!(
            "Pauses the live turn after {dur} and stays open; resumes on a fresh connection when you decide."
        )
    } else {
        format!("Times out and cancels fail-closed after {timeout_ms} ms.")
    };
    packet.insert("if_ignored".into(), Value::String(if_ignored));
    if !evidence.is_empty() {
        packet.insert("evidence".into(), Value::Array(evidence));
    }
    if !details.is_empty() {
        packet.insert(
            "technical_details".into(),
            Value::String(details.join("\n")),
        );
    }
    if let Some(ref ov) = options_val {
        packet.insert("options".into(), ov.clone());
    }
    if let Some(rec) = recommended_option_id {
        packet.insert("recommended_option_id".into(), Value::String(rec));
    }

    BuiltDecisionSpec {
        blocked_kind,
        interaction_kind,
        decision_kind,
        headline,
        context,
        packet: Value::Object(packet),
        options: options_val,
    }
}

fn try_valid_accept(
    req: &InteractionRequest,
    content: Option<Value>,
    reason: Option<String>,
) -> Option<InteractionDecision> {
    let mut d = InteractionDecision::accept(&req.interaction_id, content);
    d.reason = reason;
    validate_decision(req, &d).ok().map(|()| d)
}

fn try_json_object_accept(req: &InteractionRequest, text: &str) -> Option<InteractionDecision> {
    let parsed = serde_json::from_str::<Value>(text).ok()?;
    if !parsed.is_object() {
        return None;
    }
    try_valid_accept(req, Some(parsed), None)
}

/// Decodes a canonical `decision:v1` `answered`/`resolved` body (`chosen_option_id` / `answer_text`)
/// into a validated [`InteractionDecision`]. Returns `None` if neither field is present or the
/// resulting decision fails validation.
pub(crate) fn decode_canonical_answer(
    req: &InteractionRequest,
    body: &Value,
) -> Option<InteractionDecision> {
    let iid = &req.interaction_id;
    let chosen = non_empty_trimmed(body.get("chosen_option_id").and_then(Value::as_str));
    let answer_text = non_empty_trimmed(body.get("answer_text").and_then(Value::as_str));
    if chosen.is_none() && answer_text.is_none() {
        return None;
    }
    let decided_by = non_empty_trimmed(
        body.get("answered_by")
            .or_else(|| body.get("resolved_by"))
            .and_then(Value::as_str),
    );

    let mut decision = match (&req.payload, chosen.as_deref(), answer_text) {
        (InteractionPayload::Permission { .. }, Some(OPT_ALLOW_ONCE), note) => {
            let mut d = InteractionDecision::allow_once(iid);
            d.reason = note;
            d
        }
        (InteractionPayload::Permission { .. }, Some(OPT_ALWAYS_ALLOW), note) => {
            let mut d = InteractionDecision::always_allow(iid);
            d.reason = note;
            d
        }
        (InteractionPayload::Permission { .. }, Some(OPT_DENY), note) => {
            InteractionDecision::deny(iid, note.unwrap_or_else(|| "denied".into()))
        }
        (InteractionPayload::Permission { .. }, Some(_), _) => return None,
        // Freeform `OtherDirection` on a permission request never approves; deny fail-closed
        // while forwarding the user's custom guidance in `reason`.
        (InteractionPayload::Permission { .. }, None, Some(text)) => {
            InteractionDecision::deny(iid, text)
        }
        (InteractionPayload::Question { questions }, Some(oid), note) if questions.len() == 1 => {
            let q = &questions[0];
            let raw = question_options(q)
                .into_iter()
                .find(|o| o.id == oid)?
                .raw_value;
            let mut d = InteractionDecision::answer(iid, BTreeMap::from([(q.id.clone(), vec![raw])]));
            d.reason = note;
            d
        }
        (InteractionPayload::Question { .. }, Some(_), _) => return None,
        (InteractionPayload::Question { questions }, None, Some(text)) => {
            if questions
                .iter()
                .all(|q| q.allow_free_text || q.options.is_empty())
            {
                let answers = questions
                    .iter()
                    .map(|q| (q.id.clone(), vec![text.clone()]))
                    .collect();
                InteractionDecision::answer(iid, answers)
            } else {
                InteractionDecision::decline(iid, Some(text))
            }
        }
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Url,
                ..
            },
            Some(OPT_ACCEPT),
            note,
        ) => {
            let mut d = InteractionDecision::accept(iid, None);
            d.reason = note;
            d
        }
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Url,
                ..
            },
            Some(OPT_DECLINE),
            note,
        ) => InteractionDecision::decline(iid, note),
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Url,
                ..
            },
            None,
            Some(text),
        ) => InteractionDecision::decline(iid, Some(text)),
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Form,
                requested_schema,
                ..
            },
            chosen_opt,
            text_opt,
        ) => decode_form_elicitation_answer(req, requested_schema.as_ref(), chosen_opt, text_opt)?,
        _ => return None,
    };

    decision.decided_by = decided_by;
    validate_decision(req, &decision).ok()?;
    Some(decision)
}

fn decode_form_elicitation_answer(
    req: &InteractionRequest,
    requested_schema: Option<&Value>,
    chosen: Option<&str>,
    text: Option<String>,
) -> Option<InteractionDecision> {
    let iid = &req.interaction_id;
    match (classify_elicitation_form(requested_schema), chosen, text) {
        (
            ElicitationFormShape::Choice {
                choice,
                write_in_key,
            },
            Some(oid),
            note,
        ) => {
            let raw = choice.options.into_iter().find(|o| o.id == oid)?.raw_value;
            let selected = if choice.is_array {
                json!([raw])
            } else {
                Value::String(raw)
            };
            if let (Some(ref wk), Some(ref n)) = (&write_in_key, &note) {
                let mut with_note = Map::new();
                with_note.insert(choice.key.clone(), selected.clone());
                with_note.insert(wk.clone(), Value::String(n.clone()));
                if let Some(d) = try_valid_accept(req, Some(Value::Object(with_note)), note.clone())
                {
                    return Some(d);
                }
            }
            let mut content = Map::new();
            content.insert(choice.key, selected);
            try_valid_accept(req, Some(Value::Object(content)), note)
        }
        (ElicitationFormShape::Choice { write_in_key, .. }, None, Some(text)) => {
            if let Some(wk) = write_in_key {
                let mut content = Map::new();
                content.insert(wk, Value::String(text.clone()));
                if let Some(d) = try_valid_accept(req, Some(Value::Object(content)), None) {
                    return Some(d);
                }
            }
            Some(InteractionDecision::decline(iid, Some(text)))
        }
        (ElicitationFormShape::SingleText(field), None, Some(text)) => {
            let mut content = Map::new();
            content.insert(field.key, Value::String(text.clone()));
            Some(
                try_valid_accept(req, Some(Value::Object(content)), None)
                    .unwrap_or_else(|| InteractionDecision::decline(iid, Some(text))),
            )
        }
        (ElicitationFormShape::Open { .. }, Some(OPT_ACCEPT), note) => Some(
            try_valid_accept(req, Some(json!({})), note.clone())
                .unwrap_or_else(|| InteractionDecision::decline(iid, note)),
        ),
        (
            ElicitationFormShape::Open { .. } | ElicitationFormShape::General,
            Some(OPT_DECLINE),
            note,
        ) => Some(InteractionDecision::decline(iid, note)),
        (ElicitationFormShape::Open { has_schema: false }, None, Some(text)) => {
            try_valid_accept(req, Some(json!({ "text": text })), None)
        }
        (
            ElicitationFormShape::Open { has_schema: true } | ElicitationFormShape::General,
            None,
            Some(text),
        ) => Some(
            try_json_object_accept(req, &text)
                .unwrap_or_else(|| InteractionDecision::decline(iid, Some(text))),
        ),
        _ => None,
    }
}

fn packet_option_label<'a>(body: &'a Value, option_id: &str) -> Option<&'a str> {
    body.pointer("/decision_packet/options")?
        .as_array()?
        .iter()
        .find(|o| o.get("id").and_then(Value::as_str) == Some(option_id))
        .and_then(|o| o.get("label").and_then(Value::as_str))
}

/// Encodes a programmatic [`InteractionDecision`] (from `InboxBroker::resolve_as`) into
/// canonical `decision:v1` answer fields matching the stored `decision_packet.options`.
pub(crate) fn encode_canonical_answer(
    req: &InteractionRequest,
    node_body: &Value,
    d: &InteractionDecision,
) -> EncodedDecisionAnswer {
    let reason = redacted_non_empty(d.reason.as_deref());
    let (candidate_opt, fallback_text) = match (&req.payload, d.verdict) {
        (InteractionPayload::Permission { .. }, InteractionVerdict::AllowOnce) => {
            (Some(OPT_ALLOW_ONCE.to_string()), "allow_once".to_string())
        }
        (InteractionPayload::Permission { .. }, InteractionVerdict::AlwaysAllow) => (
            Some(OPT_ALWAYS_ALLOW.to_string()),
            "always_allow".to_string(),
        ),
        (InteractionPayload::Permission { .. }, InteractionVerdict::Deny) => {
            (Some(OPT_DENY.to_string()), "denied".to_string())
        }
        (InteractionPayload::Question { questions }, InteractionVerdict::Answer) => {
            let matched = if questions.len() == 1 {
                let q = &questions[0];
                d.answers.get(&q.id).and_then(|vals| {
                    (vals.len() == 1).then_some(vals[0].as_str()).and_then(|v| {
                        question_options(q)
                            .into_iter()
                            .find(|o| o.raw_value == v || o.label == v)
                            .map(|o| o.id)
                    })
                })
            } else {
                None
            };
            let fb = serde_json::to_value(&d.answers)
                .map(|v| redact_json(&v).to_string())
                .unwrap_or_else(|_| "answered".into());
            (matched, fb)
        }
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Url,
                ..
            },
            InteractionVerdict::Accept,
        ) => (Some(OPT_ACCEPT.to_string()), "accepted".to_string()),
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Url,
                ..
            },
            InteractionVerdict::Decline,
        ) => (Some(OPT_DECLINE.to_string()), "declined".to_string()),
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Form,
                requested_schema,
                ..
            },
            InteractionVerdict::Accept,
        ) => {
            let shape = classify_elicitation_form(requested_schema.as_ref());
            let matched = match (&shape, d.content.as_ref().and_then(Value::as_object)) {
                (ElicitationFormShape::Choice { choice, .. }, Some(map)) => {
                    let raw = if choice.is_array {
                        map.get(&choice.key)
                            .and_then(Value::as_array)
                            .filter(|a| a.len() == 1)
                            .and_then(|a| a[0].as_str())
                    } else {
                        map.get(&choice.key).and_then(Value::as_str)
                    };
                    raw.and_then(|r| choice.options.iter().find(|o| o.raw_value == r))
                        .map(|o| o.id.clone())
                }
                (ElicitationFormShape::Open { .. }, None) => Some(OPT_ACCEPT.to_string()),
                (ElicitationFormShape::Open { .. }, Some(map)) if map.is_empty() => {
                    Some(OPT_ACCEPT.to_string())
                }
                _ => None,
            };
            let fb = d
                .content
                .as_ref()
                .filter(|v| !v.is_null())
                .map(|v| redact_json(v).to_string())
                .unwrap_or_else(|| "accepted".into());
            (matched, fb)
        }
        (
            InteractionPayload::Elicitation {
                mode: ElicitationMode::Form,
                requested_schema,
                ..
            },
            InteractionVerdict::Decline,
        ) => {
            // Only bind synthetic `decline` when the form does not expose schema-supplied choices.
            let has_synthetic_decline = matches!(
                classify_elicitation_form(requested_schema.as_ref()),
                ElicitationFormShape::Open { .. } | ElicitationFormShape::General
            );
            (
                has_synthetic_decline.then(|| OPT_DECLINE.to_string()),
                "declined".to_string(),
            )
        }
        (_, InteractionVerdict::Decline) => (None, "declined".to_string()),
        (_, InteractionVerdict::Deny) => (None, "denied".to_string()),
        _ => (None, "responded".to_string()),
    };

    if let Some(oid) = candidate_opt {
        if let Some(label) = packet_option_label(node_body, &oid) {
            let legacy_answer = non_empty_trimmed(Some(label)).unwrap_or_else(|| oid.clone());
            return EncodedDecisionAnswer {
                chosen_option_id: Some(oid),
                answer_text: reason,
                legacy_answer,
            };
        }
    }

    let text = reason
        .or_else(|| non_empty_trimmed(Some(&fallback_text)))
        .unwrap_or_else(|| "responded".into());
    EncodedDecisionAnswer {
        chosen_option_id: None,
        answer_text: Some(text.clone()),
        legacy_answer: text,
    }
}

// ---------------------------------------------------------------------------
// Canonical `decision:v1` builder for loopback MCP `store_reply(decision=...)`
// (mirrors `packages/swarm::waiting_sync::ReplyDecision` & `packages/services::decision`
// with zero sibling-crate dependency and zero raw wait-tag literals).
// ---------------------------------------------------------------------------

const MAX_REPLY_DECISION_TEXT_CHARS: usize = 500;
const MAX_REPLY_DECISION_OPTIONS: usize = 6;
const MAX_REPLY_DECISION_OPTION_CHARS: usize = 160;
const EDGE_KIND_INBOX_FOR: &str = "inbox_for";
const REPLY_DECISION_SOURCE: &str = "swarm.reply";
const REPLY_INBOX_SUBJECT_KINDS: &[&str] = &[
    "task",
    "goal",
    "message",
    "feedback",
    "knowledge",
    "digest",
    "branch",
    "request",
    "plugin",
    "flywheel_binding",
    "cos.draft",
    "cos.loop_run",
    "cos.commitment",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum McpDecisionDoor {
    #[default]
    TwoWay,
    OneWay,
}

impl McpDecisionDoor {
    fn as_str(self) -> &'static str {
        match self {
            Self::TwoWay => DOOR_TWO_WAY,
            Self::OneWay => DOOR_ONE_WAY,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct McpDecisionOptionObj {
    id: String,
    label: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    tradeoff: Option<String>,
    #[serde(default)]
    what_happens_next: Option<String>,
    #[serde(default)]
    door: McpDecisionDoor,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcpReplyDecision {
    #[serde(alias = "headline")]
    question: String,
    #[serde(default, alias = "context")]
    why_blocked: Option<String>,
    #[serde(default)]
    if_ignored: Option<String>,
    #[serde(default)]
    technical_details: Option<String>,
    #[serde(default)]
    options: Option<Vec<Value>>,
    #[serde(default)]
    recommended_option_id: Option<String>,
    #[serde(default)]
    recommendation_rationale: Option<String>,
    #[serde(default)]
    recommendation: Option<String>,
}

/// Validated, secret-redacted `decision:v1` payload ready for atomic emission
/// alongside a loopback MCP `store_reply` message.
#[derive(Debug, Clone)]
pub(crate) struct ValidatedReplyDecision {
    question: String,
    why_blocked: Option<String>,
    if_ignored: Option<String>,
    technical_details: Option<String>,
    options: Vec<Value>,
    recommended_option_id: Option<String>,
    recommendation_rationale: Option<String>,
}

/// Inputs for [`plan_mcp_reply_decision_ops`].
pub(crate) struct ReplyDecisionPlanSpec<'a> {
    pub decision: &'a ValidatedReplyDecision,
    pub actor: &'a str,
    pub msg_id: &'a str,
    pub msg_body: &'a str,
    pub thread_id: &'a str,
    pub channel: &'a str,
    pub target_node: Option<&'a Node>,
    pub thread_node: Option<&'a Node>,
    pub human_targets: &'a [String],
    pub now_ms: i64,
}

/// Returns `true` when a canonical `wait_target` string names a human principal
/// or human/owner/admin role handle.
pub(crate) fn is_human_wait_target(raw: &str) -> bool {
    let low = raw.trim().to_ascii_lowercase();
    is_human_principal(&low)
        || matches!(low.as_str(), "role:human" | "role:owner" | "role:admin")
}

/// JSON Schema (no `oneOf` or `const`) for the optional `decision` parameter on
/// loopback MCP `store_reply`.
pub(crate) fn reply_decision_json_schema() -> Value {
    json!({
        "type": ["object", "null"],
        "description": "Structured Decision Card rendered inline in Chat and Brief when waiting_on includes a human target. Always pass this instead of asking a bare prose question for a choice or approval.",
        "additionalProperties": false,
        "required": ["question"],
        "properties": {
            "question": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_REPLY_DECISION_TEXT_CHARS,
                "description": "Concise single-line decision headline/question (no raw message/node IDs)."
            },
            "why_blocked": {
                "type": ["string", "null"],
                "maxLength": MAX_REPLY_DECISION_TEXT_CHARS,
                "description": "Concise single-line context explaining why human input is needed."
            },
            "if_ignored": {
                "type": ["string", "null"],
                "maxLength": MAX_REPLY_DECISION_TEXT_CHARS,
                "description": "Optional consequence of leaving the decision unanswered."
            },
            "technical_details": {
                "type": ["string", "null"],
                "description": "Optional collapsible multi-line technical details, logs, or raw IDs."
            },
            "options": {
                "type": ["array", "null"],
                "maxItems": MAX_REPLY_DECISION_OPTIONS,
                "description": "Up to 6 crisp selectable choices (string labels or typed option objects; mark irreversible choices door='one_way').",
                "items": {
                    "anyOf": [
                        {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_REPLY_DECISION_OPTION_CHARS
                        },
                        {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["id", "label"],
                            "properties": {
                                "id": { "type": "string", "minLength": 1, "maxLength": MAX_REPLY_DECISION_OPTION_CHARS },
                                "label": { "type": "string", "minLength": 1, "maxLength": MAX_REPLY_DECISION_OPTION_CHARS },
                                "summary": { "type": ["string", "null"], "maxLength": MAX_REPLY_DECISION_TEXT_CHARS },
                                "tradeoff": { "type": ["string", "null"], "maxLength": MAX_REPLY_DECISION_TEXT_CHARS },
                                "what_happens_next": { "type": ["string", "null"], "maxLength": MAX_REPLY_DECISION_TEXT_CHARS },
                                "door": { "type": "string", "enum": [DOOR_TWO_WAY, DOOR_ONE_WAY] }
                            }
                        }
                    ]
                }
            },
            "recommended_option_id": {
                "type": ["string", "null"],
                "description": "Optional ID matching one of options[].id for the recommended default."
            },
            "recommendation_rationale": {
                "type": ["string", "null"],
                "maxLength": MAX_REPLY_DECISION_TEXT_CHARS,
                "description": "Optional concise reason for the recommended default."
            },
            "recommendation": {
                "type": ["string", "null"],
                "maxLength": MAX_REPLY_DECISION_TEXT_CHARS,
                "description": "Optional recommended option label/ID (exact match selects the default; otherwise stored as rationale)."
            }
        }
    })
}

fn validate_mcp_decision_text(field: &str, raw: &str, max_chars: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("decision.{field} must not be empty"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("decision.{field} must not contain control characters"));
    }
    if trimmed.chars().count() > max_chars {
        return Err(format!(
            "decision.{field} exceeds maximum of {max_chars} characters"
        ));
    }
    let safe = redact_secrets(trimmed);
    let safe_trimmed = safe.trim();
    if safe_trimmed.is_empty() {
        return Err(format!("decision.{field} must not be empty"));
    }
    Ok(safe_trimmed.to_string())
}

fn validate_opt_mcp_decision_text(
    field: &str,
    raw: Option<String>,
) -> Result<Option<String>, String> {
    let Some(val) = raw else {
        return Ok(None);
    };
    if val.trim().is_empty() {
        return Ok(None);
    }
    validate_mcp_decision_text(field, &val, MAX_REPLY_DECISION_TEXT_CHARS).map(Some)
}

/// Validates and normalizes an MCP `store_reply` `decision` object fail-closed
/// (rejecting side-question branches, missing human `waiting_on` targets,
/// unknown fields such as `policy_grant`, control characters, raw machine IDs,
/// duplicate option IDs, and dangling `recommended_option_id` references).
pub(crate) fn validate_mcp_reply_decision(
    raw: &Value,
    human_targets: &[String],
    in_side_question: bool,
) -> Result<ValidatedReplyDecision, String> {
    if in_side_question {
        return Err("decision is not allowed on read-only side-question threads".into());
    }
    if human_targets.is_empty() {
        return Err(
            "decision requires waiting_on to include at least one human target (human:<id>, role:human, role:owner, or role:admin)"
                .into(),
        );
    }
    let dec: RawMcpReplyDecision =
        serde_json::from_value(raw.clone()).map_err(|e| format!("invalid decision: {e}"))?;
    let question =
        validate_mcp_decision_text("question", &dec.question, MAX_REPLY_DECISION_TEXT_CHARS)?;
    if let Some(tok) = find_raw_machine_id(&question) {
        return Err(format!(
            "decision headline must not contain raw machine ID '{tok}'; place IDs in technical_details"
        ));
    }
    let why_blocked = validate_opt_mcp_decision_text("why_blocked", dec.why_blocked)?;
    if let Some(ref ctx) = why_blocked {
        if let Some(tok) = find_raw_machine_id(ctx) {
            return Err(format!(
                "decision context must not contain raw machine ID '{tok}'; place IDs in technical_details"
            ));
        }
    }
    let if_ignored = validate_opt_mcp_decision_text("if_ignored", dec.if_ignored)?;
    let technical_details = redacted_non_empty(dec.technical_details.as_deref());
    let recommendation = validate_opt_mcp_decision_text("recommendation", dec.recommendation)?;
    let mut recommendation_rationale =
        validate_opt_mcp_decision_text("recommendation_rationale", dec.recommendation_rationale)?;

    let raw_opts = dec.options.unwrap_or_default();
    if raw_opts.len() > MAX_REPLY_DECISION_OPTIONS {
        return Err(format!(
            "decision.options exceeds maximum of {MAX_REPLY_DECISION_OPTIONS}"
        ));
    }
    let mut options = Vec::with_capacity(raw_opts.len());
    let mut opt_index: Vec<(String, String)> = Vec::with_capacity(raw_opts.len());
    let mut seen_ids = BTreeSet::new();
    let mut seen_shorthand_labels = BTreeSet::new();
    for (idx, item) in raw_opts.into_iter().enumerate() {
        let (id, label, summary, tradeoff, what_happens_next, door) = match item {
            Value::String(raw_label) => {
                let label = validate_mcp_decision_text(
                    "options",
                    &raw_label,
                    MAX_REPLY_DECISION_OPTION_CHARS,
                )?;
                if !seen_shorthand_labels.insert(label.clone()) {
                    continue;
                }
                let mut n = options.len();
                let id = loop {
                    let cand = format!("opt_{n}");
                    if !seen_ids.contains(&cand) {
                        break cand;
                    }
                    n += 1;
                };
                (id, label, None, None, None, McpDecisionDoor::TwoWay)
            }
            Value::Object(_) => {
                let obj: McpDecisionOptionObj = serde_json::from_value(item)
                    .map_err(|e| format!("invalid decision.options[{idx}]: {e}"))?;
                if obj.id.trim().is_empty() {
                    return Err(format!("decision.options[{idx}].id must not be empty"));
                }
                if obj.id.trim() != obj.id {
                    return Err(format!(
                        "decision option id '{}' must not have leading or trailing whitespace",
                        obj.id
                    ));
                }
                let id = validate_mcp_decision_text(
                    "options.id",
                    &obj.id,
                    MAX_REPLY_DECISION_OPTION_CHARS,
                )?;
                let label = validate_mcp_decision_text(
                    "options",
                    &obj.label,
                    MAX_REPLY_DECISION_OPTION_CHARS,
                )?;
                (
                    id,
                    label,
                    validate_opt_mcp_decision_text("options.summary", obj.summary)?,
                    validate_opt_mcp_decision_text("options.tradeoff", obj.tradeoff)?,
                    validate_opt_mcp_decision_text(
                        "options.what_happens_next",
                        obj.what_happens_next,
                    )?,
                    obj.door,
                )
            }
            _ => {
                return Err(format!(
                    "decision.options[{idx}] must be a string label or typed option object"
                ));
            }
        };
        if !seen_ids.insert(id.clone()) {
            return Err(format!("duplicate decision option id '{id}'"));
        }
        let mut map = Map::new();
        map.insert("id".into(), Value::String(id.clone()));
        map.insert("label".into(), Value::String(label.clone()));
        if let Some(v) = summary {
            map.insert("summary".into(), Value::String(v));
        }
        if let Some(v) = tradeoff {
            map.insert("tradeoff".into(), Value::String(v));
        }
        if let Some(v) = what_happens_next {
            map.insert("what_happens_next".into(), Value::String(v));
        }
        map.insert("door".into(), Value::String(door.as_str().into()));
        opt_index.push((id, label));
        options.push(Value::Object(map));
    }

    let recommended_option_id = match dec.recommended_option_id {
        Some(raw_rec) => {
            let trimmed = raw_rec.trim().to_string();
            if trimmed.is_empty() || !seen_ids.contains(&trimmed) {
                let valid: Vec<&str> = seen_ids.iter().map(String::as_str).collect();
                return Err(format!(
                    "recommended_option_id '{trimmed}' does not match any option id in {valid:?}"
                ));
            }
            Some(trimmed)
        }
        None => {
            let matched = recommendation.as_deref().and_then(|r| {
                opt_index
                    .iter()
                    .find(|(id, label)| id == r || label.eq_ignore_ascii_case(r))
                    .map(|(id, _)| id.clone())
            });
            if matched.is_none() && recommendation_rationale.is_none() {
                recommendation_rationale = recommendation;
            }
            matched
        }
    };

    Ok(ValidatedReplyDecision {
        question,
        why_blocked,
        if_ignored,
        technical_details,
        options,
        recommended_option_id,
        recommendation_rationale,
    })
}

fn is_valid_reply_inbox_subject(node: &Node) -> bool {
    !node.deleted
        && REPLY_INBOX_SUBJECT_KINDS
            .iter()
            .any(|k| node.has_tag(k))
}

/// Allocates a candidate `inbox_decision<N>` ID and builds the atomic
/// `PutNode`, `inbox_for` `PutEdge`, and `decision.requested` `EmitEvent` ops
/// for a durable canonical `decision:v1` node emitted by MCP `store_reply`.
///
/// Intentionally omits `interaction_id` and `session_id` so `WakeRouter` treats
/// the node as a durable reply decision and wakes the requesting actor once the
/// human answers it.
pub(crate) fn plan_mcp_reply_decision_ops(
    store: &dyn StoreBackend,
    spec: &ReplyDecisionPlanSpec<'_>,
    attempt: usize,
) -> Result<(String, Precondition, Vec<CommitOp>), String> {
    let existing: Vec<String> = store
        .node_query(NodeQuery {
            tags: vec![INBOX_NODE_KIND.into()],
            ..Default::default()
        })?
        .into_iter()
        .map(|n| n.id)
        .collect();
    let mut inbox_id = next_numbered_id("inbox_decision", existing.iter().map(String::as_str));
    if attempt > 0 {
        let suffix = inbox_id
            .strip_prefix("inbox_decision")
            .and_then(|n| n.parse::<u64>().ok())
            .map(|n| n + attempt as u64)
            .unwrap_or(attempt as u64 + 1);
        inbox_id = format!("inbox_decision{suffix}");
    }
    let dec = spec.decision;
    let safe_body = redact_secrets(spec.msg_body.trim());
    let trimmed_body = safe_body.trim();
    let mut technical_details = dec.technical_details.clone();
    let context = if let Some(ref ctx) = dec.why_blocked {
        ctx.clone()
    } else if !trimmed_body.is_empty() && find_raw_machine_id(trimmed_body).is_none() {
        if trimmed_body.chars().any(char::is_control) {
            if technical_details.is_none() {
                technical_details = Some(trimmed_body.to_string());
            }
            let flat = collapse_controls(trimmed_body);
            if !flat.is_empty() && find_raw_machine_id(&flat).is_none() {
                flat
            } else {
                dec.question.clone()
            }
        } else {
            trimmed_body.to_string()
        }
    } else {
        if !trimmed_body.is_empty() && technical_details.is_none() {
            technical_details = Some(trimmed_body.to_string());
        }
        dec.question.clone()
    };

    let mut packet = Map::new();
    packet.insert("headline".into(), json!(dec.question));
    packet.insert("context".into(), json!(context));
    if let Some(ref v) = dec.if_ignored {
        packet.insert("if_ignored".into(), json!(v));
    }
    if let Some(ref v) = technical_details {
        packet.insert("technical_details".into(), json!(v));
    }
    if !dec.options.is_empty() {
        packet.insert("options".into(), Value::Array(dec.options.clone()));
    }
    if let Some(ref v) = dec.recommended_option_id {
        packet.insert("recommended_option_id".into(), json!(v));
    }
    if let Some(ref v) = dec.recommendation_rationale {
        packet.insert("recommendation_rationale".into(), json!(v));
    }

    let subject_id = spec
        .target_node
        .filter(|n| is_valid_reply_inbox_subject(n))
        .map(|n| n.id.as_str())
        .or_else(|| {
            spec.thread_node
                .filter(|n| is_valid_reply_inbox_subject(n))
                .map(|n| n.id.as_str())
        })
        .unwrap_or(spec.msg_id);
    let dkind = if dec.options.len() >= 2 {
        "choice"
    } else {
        "question"
    };
    let mut inbox_body = json!({
        "inbox_kind": INBOX_KIND_DECISION_REQUEST,
        "status": INBOX_STATUS_PENDING,
        "attention_reason": INBOX_ATTENTION_DECISION,
        "blocked_kind": INBOX_KIND_DECISION_REQUEST,
        "request_id": inbox_id,
        "decision_kind": dkind,
        "title": dec.question,
        "prompt": dec.question,
        "context": context,
        "principal": spec.actor,
        "requested_by": spec.actor,
        "created_at": spec.now_ms,
        DECISION_PACKET_FIELD: Value::Object(packet),
        DECISION_STATUS_FIELD: DECISION_STATUS_OPEN,
        "target_ref": subject_id,
        "thread_id": spec.thread_id,
        "channel": spec.channel,
        "metadata": {
            "source": REPLY_DECISION_SOURCE,
            "message_id": spec.msg_id,
        },
    });
    if let Some(obj) = inbox_body.as_object_mut() {
        if !dec.options.is_empty() {
            obj.insert("options".into(), Value::Array(dec.options.clone()));
        }
        if !spec.human_targets.is_empty() {
            obj.insert("handles".into(), json!(spec.human_targets));
        }
    }
    let mut ev_payload = inbox_body.clone();
    if let Some(ev_obj) = ev_payload.as_object_mut() {
        ev_obj.insert("node_id".into(), json!(inbox_id));
        if !ev_obj.contains_key("handles") {
            ev_obj.insert(
                "handles".into(),
                json!(["role:human", spec.actor, format!("node:{inbox_id}")]),
            );
        }
    }
    let base_tags = normalize_tags(&[
        format!("attention:{INBOX_ATTENTION_DECISION}"),
        DECISION_NODE_TAG.into(),
        INBOX_NODE_KIND.into(),
        format!("status:{INBOX_STATUS_PENDING}"),
    ])?;
    let mut with_thread = base_tags.clone();
    with_thread.push(format!("thread:{}", spec.thread_id));
    let tags = normalize_tags(&with_thread).unwrap_or(base_tags);
    let pre = Precondition::NodeVersion {
        id: inbox_id.clone(),
        expected: 0,
    };
    let ops = vec![
        CommitOp::PutNode {
            id: Some(inbox_id.clone()),
            tags,
            owner: spec.actor.to_string(),
            body: inbox_body,
        },
        CommitOp::PutEdge {
            actor: spec.actor.to_string(),
            src: inbox_id.clone(),
            dst: Handle::Node(subject_id.to_string()),
            kind: Some(EDGE_KIND_INBOX_FOR.into()),
        },
        CommitOp::EmitEvent {
            kind: EVENT_DECISION_REQUESTED.into(),
            actor: spec.actor.to_string(),
            target: inbox_id.clone(),
            payload: ev_payload,
        },
    ];
    Ok((inbox_id, pre, ops))
}

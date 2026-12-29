//! `ChannelPolicy` (Store scope): pure O(1) `channel:<topic>` node-ID, tag, and `body.channel`
//! topic validation in `store.commit.before` (zero Store reads, zero multi-channel ACL state).

use crate::store_util::parse_before_commit;
use impromptu_core::{Context, Func, Input, Output, Plugin, StateFn};
use impromptu_core::state::{is_store_principal, CommitOp};
use impromptu_core::state::EVENT_STORE_COMMIT_BEFORE;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

pub const CHANNEL_POLICY_NAME: &str = "channel_policy";
pub const TAG_CHANNEL: &str = "channel";
pub const TAG_CHANNEL_PREFIX: &str = "channel:";
pub const MAX_CHANNEL_NAME_LEN: usize = 64;

fn default_true() -> bool {
    true
}

/// Typed fail-closed veto returned by [`ChannelPolicy::check_commit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelPolicyError {
    InvalidPayload(String),
    InvalidChannelName { subject: String, raw: String },
    MismatchedChannelTopic { node_id: String, expected: String, actual: String },
}

impl fmt::Display for ChannelPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPayload(msg) => write!(f, "ChannelPolicy: {msg}"),
            Self::InvalidChannelName { subject, raw } => {
                write!(f, "ChannelPolicy: invalid channel topic '{raw}' on '{subject}'")
            }
            Self::MismatchedChannelTopic { node_id, expected, actual } => write!(
                f,
                "ChannelPolicy: channel node '{node_id}' expects topic '{expected}', got '{actual}'"
            ),
        }
    }
}

impl std::error::Error for ChannelPolicyError {}

/// Store-scoped O(1) channel topic validation gate (`name() == "channel_policy"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ChannelPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for ChannelPolicy {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl Plugin for ChannelPolicy {
    fn name(&self) -> &str {
        CHANNEL_POLICY_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        let cfg = self.clone();
        ctx.func(impromptu_core::annotate_contract(
            Func::on(
                CHANNEL_POLICY_NAME,
                [EVENT_STORE_COMMIT_BEFORE],
                move |inp: Input, _state: Option<StateFn>| {
                    let cfg = cfg.clone();
                    async move {
                        let (caller, ops) = parse_before_commit(&inp.event.payload)
                            .map_err(|m| ChannelPolicyError::InvalidPayload(m).to_string())?;
                        cfg.check_commit(&caller, &ops).map_err(|e| e.to_string())?;
                        Ok(Output::default())
                    }
                },
            ),
            "Validate canonical channel:<topic> identifiers, tags, and body.channel fields in O(1).",
            &[],
            &[],
            &[],
            &["store"],
        ));
        Ok(())
    }
}

impl ChannelPolicy {
    /// Evaluates a proposed `store.commit.before` batch in pure O(|ops|) with zero Store reads.
    pub fn check_commit(&self, caller: &str, ops: &[CommitOp]) -> Result<(), ChannelPolicyError> {
        if !self.enabled || ops.is_empty() || is_store_principal(caller) {
            return Ok(());
        }
        for op in ops {
            match op {
                CommitOp::PutNode { id, tags, body, .. } => {
                    let subject = id.as_deref().unwrap_or("<new>");
                    let node_scope = validate_channel_node_id(id.as_deref())?;
                    let expected = node_scope
                        .as_deref()
                        .filter(|_| !crate::edges::workflow::is_non_channel_entity_tags(tags));
                    validate_channel_tags(subject, expected, tags)?;
                    validate_body_topic(subject, expected, body, "channel")?;
                    if expected.is_some() {
                        validate_body_topic(subject, expected, body, "name")?;
                    }
                }
                CommitOp::AddTags { id, tags, .. } => {
                    let _ = validate_channel_node_id(Some(id.as_str()))?;
                    validate_channel_tags(id, None, tags)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

fn validate_channel_node_id(id: Option<&str>) -> Result<Option<String>, ChannelPolicyError> {
    let Some(id) = id else { return Ok(None) };
    let Some(rest) = strip_prefix_ci(id, TAG_CHANNEL_PREFIX) else { return Ok(None) };
    if !id.starts_with(TAG_CHANNEL_PREFIX) || !is_topic_slug(rest) {
        return Err(ChannelPolicyError::InvalidChannelName { subject: id.into(), raw: id.into() });
    }
    Ok(Some(id.to_string()))
}

fn validate_channel_tags(subject: &str, expected: Option<&str>, tags: &[String]) -> Result<(), ChannelPolicyError> {
    for tag in tags {
        if let Some(rest) = strip_prefix_ci(tag.trim(), TAG_CHANNEL_PREFIX) {
            let slug = rest.to_ascii_lowercase();
            if !is_topic_slug(&slug) {
                return Err(ChannelPolicyError::InvalidChannelName { subject: subject.into(), raw: tag.clone() });
            }
            check_expected(subject, expected, format!("{TAG_CHANNEL_PREFIX}{slug}"))?;
        }
    }
    Ok(())
}

fn validate_body_topic(subject: &str, expected: Option<&str>, body: &Value, field: &str) -> Result<(), ChannelPolicyError> {
    let Some(val) = body.get(field).filter(|v| !v.is_null()) else { return Ok(()) };
    let raw = val.as_str().ok_or_else(|| ChannelPolicyError::InvalidChannelName { subject: subject.into(), raw: val.to_string() })?;
    if raw.trim().is_empty() {
        return Ok(());
    }
    let scope = parse_channel_scope(raw)
        .ok_or_else(|| ChannelPolicyError::InvalidChannelName { subject: subject.into(), raw: raw.into() })?;
    check_expected(subject, expected, scope)
}

fn check_expected(subject: &str, expected: Option<&str>, actual: String) -> Result<(), ChannelPolicyError> {
    match expected.filter(|exp| *exp != actual) {
        Some(exp) => Err(ChannelPolicyError::MismatchedChannelTopic { node_id: subject.into(), expected: exp.into(), actual }),
        None => Ok(()),
    }
}

/// Normalizes `"topic"`, `"#topic"`, `"channel:topic"`, or `"node:channel:topic"` to `"channel:<slug>"`.
pub fn parse_channel_scope(raw: &str) -> Option<String> {
    let s = raw.trim().strip_prefix("node:").unwrap_or(raw.trim()).trim();
    let slug = match strip_prefix_ci(s, TAG_CHANNEL_PREFIX) {
        Some(rest) => rest,
        None => s.strip_prefix('#').unwrap_or(s),
    }
    .to_ascii_lowercase();
    is_topic_slug(&slug).then(|| format!("{TAG_CHANNEL_PREFIX}{slug}"))
}

fn is_topic_slug(name: &str) -> bool {
    let ident = name.strip_prefix("imp::").unwrap_or(name);
    !name.is_empty()
        && name.len() <= MAX_CHANNEL_NAME_LEN
        && !ident.is_empty()
        && ident.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn strip_prefix_ci<'a>(s: &'a str, p: &str) -> Option<&'a str> {
    (s.len() >= p.len() && s.is_char_boundary(p.len()) && s[..p.len()].eq_ignore_ascii_case(p))
        .then(|| &s[p.len()..])
}

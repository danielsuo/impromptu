//! Per-actor wake subscription mode, sticky opt-out parsing, and scope normalization helpers
//! extracted from `wake_router.rs`.

use crate::edges::is_valid_plugin_channel_name;
use impromptu_store::{Handle, Node};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

const PRIMARY_CHANNEL_SCOPE: &str = "channel:main";

/// Per-actor wake subscription mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WakeMode {
    /// Default mode: wake only on direct mentions, explicit `notify`, role/channel-lead routing,
    /// and task/review transitions (never on passive `subscribes` edges).
    #[default]
    MentionsOnly,
    /// Opt-in mode: also wake on `subscribes` edges unless suppressed by sticky opt-out.
    Hybrid,
}

impl WakeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MentionsOnly => "mentions_only",
            Self::Hybrid => "hybrid",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mentions_only" => Ok(Self::MentionsOnly),
            "hybrid" => Ok(Self::Hybrid),
            other => {
                Err(format!("invalid wake_mode '{other}': expected 'mentions_only' or 'hybrid'"))
            }
        }
    }

    pub const fn allows_subscriptions(self) -> bool {
        matches!(self, Self::Hybrid)
    }

    pub(crate) const fn from_mentions_only(mentions_only: bool) -> Self {
        if mentions_only {
            Self::MentionsOnly
        } else {
            Self::Hybrid
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct OptOutSet {
    /// Set when `/meta/opt_out` or `/meta/unsubscribed` is malformed so indirect wakes fail closed.
    pub all: bool,
    pub scopes: BTreeSet<String>,
}

impl OptOutSet {
    pub(crate) fn matches_any(&self, scopes: &[String]) -> bool {
        self.all || (!self.scopes.is_empty() && scopes.iter().any(|s| self.scopes.contains(s)))
    }
}

/// Parses an actor node's effective [`WakeMode`] from `/meta/wake_mode` and `/meta/mentions_only`,
/// returning an error on unknown, wrong-typed, or conflicting values so callers can fail closed.
pub fn parse_actor_wake_mode(
    actor_node: &Node,
    default_mentions_only: bool,
) -> Result<WakeMode, String> {
    let explicit_mode = match actor_node.body.pointer("/meta/wake_mode").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::String(s)) => Some(WakeMode::parse(s)?),
        Some(other) => {
            return Err(format!(
                "invalid /meta/wake_mode on '{}': expected string, got {other}",
                actor_node.id
            ));
        }
    };
    let flag_mode = match actor_node.body.pointer("/meta/mentions_only").filter(|v| !v.is_null()) {
        None => None,
        Some(Value::Bool(b)) => Some(WakeMode::from_mentions_only(*b)),
        Some(other) => {
            return Err(format!(
                "invalid /meta/mentions_only on '{}': expected bool, got {other}",
                actor_node.id
            ));
        }
    };
    match (explicit_mode, flag_mode) {
        (Some(a), Some(b)) if a != b => Err(format!(
            "conflicting /meta/wake_mode ('{}') and /meta/mentions_only ('{}') on '{}'",
            a.as_str(),
            b.as_str(),
            actor_node.id
        )),
        (Some(m), _) | (None, Some(m)) => Ok(m),
        (None, None) => Ok(WakeMode::from_mentions_only(default_mentions_only)),
    }
}

pub(crate) fn actor_opt_outs(node: &Node) -> OptOutSet {
    let mut out = OptOutSet::default();
    for ptr in ["/meta/opt_out", "/meta/unsubscribed"] {
        let Some(val) = node.body.pointer(ptr).filter(|v| !v.is_null()) else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            out.all = true;
            continue;
        };
        for item in arr {
            let Some(raw) = item.as_str() else {
                out.all = true;
                continue;
            };
            if let Some(norm) = normalize_scope(raw) {
                out.scopes.insert(norm);
            }
        }
    }
    out
}

pub(crate) fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix))
    .then(|| &s[prefix.len()..])
}

pub(crate) fn is_safe_query_value(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_control() || matches!(c, '&' | '=' | '?' | '%' | ','))
}

pub(crate) fn is_valid_tag_segment(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '.' | '_' | '/' | '-'))
}

pub(crate) fn normalize_channel_scope(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    let s = strip_prefix_ci(s, "channel:").unwrap_or(s).trim();
    let ch = s.trim_start_matches('#').trim().to_ascii_lowercase();
    if is_valid_plugin_channel_name(&ch) {
        return Some(format!("channel:{ch}"));
    }
    is_valid_tag_segment(&ch).then(|| PRIMARY_CHANNEL_SCOPE.to_string())
}

pub(crate) fn normalize_scope(raw: &str) -> Option<String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    if s.is_empty() {
        return None;
    }
    if s.starts_with('#') || strip_prefix_ci(s, "channel:").is_some() {
        return normalize_channel_scope(s);
    }
    is_safe_query_value(s).then(|| s.to_string())
}

pub(crate) fn scope_edge_dst(scope: &str) -> String {
    if Handle::parse(scope).is_ok() {
        scope.to_string()
    } else {
        format!("node:{scope}")
    }
}

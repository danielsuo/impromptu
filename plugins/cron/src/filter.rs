//! Deterministic pre-filters evaluated before buffering or waking LLM turns.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct CronFilter {
    pub non_empty: Option<bool>,
    pub equals: Option<String>,
    pub contains: Vec<String>,
    pub all_contains: Vec<String>,
    pub not_contains: Vec<String>,
    pub min_lines: Option<usize>,
    pub json_fields: BTreeMap<String, Value>,
}

pub fn evaluate_filter(filter: Option<&CronFilter>, text: &str, payload: Option<&Value>) -> bool {
    let trimmed = text.trim();
    let Some(f) = filter else {
        return !trimmed.is_empty();
    };
    if f.non_empty.unwrap_or(true) && trimmed.is_empty() {
        return false;
    }
    if let Some(eq) = f.equals.as_deref() {
        if trimmed != eq.trim() {
            return false;
        }
    }
    if !f.contains.is_empty()
        && !f
            .contains
            .iter()
            .any(|needle| text.contains(needle.as_str()))
    {
        return false;
    }
    if !f.all_contains.is_empty()
        && !f
            .all_contains
            .iter()
            .all(|needle| text.contains(needle.as_str()))
    {
        return false;
    }
    if f.not_contains
        .iter()
        .any(|needle| !needle.is_empty() && text.contains(needle.as_str()))
    {
        return false;
    }
    if let Some(min) = f.min_lines {
        let count = text.lines().filter(|l| !l.trim().is_empty()).count();
        if count < min {
            return false;
        }
    }
    if !f.json_fields.is_empty() {
        let parsed_text_json: Option<Value> = serde_json::from_str(trimmed).ok();
        let doc = payload.or(parsed_text_json.as_ref());
        let Some(root) = doc else {
            return false;
        };
        for (path, expected) in &f.json_fields {
            let actual = if path.starts_with('/') {
                root.pointer(path)
            } else {
                root.get(path)
            };
            if actual != Some(expected) {
                return false;
            }
        }
    }
    true
}

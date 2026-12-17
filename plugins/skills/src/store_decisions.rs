//! Shared decision `Node` reader for turn-scoped skill injection and guards.

use crate::{SharedDecision, SharedDecisions};
use impromptu_store::{NodeQuery, Store};
use serde_json::Value;

fn str_list_field(v: &Value, key: &str) -> Vec<String> {
    match v.get(key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Reads active Store `Node`s tagged `"decision"` into [`SharedDecisions`] for turn-scoped
/// matching and deterministic boundary enforcement.
pub fn read_shared_decisions(store: &Store) -> Result<SharedDecisions, String> {
    let nodes = store.node_query(NodeQuery {
        tags: vec!["decision".into()],
        limit: Some(200),
        ..Default::default()
    })?;
    let mut decisions = Vec::new();
    for node in nodes {
        if node.deleted {
            continue;
        }
        let enabled = node
            .body
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !enabled {
            continue;
        }
        let (title, description, body) = match &node.body {
            Value::Object(_) => {
                let title = node.body["title"]
                    .as_str()
                    .or_else(|| node.body["name"].as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let desc = node.body["description"]
                    .as_str()
                    .or_else(|| node.body["summary"].as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                let body_text = node.body["body"]
                    .as_str()
                    .or_else(|| node.body["content"].as_str())
                    .or_else(|| node.body["rule"].as_str())
                    .map(str::trim)
                    .unwrap_or("")
                    .to_string();
                (title, desc, body_text)
            }
            Value::String(raw) => {
                let t = raw.trim();
                let first_line = t.lines().next().unwrap_or("").trim().to_string();
                (first_line, String::new(), t.to_string())
            }
            _ => (String::new(), String::new(), String::new()),
        };

        let mut roles = str_list_field(&node.body, "roles");
        let mut paths = str_list_field(&node.body, "paths");
        let mut tasks = str_list_field(&node.body, "tasks");
        let mut allowed_tools = str_list_field(&node.body, "allowed_tools");
        let mut deny_tools = str_list_field(&node.body, "deny_tools");
        let deny_arg_patterns = str_list_field(&node.body, "deny_arg_patterns");
        let mut verifiers = str_list_field(&node.body, "verifiers");
        let require_verifiers_for = str_list_field(&node.body, "require_verifiers_for");
        let mut tags = Vec::new();

        for tag in str_list_field(&node.body, "tags") {
            if let Some(r) = tag.strip_prefix("role:") {
                let r = r.trim();
                if !r.is_empty() && !roles.iter().any(|x| x == r) {
                    roles.push(r.to_string());
                }
            } else if let Some(p) = tag.strip_prefix("path:") {
                let p = p.trim();
                if !p.is_empty() && !paths.iter().any(|x| x == p) {
                    paths.push(p.to_string());
                }
            } else if let Some(t) = tag.strip_prefix("task:") {
                let t = t.trim();
                if !t.is_empty() && !tasks.iter().any(|x| x == t) {
                    tasks.push(t.to_string());
                }
            } else if let Some(a) = tag.strip_prefix("allow_tool:") {
                let a = a.trim();
                if !a.is_empty() && !allowed_tools.iter().any(|x| x == a) {
                    allowed_tools.push(a.to_string());
                }
            } else if let Some(d) = tag.strip_prefix("deny_tool:") {
                let d = d.trim();
                if !d.is_empty() && !deny_tools.iter().any(|x| x == d) {
                    deny_tools.push(d.to_string());
                }
            } else if let Some(v) = tag.strip_prefix("verifier:") {
                let v = v.trim();
                if !v.is_empty() && !verifiers.iter().any(|x| x == v) {
                    verifiers.push(v.to_string());
                }
            } else if !tag.starts_with("scope:") {
                tags.push(tag);
            }
        }

        decisions.push(SharedDecision {
            id: node.id,
            title,
            description,
            body,
            roles,
            paths,
            tags,
            tasks,
            allowed_tools,
            deny_tools,
            deny_arg_patterns,
            verifiers,
            require_verifiers_for,
            enabled: true,
        });
    }
    Ok(SharedDecisions { decisions })
}

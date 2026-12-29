//! Pure elevation-record matching helpers used by [`super::Rbac`].

use super::json_node_has_any_tag;

pub(super) fn elev_node_active_for(
    node: &serde_json::Value,
    caller: &str,
    bare_caller: &str,
    now_ms: i64,
    require_expiry: bool,
) -> bool {
    if node.get("deleted").and_then(serde_json::Value::as_bool) == Some(true) {
        return false;
    }
    let body = node.get("body").unwrap_or(node);
    if body.get("consumed_at").is_some_and(|v| !v.is_null())
        || body.get("one_shot_action").is_some_and(|v| !v.is_null())
        || body.get("target_host").is_some_and(|v| !v.is_null())
    {
        return false;
    }
    let active = json_node_has_any_tag(node, &["status:active"])
        || body.get("status").and_then(serde_json::Value::as_str) == Some("active");
    if !active {
        return false;
    }
    let exp = body
        .get("expires_at_ms")
        .or_else(|| body.get("expires_at"))
        .and_then(serde_json::Value::as_i64);
    match exp {
        Some(exp) if exp <= now_ms => return false,
        None if require_expiry => return false,
        _ => {}
    }
    if let Some(principal) = body
        .get("principal")
        .or_else(|| body.get("target"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if principal != caller && principal != bare_caller {
            return false;
        }
    } else if require_expiry {
        return false;
    }
    true
}

fn elev_grants_group_one(
    node: &serde_json::Value,
    group: &str,
    scope: Option<&str>,
) -> bool {
    let body = node.get("body").unwrap_or(node);
    let pg = body
        .get("power_group")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !pg.eq_ignore_ascii_case(group) {
        return false;
    }
    if let Some(req_scope) = scope {
        let parsed_scopes: Option<Vec<String>> = match body.get("scopes") {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(arr)) => {
                arr.iter().map(|v| v.as_str().map(|s| s.trim().to_string())).collect()
            }
            Some(serde_json::Value::String(raw)) => serde_json::from_str::<Vec<String>>(raw).ok(),
            _ => return false,
        };
        if let Some(scopes) = parsed_scopes {
            if !scopes.is_empty() && !scopes.iter().any(|s| s == "*" || s == req_scope) {
                return false;
            }
        }
    }
    true
}

pub(super) fn elevs_grant_group(
    elevs: &[serde_json::Value],
    group: &str,
    scope: Option<&str>,
) -> bool {
    elevs
        .iter()
        .any(|node| elev_grants_group_one(node, group, scope))
}

fn elev_grants_kind_one(node: &serde_json::Value, kind: &str) -> bool {
    let body = node.get("body").unwrap_or(node);
    if let Some(kinds) = body.get("kinds").and_then(serde_json::Value::as_array) {
        if kinds.iter().any(|v| {
            v.as_str()
                .map(str::trim)
                .is_some_and(|s| s == "*" || s.eq_ignore_ascii_case(kind))
        }) {
            return true;
        }
    }
    body.get("power_group")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|pg| pg.eq_ignore_ascii_case(kind))
}

pub(super) fn elevs_grant_kind(elevs: &[serde_json::Value], kind: &str) -> bool {
    elevs.iter().any(|node| elev_grants_kind_one(node, kind))
}

//! Pure progressive-discovery filtering and deterministic ranking for `tool_search`.

use crate::contract::{
    is_reserved_tool, CodeModeError, ErrorCode, ToolDescriptor, ToolSearchArgs, ToolSearchEntry,
    ToolSearchResult, PREDICATE_MAX_BYTES,
};
use impromptu_core::plugin::ToolDecl;
use impromptu_core::tool::{glob_match, tool_decl_from_func, DoorClass, FuncToolExt};
use impromptu_core::Func;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn decl_door(decl: &ToolDecl) -> DoorClass {
    DoorClass::from_slug(decl.effective_door_slug()).unwrap_or_default()
}

fn push_tag_array(out: &mut BTreeSet<String>, val: Option<&Value>) {
    let Some(items) = val.and_then(Value::as_array) else {
        return;
    };
    for item in items {
        if let Some(raw) = item.as_str() {
            let norm = raw.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                out.insert(norm);
            }
        }
    }
}

fn normalize_parameters(parameters: &Value) -> Value {
    if parameters.is_null() {
        json!({ "type": "object", "properties": {} })
    } else {
        parameters.clone()
    }
}

/// Converts an OOP `tools/list` [`ToolDecl`] into a [`ToolDescriptor`].
///
/// Because `ToolDecl` in `impromptu_core` has no dedicated `tags` field, explicit tags are read
/// from `parameters["x-tags"]` and `parameters["tags"]` when present.
pub fn descriptor_from_decl(decl: &ToolDecl) -> ToolDescriptor {
    let parameters = normalize_parameters(&decl.parameters);
    let mut tags = BTreeSet::new();
    push_tag_array(&mut tags, parameters.get("x-tags"));
    push_tag_array(&mut tags, parameters.get("tags"));
    ToolDescriptor {
        name: decl.name.clone(),
        description: decl.description.clone(),
        door: decl_door(decl),
        tags: tags.into_iter().collect(),
        plugin: None,
        parameters,
    }
}

/// Converts an in-process tool [`Func`] into a [`ToolDescriptor`], collecting tags from
/// `Func::meta["tags"]`, `tool_schema["tags"]`, `parameters["x-tags"]`, and `parameters["tags"]`,
/// plus the owning plugin stamped at `Func::meta["plugin"]`.
pub fn descriptor_from_func(func: &Func) -> ToolDescriptor {
    let decl = tool_decl_from_func(func, None);
    let parameters = normalize_parameters(&decl.parameters);
    let mut tags = BTreeSet::new();
    push_tag_array(&mut tags, func.meta.get("tags"));
    push_tag_array(&mut tags, func.tool_schema().and_then(|s| s.get("tags")));
    push_tag_array(&mut tags, parameters.get("x-tags"));
    push_tag_array(&mut tags, parameters.get("tags"));
    let plugin = func
        .meta
        .get("plugin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let door = decl_door(&decl);
    ToolDescriptor {
        name: decl.name,
        description: decl.description,
        door,
        tags: tags.into_iter().collect(),
        plugin,
        parameters,
    }
}

fn score_token(tool: &ToolDescriptor, token: &str) -> u32 {
    let mut score = 0u32;
    let name_lc = tool.name.to_ascii_lowercase();
    if name_lc == token {
        score += 100;
    } else if name_lc.starts_with(token) {
        score += 50;
    } else if name_lc.contains(token) {
        score += 25;
    }

    for tag in &tool.tags {
        if tag == token {
            score += 20;
        } else if tag.contains(token) {
            score += 10;
        }
    }

    if let Some(ref plugin) = tool.plugin {
        if plugin.to_ascii_lowercase().contains(token) {
            score += 10;
        }
    }

    if tool.description.to_ascii_lowercase().contains(token) {
        score += 5;
    }

    if let Some(props) = tool.parameters.get("properties").and_then(Value::as_object) {
        for (pname, pschema) in props {
            if pname.to_ascii_lowercase().contains(token) {
                score += 8;
            }
            if pschema
                .get("description")
                .and_then(Value::as_str)
                .is_some_and(|d| d.to_ascii_lowercase().contains(token))
            {
                score += 2;
            }
        }
    }
    score
}

fn normalize_filter_list(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Validates [`ToolSearchArgs`] and applies all non-JS structured and keyword filters, returning
/// `(total_available, ranked_candidates)` with `packages/codemode/`'s own tools excluded.
pub fn filter_tools_structured(
    catalog: &[ToolDescriptor],
    args: &ToolSearchArgs,
) -> Result<(usize, Vec<ToolDescriptor>), CodeModeError> {
    let _ = args.effective_limit()?;
    if let Some(ref pred) = args.predicate {
        if pred.len() > PREDICATE_MAX_BYTES {
            return Err(CodeModeError::new(
                ErrorCode::CodeTooLarge,
                format!(
                    "predicate exceeds {PREDICATE_MAX_BYTES} bytes ({} bytes)",
                    pred.len()
                ),
            ));
        }
    }

    let exact_names: Option<BTreeSet<&str>> = args
        .names
        .as_ref()
        .map(|ns| ns.iter().map(|s| s.trim()).collect());
    let pattern = args
        .name_pattern
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let required_tags = args.tags.as_deref().map(normalize_filter_list);
    let any_tags = args.any_tags.as_deref().map(normalize_filter_list);
    let has_param = args
        .has_param
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tokens: Vec<String> = args
        .query
        .as_deref()
        .map(|q| q.split_whitespace().map(str::to_ascii_lowercase).collect())
        .unwrap_or_default();

    let mut total_available = 0usize;
    let mut scored: Vec<(u32, ToolDescriptor)> = Vec::new();

    for tool in catalog {
        if tool.name.trim().is_empty() || is_reserved_tool(&tool.name) {
            continue;
        }
        total_available += 1;

        if let Some(ref names) = exact_names {
            if !names.contains(tool.name.as_str()) {
                continue;
            }
        }
        if let Some(pat) = pattern {
            if !glob_match(pat, &tool.name) {
                continue;
            }
        }
        if let Some(ref doors) = args.doors {
            if !doors.contains(&tool.door) {
                continue;
            }
        }
        if let Some(max_door) = args.max_door {
            if tool.door > max_door {
                continue;
            }
        }
        if let Some(ref req) = required_tags {
            if !req.iter().all(|t| tool.tags.iter().any(|tt| tt == t)) {
                continue;
            }
        }
        if let Some(ref any) = any_tags {
            if !any.is_empty() && !any.iter().any(|t| tool.tags.iter().any(|tt| tt == t)) {
                continue;
            }
        }
        if let Some(param) = has_param {
            let has = tool
                .parameters
                .get("properties")
                .and_then(Value::as_object)
                .is_some_and(|props| props.contains_key(param));
            if !has {
                continue;
            }
        }

        let mut total_score = 0u32;
        let mut matched_all = true;
        for tok in &tokens {
            let s = score_token(tool, tok);
            if s == 0 {
                matched_all = false;
                break;
            }
            total_score = total_score.saturating_add(s);
        }
        if !matched_all {
            continue;
        }
        scored.push((total_score, tool.clone()));
    }

    scored.sort_by(|(sa, a), (sb, b)| sb.cmp(sa).then_with(|| a.name.cmp(&b.name)));
    Ok((
        total_available,
        scored.into_iter().map(|(_, t)| t).collect(),
    ))
}

/// Paginates and projects already-filtered candidates into a [`ToolSearchResult`].
pub fn paginate_tools(
    total_available: usize,
    matches: Vec<ToolDescriptor>,
    args: &ToolSearchArgs,
) -> Result<ToolSearchResult, CodeModeError> {
    let limit = args.effective_limit()?;
    let total_matches = matches.len();
    let tools: Vec<ToolSearchEntry> = matches
        .into_iter()
        .skip(args.offset)
        .take(limit)
        .map(|d| ToolSearchEntry::from_descriptor(d, args.include_schema))
        .collect();
    let returned = tools.len();
    let has_more = args.offset.saturating_add(returned) < total_matches;
    Ok(ToolSearchResult {
        tools,
        total_matches,
        total_available,
        returned,
        offset: args.offset,
        has_more,
        truncated: false,
        truncation: None,
    })
}

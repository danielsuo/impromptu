//! Pure CDP `Accessibility.getFullAXTree` parser producing compact bounded
//! `@eN` accessibility snapshots and sensitive-field classifications.
//!
//! Password/credential input values are never echoed into snapshot text.

use crate::backend::{SnapshotOptions, TargetSensitivity};
use crate::framing::truncate_utf8;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAX_LABEL_BYTES: usize = 160;
const MAX_VALUE_BYTES: usize = 120;
const MAX_TREE_DEPTH: usize = 24;

/// Stored mapping from an `@eN` snapshot ref to its CDP `backendDOMNodeId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdpRefEntry {
    pub ref_id: String,
    pub backend_node_id: i64,
    pub role: String,
    pub sensitivity: TargetSensitivity,
}

/// Output of [`build_ax_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAxTree {
    pub tree_text: String,
    pub refs: BTreeMap<String, CdpRefEntry>,
    pub node_count: usize,
    pub truncated: bool,
}

/// Classifies a DOM element's sensitivity from its tag, `type`, `autocomplete`,
/// `role`, and `download` attributes (never relying on or logging its value).
pub fn classify_dom_sensitivity(
    tag: &str,
    input_type: &str,
    autocomplete: &str,
    role: &str,
    has_download_attr: bool,
) -> TargetSensitivity {
    let tag_l = tag.trim().to_ascii_lowercase();
    let ty_l = input_type.trim().to_ascii_lowercase();
    let role_l = role.trim().to_ascii_lowercase();
    if tag_l == "input" && ty_l == "file" {
        return TargetSensitivity::FileUpload;
    }
    if ty_l == "password" || role_l == "password" {
        return TargetSensitivity::Credential;
    }
    for tok in autocomplete.split_whitespace() {
        match tok.to_ascii_lowercase().as_str() {
            "current-password"
            | "new-password"
            | "one-time-code"
            | "cc-number"
            | "cc-csc"
            | "cc-exp"
            | "cc-exp-month"
            | "cc-exp-year" => return TargetSensitivity::Credential,
            _ => {}
        }
    }
    if has_download_attr && matches!(tag_l.as_str(), "a" | "area") {
        return TargetSensitivity::Download;
    }
    TargetSensitivity::Normal
}

/// Parses a CDP `Accessibility.getFullAXTree` `nodes` array (plus an optional
/// map of `backendDOMNodeId -> TargetSensitivity` discovered from DOM
/// attributes) into compact indented `@eN` lines and a ref lookup table.
pub fn build_ax_snapshot(
    nodes: &[Value],
    dom_sensitivity: &BTreeMap<i64, TargetSensitivity>,
    opts: SnapshotOptions,
) -> ParsedAxTree {
    let max_nodes = opts.max_nodes.max(1);
    let max_bytes = opts.max_bytes.max(128);
    const TRUNC_SUFFIX: &str = "\n[... snapshot truncated]";
    let content_budget = max_bytes.saturating_sub(TRUNC_SUFFIX.len());

    let mut by_id: BTreeMap<&str, &Value> = BTreeMap::new();
    let mut referenced_children: BTreeSet<&str> = BTreeSet::new();
    let mut order: Vec<&str> = Vec::with_capacity(nodes.len());
    for node in nodes {
        let Some(id) = node.get("nodeId").and_then(Value::as_str) else {
            continue;
        };
        by_id.insert(id, node);
        order.push(id);
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            for c in children.iter().filter_map(Value::as_str) {
                referenced_children.insert(c);
            }
        }
    }

    let mut roots: Vec<&str> = order
        .iter()
        .copied()
        .filter(|id| !referenced_children.contains(id))
        .collect();
    if roots.is_empty() {
        if let Some(first) = order.first().copied() {
            roots.push(first);
        }
    }

    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<(&str, usize, bool)> = Vec::new();
    for &r in roots.iter().rev() {
        stack.push((r, 0, false));
    }

    let mut out = String::new();
    let mut refs = BTreeMap::new();
    let mut next_ref = 1usize;
    let mut emitted_nodes = 0usize;
    let mut truncated = false;

    while let Some((id, depth, inside_text_input)) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(node) = by_id.get(id).copied() else {
            continue;
        };
        let ignored = node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let role = ax_str(node.get("role")).unwrap_or_default();
        let role_l = role.to_ascii_lowercase();
        let name = ax_str(node.get("name"))
            .map(|s| collapse_inline(&s, MAX_LABEL_BYTES))
            .unwrap_or_default();
        let backend_id = node.get("backendDOMNodeId").and_then(Value::as_i64);
        let focusable = ax_bool_prop(node, "focusable") == Some(true);
        let is_generic = matches!(role_l.as_str(), "generic" | "genericcontainer");
        let is_text_leaf = matches!(
            role_l.as_str(),
            "" | "none" | "presentation" | "inlinetextbox" | "linebreak" | "statictext"
        );
        let editable = !inside_text_input
            && !is_text_leaf
            && ax_prop_value(node, "editable").is_some_and(|v| {
                v.as_bool() == Some(true)
                    || v.as_str()
                        .is_some_and(|s| !s.is_empty() && s != "false")
            });
        let interactive = is_interactive_role(&role_l) || focusable || editable;
        let is_text_input = matches!(
            role_l.as_str(),
            "textbox" | "searchbox" | "password" | "spinbutton"
        );
        let sensitivity = detect_node_sensitivity(node, &role_l, backend_id, dom_sensitivity);
        let skip_node = ignored
            || (inside_text_input && (is_generic || is_text_leaf))
            || (matches!(
                role_l.as_str(),
                "" | "none" | "presentation" | "inlinetextbox" | "linebreak"
            ) || is_generic)
                && !interactive
                && (!is_generic || name.is_empty());

        let mut next_depth = depth;
        if !skip_node {
            let show = if opts.interactive_only {
                interactive || sensitivity != TargetSensitivity::Normal
            } else {
                interactive
                    || sensitivity != TargetSensitivity::Normal
                    || !name.is_empty()
                    || is_landmark_role(&role_l)
            };
            if show {
                if emitted_nodes >= max_nodes {
                    truncated = true;
                    break;
                }
                let assign_ref = backend_id.is_some()
                    && (interactive || sensitivity != TargetSensitivity::Normal);
                let ref_label = if assign_ref {
                    Some(format!("@e{next_ref}"))
                } else {
                    None
                };
                let line = format_ax_line(
                    depth.min(MAX_TREE_DEPTH),
                    ref_label.as_deref(),
                    &role_l,
                    &name,
                    node,
                    sensitivity,
                );
                let added = line.len() + usize::from(!out.is_empty());
                if out.len() + added > content_budget {
                    truncated = true;
                    break;
                }
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&line);
                emitted_nodes += 1;
                if let (Some(ref_id), Some(backend_node_id)) = (ref_label, backend_id) {
                    refs.insert(
                        ref_id.clone(),
                        CdpRefEntry {
                            ref_id,
                            backend_node_id,
                            role: role_l.clone(),
                            sensitivity,
                        },
                    );
                    next_ref += 1;
                }
                next_depth = (depth + 1).min(MAX_TREE_DEPTH);
            }
        }

        // Never descend into credential controls so shadow-DOM StaticText
        // (e.g. OTP/card inputs with autocomplete) cannot leak raw values.
        if sensitivity == TargetSensitivity::Credential {
            continue;
        }
        let child_in_text_input = inside_text_input || (!ignored && (is_text_input || editable));
        if let Some(children) = node.get("childIds").and_then(Value::as_array) {
            for cid in children.iter().rev().filter_map(Value::as_str) {
                stack.push((cid, next_depth, child_in_text_input));
            }
        }
    }

    if truncated {
        let suffix = if out.is_empty() {
            TRUNC_SUFFIX.trim_start_matches('\n')
        } else {
            TRUNC_SUFFIX
        };
        if out.len() + suffix.len() <= max_bytes {
            out.push_str(suffix);
        }
    }

    ParsedAxTree {
        tree_text: out,
        refs,
        node_count: emitted_nodes,
        truncated,
    }
}

fn detect_node_sensitivity(
    node: &Value,
    role_l: &str,
    backend_id: Option<i64>,
    dom_sensitivity: &BTreeMap<i64, TargetSensitivity>,
) -> TargetSensitivity {
    if let Some(bid) = backend_id {
        if let Some(&s) = dom_sensitivity.get(&bid) {
            if s != TargetSensitivity::Normal {
                return s;
            }
        }
    }
    if role_l == "password" || ax_bool_prop(node, "protected") == Some(true) {
        return TargetSensitivity::Credential;
    }
    if let Some(ac) = ax_prop_value(node, "autocomplete").and_then(Value::as_str) {
        let s = classify_dom_sensitivity("", "", ac, role_l, false);
        if s != TargetSensitivity::Normal {
            return s;
        }
    }
    TargetSensitivity::Normal
}

fn format_ax_line(
    depth: usize,
    ref_id: Option<&str>,
    role: &str,
    name: &str,
    node: &Value,
    sensitivity: TargetSensitivity,
) -> String {
    let mut line = String::new();
    for _ in 0..depth {
        line.push_str("  ");
    }
    if let Some(r) = ref_id {
        line.push_str(r);
        line.push(' ');
    }
    line.push_str(role);
    if !name.is_empty() {
        line.push_str(" \"");
        line.push_str(&name.replace('"', "\\\""));
        line.push('"');
    }
    if sensitivity == TargetSensitivity::Credential {
        line.push_str(" value=[redacted]");
    } else if let Some(val) = ax_str(node.get("value")) {
        let clean = collapse_inline(&val, MAX_VALUE_BYTES);
        if !clean.is_empty() && clean != name {
            line.push_str(" value=\"");
            line.push_str(&clean.replace('"', "\\\""));
            line.push('"');
        }
    }
    let mut flags = Vec::new();
    if sensitivity != TargetSensitivity::Normal {
        flags.push(format!("sensitive:{}", sensitivity.as_str()));
    }
    if ax_bool_prop(node, "focused") == Some(true) {
        flags.push("focused".into());
    }
    if ax_bool_prop(node, "disabled") == Some(true) {
        flags.push("disabled".into());
    }
    if ax_bool_prop(node, "readonly") == Some(true) {
        flags.push("readonly".into());
    }
    if ax_bool_prop(node, "required") == Some(true) {
        flags.push("required".into());
    }
    if let Some(checked) = ax_prop_value(node, "checked") {
        if checked.as_bool() == Some(true) || checked.as_str() == Some("true") {
            flags.push("checked".into());
        } else if checked.as_str() == Some("mixed") {
            flags.push("mixed".into());
        }
    }
    if let Some(expanded) = ax_bool_prop(node, "expanded") {
        flags.push(if expanded {
            "expanded".into()
        } else {
            "collapsed".into()
        });
    }
    if ax_bool_prop(node, "selected") == Some(true) {
        flags.push("selected".into());
    }
    if !flags.is_empty() {
        line.push_str(" [");
        line.push_str(&flags.join(","));
        line.push(']');
    }
    line
}

fn ax_str(field: Option<&Value>) -> Option<String> {
    let v = field?.get("value")?;
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn ax_prop_value<'a>(node: &'a Value, prop_name: &str) -> Option<&'a Value> {
    let props = node.get("properties")?.as_array()?;
    for p in props {
        if p.get("name").and_then(Value::as_str) == Some(prop_name) {
            return p.get("value").and_then(|v| v.get("value"));
        }
    }
    None
}

fn ax_bool_prop(node: &Value, prop_name: &str) -> Option<bool> {
    match ax_prop_value(node, prop_name)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s == "true" => Some(true),
        Value::String(s) if s == "false" => Some(false),
        _ => None,
    }
}

fn collapse_inline(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let trimmed = out.trim_end();
    if trimmed.len() <= max_bytes {
        trimmed.to_string()
    } else {
        let mut s = truncate_utf8(trimmed, max_bytes.saturating_sub(3));
        s.push_str("...");
        s
    }
}

fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "combobox"
            | "listbox"
            | "option"
            | "checkbox"
            | "radio"
            | "switch"
            | "slider"
            | "spinbutton"
            | "tab"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "treeitem"
            | "gridcell"
            | "password"
            | "disclosuretriangle"
            | "pop-up button"
            | "popupbutton"
            | "colorwell"
            | "date"
            | "datetime"
            | "time"
    )
}

fn is_landmark_role(role: &str) -> bool {
    matches!(
        role,
        "rootwebarea"
            | "main"
            | "navigation"
            | "banner"
            | "contentinfo"
            | "complementary"
            | "region"
            | "form"
            | "search"
            | "dialog"
            | "alertdialog"
            | "alert"
            | "status"
            | "heading"
            | "list"
            | "listitem"
            | "table"
            | "row"
            | "cell"
            | "columnheader"
            | "rowheader"
            | "article"
            | "tabpanel"
    )
}

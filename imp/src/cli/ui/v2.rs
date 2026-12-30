//! Deterministic static validator & schema for `*.layout.json` and 2-tier `WidgetManifest` (`clients/web/SPEC.md` §§6.3, 8.1).

use super::check::{check_regular_file_under_limit, check_widget_asset_file, CheckReport};
use super::drive::{has_proto_key, is_proto_key as is_proto};
use crate::runtime::stack::canonical_root_check;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path};

const MAX_LAYOUT_DEPTH: usize = 16;
const MAX_LAYOUT_BYTES: u64 = 128 * 1024;
const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_FREE_FLOATS: usize = 3;
/// Runtime `LayoutDocument` keys (`clients/web/core/layout.ts`); optional static `extends` is validated in
/// non-strict mode for preset-inheritance cycle checks and rejected as `E_UNKNOWN_KEY` under `--strict`.
const LAYOUT_DOC_KEYS_STRICT: &[&str] = &["schemaVersion", "id", "title", "root"];
const LAYOUT_DOC_KEYS: &[&str] = &["schemaVersion", "id", "title", "extends", "root"];
const LAYOUT_NODE_KEYS: &[&str] = &["id", "tag", "slot", "props", "children", "ref"];
const LAYOUT_PROP_KEYS: &[&str] = &[
    "widget", "label", "params", "pin", "orientation", "sizes", "minPx", "minSize",
    "collapsible", "collapsed", "breakpoints", "anchor", "offset", "width", "height",
    "minimized", "direction", "columns", "minColWidth", "gap", "keepAlive", "lazy",
    "value", "axis", "side",
];
const WIDGET_KEYS: &[&str] = &[
    "schemaVersion", "kind", "title", "description", "icon", "trust", "mode",
    "entry", "spec", "capabilities", "paramsSchema", "slot", "order",
];
const CAP_KEYS: &[&str] = &["capabilities", "reads", "writes", "tainted"];
const SPEC_DOC_KEYS: &[&str] = &[
    "schemaVersion", "id", "title", "capabilities", "queries", "commands", "form", "params", "nodes", "root",
];
const SPEC_NODE_KEYS: &[&str] = &[
    "id", "tag", "slot", "props", "children", "childIds", "when", "bind", "each", "on", "skeleton",
];

pub(super) fn parent_or_dot(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."))
}
fn is_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !is_proto(s)
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':'))
}
/// Matches `clients/web/core/mount.ts` `isValidNodeId` (`^[a-zA-Z][a-zA-Z0-9_-]{0,63}$`, non-proto).
fn is_mount_node_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 64 && !is_proto(s) && b[0].is_ascii_alphabetic()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}
/// Matches `clients/web/core/mount.ts` `isValidDocId` (`1..=96`, `.`-separated `isValidNodeId`, non-proto).
fn is_mount_doc_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 96 && !is_proto(s) && s.split('.').all(is_mount_node_id)
}
fn is_widget_spec_tag(tag: &str) -> bool {
    let Some(rest) = tag.strip_prefix("imp-") else { return false };
    !matches!(rest, "shell" | "pane" | "frame" | "confirm-gate")
        && rest.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && rest.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
fn is_widget_kind(s: &str) -> bool {
    let seg = |p: &str, max: usize| {
        let b = p.as_bytes();
        !b.is_empty() && b.len() <= max && b[0].is_ascii_lowercase()
            && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
    };
    !is_proto(s) && s.split_once('.').map_or_else(|| seg(s, 64), |(a, b)| seg(a, 32) && seg(b, 48))
}
fn is_valid_cap_scope(scope: &str) -> bool {
    let body = scope.strip_suffix(":*").unwrap_or(scope);
    !body.is_empty() && body.len() <= 96
        && body.split([':', '.']).all(|s| !s.is_empty() && !is_proto(s))
        && body.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}
fn is_read_cap(c: &str) -> bool {
    c == "ui.read" || c == "state.read" || c.strip_prefix("state.read:").is_some_and(is_valid_cap_scope)
}

/// Validates a canonical `clients/web/SPEC.md` v2.0 `Capability` (`clients/web/core/doors.ts`) under `'sandboxed'` trust.
pub(super) fn check_sandboxed_cap(c: &str) -> Result<(), &'static str> {
    if matches!(c, "agent.spawn" | "shell" | "plugin.action") || c.ends_with(":*") {
        return Err("capability forbidden for 'sandboxed' widget trust");
    }
    if matches!(c, "ui.read" | "ui.navigate" | "ui.select" | "ui.layout" | "ui.clipboard" | "state.read" | "state.write") {
        return Ok(());
    }
    if let Some((base, scope)) = c.split_once(':') {
        if matches!(base, "state.read" | "state.write" | "plugin.action") && is_valid_cap_scope(scope) {
            return Ok(());
        }
    }
    Err("unknown or invalid capability identifier")
}

fn check_keys(obj: &Map<String, Value>, allowed: &[&str], path: &str, rep: &mut CheckReport) {
    for k in obj.keys() {
        if is_proto(k) { rep.fail("E_PROTO_KEY", path, format!("forbidden prototype key '{k}'")); }
        else if !allowed.contains(&k.as_str()) { rep.fail("E_UNKNOWN_KEY", path, format!("unknown key '{k}'")); }
    }
}

pub(super) fn is_safe_rel_entry(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.starts_with('/') && !s.contains('\\')
        && !s.bytes().any(|b| b.is_ascii_control())
        && !s.split_once(':').is_some_and(|(sc, _)| !sc.is_empty() && sc.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')))
        && Path::new(s).components().all(|c| matches!(c, Component::Normal(os) if os.to_str().is_some_and(|p| !p.is_empty() && !is_proto(p))))
}

fn load_bounded_json(path: &Path, max_bytes: u64, rep: &mut CheckReport) -> Option<Map<String, Value>> {
    let label = path.display().to_string();
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_file() => m,
        Ok(_) => { rep.fail("E_PATH_TRAVERSAL", &label, "target must be a regular file (not symlink/dir)"); return None; }
        Err(e) => { rep.fail("E_NOT_FOUND", &label, format!("cannot stat file: {e}")); return None; }
    };
    if meta.len() > max_bytes {
        rep.fail("E_TOO_LARGE", &label, format!("file exceeds {max_bytes}-byte limit ({} bytes)", meta.len()));
        return None;
    }
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) => { rep.fail("E_INVALID_JSON", &label, format!("cannot read UTF-8: {e}")); return None; }
    };
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Object(m)) => Some(m),
        Ok(_) => { rep.fail("E_INVALID_JSON", &label, "top-level document must be a JSON object"); None }
        Err(e) => { rep.fail("E_INVALID_JSON", &label, format!("invalid JSON: {e}")); None }
    }
}

pub(super) fn check_layout_file(path: &Path, strict: bool, rep: &mut CheckReport) {
    let mut chain = BTreeSet::new();
    check_layout_inner(path, strict, &mut chain, rep);
}

fn check_layout_inner(path: &Path, strict: bool, chain: &mut BTreeSet<std::path::PathBuf>, rep: &mut CheckReport) {
    let label = path.display().to_string();
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !chain.insert(canon.clone()) {
        rep.fail("E_CYCLE", &label, "cyclic layout extends reference");
        return;
    }
    let Some(doc) = load_bounded_json(path, MAX_LAYOUT_BYTES, rep) else {
        chain.remove(&canon);
        return;
    };
    check_keys(&doc, if strict { LAYOUT_DOC_KEYS_STRICT } else { LAYOUT_DOC_KEYS }, &label, rep);
    if doc.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        rep.fail("E_INVALID_LAYOUT", &label, "schemaVersion must equal 1");
    }
    if !doc.get("id").and_then(Value::as_str).is_some_and(is_id) {
        rep.fail("E_INVALID_LAYOUT", &label, "id must be a valid non-empty identifier");
    }
    if !strict {
        if let Some(ext) = doc.get("extends") {
            match ext.as_str().filter(|s| is_safe_rel_entry(s) && s.ends_with(".layout.json")) {
                Some(rel) => {
                    let base = parent_or_dot(path);
                    let target = base.join(rel);
                    if let Err(e) = canonical_root_check(&target, base) {
                        rep.fail("E_PATH_TRAVERSAL", &label, format!("extends escapes layout directory: {e}"));
                    } else {
                        check_layout_inner(&target, strict, chain, rep);
                    }
                }
                None => rep.fail("E_PATH_TRAVERSAL", &label, "extends must be a confined relative *.layout.json path"),
            }
        }
    }
    let mut st = LayoutWalk::default();
    match doc.get("root") {
        Some(root) => walk_layout(root, 0, "", &label, &mut st, rep),
        None => rep.fail("E_INVALID_LAYOUT", &label, "missing required 'root' LayoutNode"),
    }
    chain.remove(&canon);
}

#[derive(Default)]
struct LayoutWalk { seen: BTreeSet<String>, stack: BTreeSet<String>, floats: usize }

fn walk_layout(node: &Value, depth: usize, parent_tag: &str, path: &str, st: &mut LayoutWalk, rep: &mut CheckReport) {
    let Some(obj) = node.as_object() else { rep.fail("E_INVALID_LAYOUT", path, "layout node must be an object"); return; };
    check_keys(obj, LAYOUT_NODE_KEYS, path, rep);
    if let Some(r) = obj.get("ref").and_then(Value::as_str) {
        let code = if st.stack.contains(r) { "E_CYCLE" } else { "E_INVALID_LAYOUT" };
        rep.fail(code, path, format!("cyclic or unsupported node ref '{r}'"));
        return;
    }
    let Some(id) = obj.get("id").and_then(Value::as_str).filter(|s| is_id(s)) else {
        rep.fail("E_INVALID_LAYOUT", path, "layout node requires valid 'id'");
        return;
    };
    let npath = format!("{path}#{id}");
    if depth > MAX_LAYOUT_DEPTH { rep.fail("E_MAX_DEPTH", &npath, format!("layout exceeds max depth {MAX_LAYOUT_DEPTH}")); return; }
    if st.stack.contains(id) { rep.fail("E_CYCLE", &npath, format!("cyclic layout node id '{id}'")); return; }
    if !st.seen.insert(id.to_string()) { rep.fail("E_DUPLICATE_ID", &npath, format!("duplicate layout node id '{id}'")); return; }
    let tag = obj.get("tag").and_then(Value::as_str).unwrap_or("");
    if !matches!(tag, "imp-shell" | "imp-split" | "imp-grid" | "imp-stack" | "imp-tabs" | "imp-pane" | "imp-scroll") {
        rep.fail("E_INVALID_LAYOUT", &npath, format!("invalid layout tag '{tag}'"));
        return;
    }
    let slot = obj.get("slot").and_then(Value::as_str);
    if obj.contains_key("slot") && !slot.is_some_and(|s| parent_tag == "imp-shell" && matches!(s, "topbar" | "rail" | "main" | "drawer" | "bottombar" | "float")) {
        rep.fail("E_INVALID_LAYOUT", &npath, "slot only valid on direct imp-shell children");
    }
    let props = match obj.get("props") {
        Some(Value::Object(p)) => { check_keys(p, LAYOUT_PROP_KEYS, &npath, rep); Some(p) }
        Some(_) => { rep.fail("E_INVALID_LAYOUT", &npath, "props must be an object"); None }
        None => None,
    };
    if let Some(p) = props {
        if p.get("params").is_some_and(|v| !v.is_object() || has_proto_key(v, 0)) {
            rep.fail("E_PROTO_KEY", &npath, "params must be a safe JSON object");
        }
        if let Some(pin) = p.get("pin") {
            let ok = pin.as_str().is_some_and(|s| matches!(s, "none" | "docked" | "viewport") || (s == "global" && tag == "imp-pane" && slot == Some("float")));
            if !ok { rep.fail("E_INVALID_PIN", &npath, "invalid pin value for node/slot"); }
        }
        if slot == Some("float") && p.get("anchor").and_then(Value::as_str) == Some("free") {
            st.floats += 1;
            if st.floats > MAX_FREE_FLOATS { rep.fail("E_MAX_FREE_FLOATS", &npath, format!("exceeds max {MAX_FREE_FLOATS} free floating panes")); }
        }
    }
    let children = match obj.get("children") {
        Some(Value::Array(a)) => a.as_slice(),
        Some(_) => { rep.fail("E_INVALID_LAYOUT", &npath, "children must be an array"); &[] }
        None => &[],
    };
    if tag == "imp-pane"
        && (!children.is_empty() || !props.and_then(|p| p.get("widget")).and_then(Value::as_str).is_some_and(is_widget_kind))
    {
        rep.fail("E_INVALID_LAYOUT", &npath, "imp-pane requires valid props.widget and no children");
    }
    if tag == "imp-split" {
        if children.is_empty() { rep.fail("E_INVALID_LAYOUT", &npath, "imp-split requires children"); }
        if let Some(sz) = props.and_then(|p| p.get("sizes")) {
            let ok = sz.as_array().is_some_and(|a| a.len() == children.len() && (
                (a.iter().all(|x| x.as_f64().is_some_and(|n| n > 0.0 && n <= 1.0))
                    && (a.iter().filter_map(Value::as_f64).sum::<f64>() - 1.0).abs() <= 1e-4)
                || (a.iter().all(|x| x.as_str().is_some_and(valid_track))
                    && (!a.iter().all(|x| x.as_str().is_some_and(|s| s.trim().ends_with('%')))
                        || (a.iter().filter_map(|x| x.as_str()?.trim().strip_suffix('%')?.parse::<f64>().ok()).sum::<f64>() - 100.0).abs() <= 1e-2))
            ));
            if !ok { rep.fail("E_SPLIT_RATIO", &npath, "imp-split sizes must match children and sum to 1.0 (or 100%)"); }
            else if let (Some(sa), Some(ma)) = (sz.as_array(), props.and_then(|p| p.get("minSize")).and_then(Value::as_array)) {
                if ma.len() != children.len() || ma.iter().zip(sa).any(|(m, s)| {
                    !m.as_f64().is_some_and(|mv| mv > 0.0 && mv <= 1.0 && s.as_f64().is_none_or(|sv| sv + 1e-6 >= mv))
                }) {
                    rep.fail("E_MIN_SIZE", &npath, "imp-split minSize violates child count or sizes");
                }
            }
        }
    }
    st.stack.insert(id.to_string());
    for c in children { walk_layout(c, depth + 1, tag, path, st, rep); }
    st.stack.remove(id);
}

fn valid_track(s: &str) -> bool {
    let t = s.trim();
    ["px", "fr", "%"].iter().find_map(|u| t.strip_suffix(u)).and_then(|n| n.parse::<f64>().ok()).is_some_and(|v| v > 0.0 && v.is_finite())
}

pub(super) fn check_widget_manifest_file(path: &Path, count_widget: bool, rep: &mut CheckReport) {
    let label = path.display().to_string();
    if count_widget { rep.widgets_checked += 1; }
    let Some(doc) = load_bounded_json(path, MAX_MANIFEST_BYTES, rep) else { return };
    check_keys(&doc, WIDGET_KEYS, &label, rep);
    if doc.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        rep.fail("E_INVALID_MANIFEST", &label, "schemaVersion must equal 1");
    }
    if !doc.get("kind").and_then(Value::as_str).is_some_and(is_widget_kind) {
        rep.fail("E_INVALID_MANIFEST", &label, "kind must match '<ns>.<name>' lowercase identifier");
    }
    if !doc.get("title").and_then(Value::as_str).is_some_and(|t| !t.trim().is_empty() && !t.chars().any(char::is_control)) {
        rep.fail("E_INVALID_MANIFEST", &label, "title must be a non-empty printable string");
    }
    if let Some(trust) = doc.get("trust") {
        if trust.as_str() != Some("sandboxed") {
            rep.fail("E_TRUST_DENIED", &label, format!("user/plugin widget trust must be 'sandboxed' (got {trust}; 'first-party' escalation forbidden)"));
        }
    }
    let mode = doc.get("mode").and_then(Value::as_str).unwrap_or("");
    match mode {
        "module" => rep.fail("E_TRUST_DENIED", &label, "mode 'module' requires 'first-party' trust; use 'spec' or 'frame'"),
        "frame" | "spec" => {}
        _ => rep.fail("E_INVALID_MANIFEST", &label, "mode must be 'spec' or 'frame'"),
    }
    if doc.get("paramsSchema").is_some_and(|v| has_proto_key(v, 0)) {
        rep.fail("E_PROTO_KEY", &label, "paramsSchema contains forbidden prototype key");
    }
    if mode == "frame" || doc.contains_key("entry") {
        match doc.get("entry").and_then(Value::as_str).filter(|s| is_safe_rel_entry(s)) {
            Some(rel) => {
                let root = parent_or_dot(path);
                let entry = root.join(rel);
                if let Err(e) = canonical_root_check(&entry, root) {
                    rep.fail("E_PATH_TRAVERSAL", &label, format!("entry '{rel}' escapes widget root: {e}"));
                } else if let Err(e) = check_regular_file_under_limit(&entry) {
                    rep.fail("E_PATH_TRAVERSAL", &label, e);
                } else {
                    check_widget_asset_file(&entry, rep);
                }
            }
            None => rep.fail("E_PATH_TRAVERSAL", &label, "entry must be a confined relative path (no '..', '/', '\\', or URL scheme)"),
        }
    }
    if mode == "spec" {
        match doc.get("spec") {
            Some(Value::Object(spec)) if !has_proto_key(doc.get("spec").unwrap_or(&Value::Null), 0) => {
                check_spec_document(spec, &label, rep);
            }
            Some(v) if has_proto_key(v, 0) => rep.fail("E_PROTO_KEY", &label, "spec contains forbidden prototype key"),
            _ => rep.fail("E_INVALID_MANIFEST", &label, "mode 'spec' requires safe inline spec UiDocument object"),
        }
    }
    match doc.get("capabilities").and_then(Value::as_object) {
        Some(cm) => check_cap_manifest(cm, &label, rep),
        None => rep.fail("E_CAPABILITY_DENIED", &label, "missing required capabilities manifest object"),
    }
}

fn check_spec_node(node: &Value, depth: usize, path: &str, seen: &mut BTreeSet<String>, rep: &mut CheckReport) -> bool {
    if depth > 12 { rep.fail("E_MAX_DEPTH", path, "spec UiDocument exceeds widget max depth 12"); return false; }
    let Some(obj) = node.as_object() else { rep.fail("E_INVALID_DOC", path, "spec UiNode must be an object"); return false; };
    check_keys(obj, SPEC_NODE_KEYS, path, rep);
    let Some(id) = obj.get("id").and_then(Value::as_str).filter(|s| is_mount_node_id(s)) else {
        rep.fail("E_INVALID_DOC", path, "spec UiNode requires valid 'id' (^[a-zA-Z][a-zA-Z0-9_-]{0,63}$)");
        return false;
    };
    if !seen.insert(id.to_string()) { rep.fail("E_DUPLICATE_ID", path, format!("duplicate spec UiNode id '{id}'")); return false; }
    if !obj.get("tag").and_then(Value::as_str).is_some_and(is_widget_spec_tag) {
        rep.fail("E_DISALLOWED_TAG", path, format!("spec UiNode '{id}' requires an allowed widget '<imp-*>' tag"));
        return false;
    }
    if obj.contains_key("children") && obj.contains_key("childIds") {
        rep.fail("E_INVALID_DOC", path, format!("spec UiNode '{id}' cannot specify both children and childIds"));
        return false;
    }
    if obj.get("props").is_some_and(|v| !v.is_object()) {
        rep.fail("E_INVALID_DOC", path, format!("spec UiNode '{id}' props must be an object"));
        return false;
    }
    match obj.get("children") {
        None => true,
        Some(Value::Array(ch)) => {
            let mut ok = true;
            for c in ch {
                ok &= check_spec_node(c, depth + 1, path, seen, rep);
            }
            ok
        }
        Some(_) => { rep.fail("E_INVALID_DOC", path, format!("spec UiNode '{id}' children must be an array")); false }
    }
}

fn check_spec_document(spec: &Map<String, Value>, path: &str, rep: &mut CheckReport) {
    let before = rep.errors.len();
    check_keys(spec, SPEC_DOC_KEYS, path, rep);
    if spec.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        rep.fail("E_INVALID_DOC", path, "spec UiDocument schemaVersion must equal 1");
    }
    if !spec.get("id").and_then(Value::as_str).is_some_and(is_mount_doc_id) {
        rep.fail("E_INVALID_DOC", path, "spec UiDocument requires valid 'id' (clients/web/core/mount.ts::isValidDocId)");
    }
    if spec.get("title").is_some_and(|v| !v.is_string()) { rep.fail("E_INVALID_DOC", path, "spec UiDocument title must be a string"); }
    if let Some(cm) = spec.get("capabilities") {
        match cm.as_object() {
            Some(m) => check_cap_manifest(m, path, rep),
            None => rep.fail("E_INVALID_DOC", path, "spec UiDocument capabilities must be an object"),
        }
    }
    let mut seen = BTreeSet::new();
    if let Some(nodes) = spec.get("nodes") {
        match nodes.as_array() {
            Some(arr) => { for n in arr { check_spec_node(n, 0, path, &mut seen, rep); } }
            None => rep.fail("E_INVALID_DOC", path, "spec UiDocument nodes must be an array of UiNode"),
        }
    }
    match spec.get("root") {
        Some(r @ Value::Object(_)) => { check_spec_node(r, 0, path, &mut seen, rep); }
        Some(Value::String(rid)) if is_mount_node_id(rid) => {
            if !seen.contains(rid.as_str()) {
                rep.fail("E_INVALID_DOC", path, format!("spec UiDocument root '{rid}' missing from nodes array"));
            }
        }
        _ => rep.fail("E_INVALID_DOC", path, "spec UiDocument requires root UiNode object or valid root node id"),
    }
    if rep.errors.len() == before { rep.uses_theme_vars = true; }
}

fn check_cap_manifest(cm: &Map<String, Value>, path: &str, rep: &mut CheckReport) {
    check_keys(cm, CAP_KEYS, path, rep);
    let Some(caps) = cm.get("capabilities").and_then(Value::as_array) else {
        rep.fail("E_CAPABILITY_DENIED", path, "capabilities.capabilities must be an array");
        return;
    };
    let tainted = match cm.get("tainted") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => { rep.fail("E_CAPABILITY_DENIED", path, "capabilities.tainted must be a boolean"); false }
    };
    let mut cap_strs = Vec::new();
    for raw in caps {
        let Some(c) = raw.as_str() else { rep.fail("E_CAPABILITY_DENIED", path, "capability entry must be a string"); continue; };
        if let Err(reason) = check_sandboxed_cap(c) {
            rep.fail("E_CAPABILITY_DENIED", path, format!("invalid capability '{c}': {reason}"));
        } else if tainted && !is_read_cap(c) {
            rep.fail("E_TAINT_BLOCKED", path, format!("tainted manifest forbids non-read capability '{c}'"));
        }
        cap_strs.push(c);
    }
    for (field, needed) in [("reads", "state.read"), ("writes", "state.write")] {
        let has_cap = cap_strs.contains(&needed);
        match cm.get(field) {
            Some(Value::Array(list)) => {
                if has_cap && list.is_empty() { rep.fail("E_CAPABILITY_DENIED", path, format!("{needed} requires non-empty '{field}' scope")); }
                if tainted && field == "writes" && !list.is_empty() {
                    rep.fail("E_TAINT_BLOCKED", path, "tainted manifest forbids non-empty writes scope");
                }
                for item in list {
                    let ok = item.as_str().is_some_and(|s| {
                        !s.is_empty() && !s.contains('*') && !is_proto(s) && !s.bytes().any(|b| b.is_ascii_control())
                    });
                    if !ok { rep.fail("E_CAPABILITY_DENIED", path, format!("invalid or wildcard '{field}' scope entry {item}")); }
                }
            }
            Some(_) => rep.fail("E_CAPABILITY_DENIED", path, format!("capabilities.{field} must be an array of strings")),
            None if has_cap => rep.fail("E_CAPABILITY_DENIED", path, format!("{needed} requires explicit '{field}' scope")),
            None => {}
        }
    }
}

pub(super) fn v2_schema_sections() -> Value {
    json!({
        "widget_trust": ["first-party", "sandboxed"],
        "capability_manifest": {
            "properties": { "capabilities": { "type": "array" }, "reads": { "type": "array" }, "writes": { "type": "array" }, "tainted": { "type": "boolean" } },
            "capabilities": ["ui.read", "ui.navigate", "ui.select", "ui.layout", "ui.clipboard", "state.read", "state.read:<scope>", "state.write", "state.write:<scope>", "plugin.action", "plugin.action:<id>", "agent.spawn", "shell"],
            "sandboxed_denied": ["agent.spawn", "shell", "plugin.action", "*:*"],
            "tainted_allowed": ["ui.read", "state.read", "state.read:<scope>"]
        },
        "widget_manifest": {
            "schema_version": 1,
            "default_trust": "sandboxed",
            "modes": ["spec", "frame", "module"],
            "required": ["schemaVersion", "kind", "title", "mode", "capabilities"],
            "user_dir": "~/.config/impromptu/ui/widgets/<name>/widget.json"
        },
        "layout_document": {
            "schema_version": 1,
            "max_depth": MAX_LAYOUT_DEPTH,
            "max_free_floats": MAX_FREE_FLOATS,
            "tags": ["imp-shell", "imp-split", "imp-grid", "imp-stack", "imp-tabs", "imp-pane", "imp-scroll"],
            "slots": ["topbar", "rail", "main", "drawer", "bottombar", "float"],
            "pins": ["none", "docked", "viewport", "global"],
            "required": ["schemaVersion", "id", "root"]
        },
        "ui_drive": {
            "auth_env": "IMP_TURN_TOKEN",
            "auth_header": "x-imp-turn-token",
            "sse_event": "ui_drive_req",
            "max_projected_tools": 32,
            "max_body_bytes": 65536,
            "doors": ["read", "two-way", "one-way"],
            "endpoints": ["/api/ui/clients", "/api/ui/state", "/api/ui/tools", "/api/ui/call", "/api/ui/drive_reply"],
            "exit_codes": { "E_INVALID_ARGS": 2, "E_AMBIGUOUS_CLIENT": 3, "E_STALE_TARGET": 4, "E_HUMAN_ACTIVE": 5, "E_TAINTED": 6, "E_NO_UI_CLIENT": 7, "E_ABORTED": 8 }
        }
    })
}

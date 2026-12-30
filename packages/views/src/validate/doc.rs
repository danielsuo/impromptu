//! Fail-closed `imp.doc@1` (`UiDocument`) validator aligned 1:1 with
//! `clients/web/src/view_compiler.rs`, `clients/web/core/mount.ts`, and
//! `clients/web/skills/views/scripts/validate_view.py`.

use super::*;

const MAX_BINDING_DEPTH: usize = 3;
const MAX_BINDING_ARGS: usize = 16;
const MAX_BINDING_SEGMENTS: usize = 8;
const MAX_KEY_SEGMENTS: usize = 4;
const MAX_LITERAL_DEPTH: usize = 8;

const BINDING_SCOPES: &[&str] = &[
    "query", "node", "item", "form", "param", "local", "args", "event", "sync",
];
const BINDING_FNS: &[&str] = &[
    "eq", "ne", "gt", "gte", "lt", "lte", "in", "and", "or", "not", "if", "coalesce", "count",
    "get",
];
const BINDING_HINT: &str =
    "Use {\"$ref\": \"<scope>.<path>\"} (query|node|item|form|param|local|args|event|sync) or {\"$fn\": \"eq|ne|gt|gte|lt|lte|in|and|or|not|if|coalesce|count|get\", \"args\": [...]}.";

struct ModeLimits {
    max_bytes: usize,
    max_nodes: usize,
    max_depth: usize,
    max_queries: usize,
    denied_tags: &'static [&'static str],
}

fn mount_mode_limits(mode: MountMode) -> ModeLimits {
    match mode {
        MountMode::Inline => ModeLimits {
            max_bytes: 32_768,
            max_nodes: 64,
            max_depth: 8,
            max_queries: 4,
            denied_tags: &[
                "imp-shell",
                "imp-pane",
                "imp-split",
                "imp-grid",
                "imp-frame",
                "imp-confirm-gate",
            ],
        },
        MountMode::Widget => ModeLimits {
            max_bytes: 98_304,
            max_nodes: 256,
            max_depth: 12,
            max_queries: 12,
            denied_tags: &["imp-shell", "imp-pane", "imp-frame", "imp-confirm-gate"],
        },
        MountMode::Layout => ModeLimits {
            max_bytes: 262_144,
            max_nodes: 1024,
            max_depth: 16,
            max_queries: 24,
            denied_tags: &["imp-frame", "imp-confirm-gate"],
        },
    }
}

#[derive(Clone, Copy)]
struct DocBindCtx<'a> {
    queries: &'a BTreeSet<String>,
    params: &'a BTreeSet<String>,
    in_each: bool,
    allow_nested: bool,
}

#[derive(Clone, Copy)]
struct DocNodeCtx<'a> {
    mode: MountMode,
    limits: &'a ModeLimits,
    bind: DocBindCtx<'a>,
}

fn is_valid_doc_node_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_NODE_ID_LEN
        && !is_proto_segment(raw)
        && bytes[0].is_ascii_alphabetic()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn is_valid_doc_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_DOC_ID_LEN
        && !is_proto_segment(raw)
        && raw.split('.').all(is_valid_doc_node_id)
}

fn is_valid_command_id(raw: &str) -> bool {
    if is_proto_segment(raw) || matches!(raw, "ui.inspect" | "ui.act" | "ui.call") {
        return false;
    }
    let segs: Vec<&str> = raw.split('.').collect();
    if segs.len() < 2 {
        return false;
    }
    for seg in &segs {
        let bytes = seg.as_bytes();
        if bytes.is_empty()
            || is_proto_segment(seg)
            || !bytes[0].is_ascii_lowercase()
            || !bytes[1..]
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        {
            return false;
        }
    }
    let tool_len = raw.len() + (segs.len() - 1);
    (2..=64).contains(&tool_len)
}

fn is_valid_call_method(method: &str) -> bool {
    let mut segs = method.split('.');
    let valid_seg = |s: &str| {
        let mut b = s.bytes();
        b.next().is_some_and(|c| c.is_ascii_alphabetic())
            && b.all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
            && !is_proto_segment(s)
    };
    method.len() <= 128
        && segs.next().is_some_and(valid_seg)
        && segs.clone().next().is_some()
        && segs.all(valid_seg)
}

fn is_valid_doc_prop_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty()
        || is_proto_segment(key)
        || !bytes[0].is_ascii_alphabetic()
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return false;
    }
    let low = key.to_ascii_lowercase();
    if low.len() > 2
        && low.starts_with("on")
        && low.as_bytes()[2..].iter().all(u8::is_ascii_alphabetic)
    {
        return false;
    }
    !DISALLOWED_PROP_KEYS.contains(&low.as_str())
}

fn is_camel_aria_prop(key: &str) -> bool {
    key.len() > 4 && key.starts_with("aria") && key.as_bytes()[4].is_ascii_uppercase()
}

fn kebab_aria_hint(key: &str) -> String {
    let rest = key[4..].to_ascii_lowercase();
    format!("Use kebab-case 'aria-{rest}' (mountDocument writes scalar props via setAttribute).")
}

fn is_url_prop_key(key: &str) -> bool {
    let (bytes, low) = (key.as_bytes(), key.to_ascii_lowercase());
    ["href", "src", "url", "action", "formaction", "poster"]
        .iter()
        .any(|suf| {
            low.ends_with(suf) && {
                let n = bytes.len() - suf.len();
                n == 0 || bytes[n - 1].is_ascii_alphabetic() || matches!(bytes[n - 1], b'_' | b'-')
            }
        })
}

fn is_safe_url(raw: &str) -> bool {
    let t = raw.trim();
    let b = t.as_bytes();
    if b.is_empty() || b.iter().any(|c| *c <= 0x1f || *c == 0x7f) || b[0] == b'\\' {
        return false;
    }
    if b[0] == b'/' {
        return b.get(1).is_none_or(|c| *c != b'/' && *c != b'\\');
    }
    if matches!(t, "." | "..")
        || t.starts_with("./")
        || t.starts_with("../")
        || matches!(b[0], b'?' | b'#')
    {
        return true;
    }
    if let Some(colon) = t.find(':') {
        let sc = &t[..colon];
        if !sc.is_empty()
            && sc.as_bytes()[0].is_ascii_alphabetic()
            && sc.as_bytes()[1..]
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
        {
            let (low, rest) = (sc.to_ascii_lowercase(), &t[colon + 1..]);
            return (matches!(low.as_str(), "http" | "https")
                && rest.strip_prefix("//").is_some_and(|h| {
                    !h.is_empty() && !matches!(h.as_bytes()[0], b'/' | b'\\' | b'?' | b'#')
                }))
                || (low == "mailto" && !rest.is_empty());
        }
        return t.find(['/', '?', '#']).is_some_and(|d| d < colon);
    }
    true
}

fn ok_dotted_path(raw: &str, max_segs: usize, require_scope: bool) -> bool {
    if raw.is_empty() {
        return false;
    }
    let segs: Vec<&str> = raw.split('.').collect();
    segs.len() >= if require_scope { 2 } else { 1 }
        && segs.len() <= max_segs
        && (!require_scope || BINDING_SCOPES.contains(&segs[0]))
        && segs.iter().all(|s| !s.is_empty() && !is_proto_segment(s))
}

fn is_valid_node_order_field(field: &str) -> bool {
    matches!(field, "updated_at" | "id")
        || (field.starts_with("body.")
            && field.split('.').all(|s| !s.is_empty() && !is_proto_segment(s)))
}

fn is_sql_scalar(val: &Value) -> bool {
    match val {
        Value::Null | Value::Bool(_) | Value::String(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        _ => false,
    }
}

fn is_binding_expr(val: &Value) -> bool {
    val.as_object()
        .is_some_and(|m| m.contains_key("$ref") || m.contains_key("$fn"))
}

fn check_literal(val: &Value, depth: usize, ctx: DocBindCtx<'_>) -> Result<(), (String, String)> {
    if depth > MAX_LITERAL_DEPTH {
        return Err(("literal exceeds max nesting depth 8".into(), BINDING_HINT.into()));
    }
    match val {
        Value::Number(n) if n.as_f64().is_none_or(|f| !f.is_finite()) => {
            Err(("non-finite number in binding or prop".into(), BINDING_HINT.into()))
        }
        Value::Array(arr) => {
            for item in arr {
                if ctx.allow_nested && is_binding_expr(item) {
                    check_binding_or_lit(item, 0, ctx)?;
                } else {
                    check_literal(item, depth + 1, ctx)?;
                }
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                if is_proto_segment(k) {
                    return Err((format!("prototype key '{k}' is forbidden"), BINDING_HINT.into()));
                }
                if k.starts_with('$') {
                    let msg = if matches!(k.as_str(), "$ref" | "$fn") {
                        format!("nested binding key '{k}' is not evaluated inside literal props")
                    } else {
                        format!("unknown binding operator '{k}'")
                    };
                    return Err((msg, BINDING_HINT.into()));
                }
                if ctx.allow_nested && is_binding_expr(v) {
                    check_binding_or_lit(v, 0, ctx)?;
                } else {
                    check_literal(v, depth + 1, ctx)?;
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn check_ref_scope(raw: &str, ctx: DocBindCtx<'_>) -> Result<(), (String, String)> {
    let segs: Vec<&str> = raw.split('.').collect();
    match segs[0] {
        "query" => {
            let qname = segs[1];
            if !ctx.queries.contains(qname) {
                return Err((
                    format!("binding references undeclared query '{qname}'"),
                    format!("Declare 'queries.{qname}' or fix the '$ref' name."),
                ));
            }
            if let Some(sub) = segs.get(2) {
                if !sub.bytes().all(|b| b.is_ascii_digit()) {
                    return Err((
                        format!("'query.{qname}' is an array of items, not an object (got '.{sub}')"),
                        format!("Use 'query.{qname}' directly (or a numeric index like 'query.{qname}.0')."),
                    ));
                }
            }
            Ok(())
        }
        "param" => {
            let rest = &raw["param.".len()..];
            if !ctx.params.contains(segs[1]) && !ctx.params.contains(rest) {
                return Err((
                    format!("binding references undeclared param '{}'", segs[1]),
                    format!("Declare 'params.{}': {{\"default\": \"\"}}.", segs[1]),
                ));
            }
            Ok(())
        }
        "item" if !ctx.in_each => Err((
            format!("'item.*' binding '{raw}' is only valid inside each.template"),
            "Move the binding inside an 'each.template' node or bind 'query.<name>.0.*'.".into(),
        )),
        _ => Ok(()),
    }
}

fn check_binding_or_lit(
    val: &Value,
    depth: usize,
    ctx: DocBindCtx<'_>,
) -> Result<(), (String, String)> {
    let Some(obj) = val.as_object().filter(|m| m.contains_key("$ref") || m.contains_key("$fn")) else {
        return check_literal(val, 0, ctx);
    };
    let (has_ref, has_fn) = (obj.contains_key("$ref"), obj.contains_key("$fn"));
    if has_ref && has_fn {
        return Err(("binding cannot combine '$ref' and '$fn'".into(), BINDING_HINT.into()));
    }
    if has_ref {
        if depth > MAX_BINDING_DEPTH {
            return Err(("binding exceeds max depth 3".into(), BINDING_HINT.into()));
        }
        if let Some(bad) = obj
            .keys()
            .find(|k| !matches!(k.as_str(), "$ref" | "fallback" | "format" | "unit" | "tz"))
        {
            return Err((
                format!("unknown '$ref' field '{bad}'"),
                "Allowed '$ref' keys: $ref, fallback, format, unit, tz.".into(),
            ));
        }
        let Some(r) = obj
            .get("$ref")
            .and_then(Value::as_str)
            .filter(|r| ok_dotted_path(r, MAX_BINDING_SEGMENTS, true))
        else {
            return Err(("invalid '$ref' path".into(), BINDING_HINT.into()));
        };
        check_ref_scope(r, ctx)?;
        if let Some(fb) = obj.get("fallback") {
            check_literal(fb, 0, DocBindCtx { allow_nested: false, ..ctx })?;
        }
        for k in ["format", "unit", "tz"] {
            if obj.get(k).is_some_and(|v| !v.is_string()) {
                return Err((format!("'$ref' field '{k}' must be a string"), BINDING_HINT.into()));
            }
        }
        return Ok(());
    }
    if let Some(bad) = obj.keys().find(|k| !matches!(k.as_str(), "$fn" | "args")) {
        return Err((
            format!("unknown '$fn' field '{bad}'"),
            "Allowed '$fn' keys: $fn, args.".into(),
        ));
    }
    let (Some(fn_name), Some(args)) = (
        obj.get("$fn").and_then(Value::as_str),
        obj.get("args").and_then(Value::as_array),
    ) else {
        return Err(("'$fn' requires string '$fn' and array 'args'".into(), BINDING_HINT.into()));
    };
    if depth >= MAX_BINDING_DEPTH {
        return Err(("binding exceeds max depth 3".into(), BINDING_HINT.into()));
    }
    if !BINDING_FNS.contains(&fn_name) {
        return Err((format!("unknown binding function '{fn_name}'"), BINDING_HINT.into()));
    }
    if args.len() > MAX_BINDING_ARGS {
        return Err((
            format!("'$fn' args length {} exceeds {MAX_BINDING_ARGS}", args.len()),
            BINDING_HINT.into(),
        ));
    }
    let arg_ctx = DocBindCtx { allow_nested: false, ..ctx };
    for arg in args {
        check_binding_or_lit(arg, depth + 1, arg_ctx)?;
    }
    Ok(())
}

fn validate_required_binding(
    val: &Value,
    path: &str,
    label: &str,
    ctx: DocBindCtx<'_>,
    col: &mut Collector,
) {
    if !is_binding_expr(val) {
        let msg = match check_literal(val, 0, DocBindCtx { allow_nested: false, ..ctx }) {
            Err((m, _)) => format!("invalid {label} binding: {m}"),
            Ok(()) => format!("{label} must be a BindingExpr object ('$ref' or '$fn'), not a literal"),
        };
        col.err(path, "E_INVALID_BINDING", msg, Some(BINDING_HINT));
    } else if let Err((msg, hint)) = check_binding_or_lit(val, 0, ctx) {
        col.err(path, "E_INVALID_BINDING", format!("invalid {label} binding: {msg}"), Some(&hint));
    }
}

fn scope_matches(pat: &str, scope: &str) -> bool {
    pat == "*"
        || pat == scope
        || pat
            .strip_suffix('*')
            .is_some_and(|p| p.ends_with(':') && scope.starts_with(p))
}

fn has_read_cap(caps: &[String], scope: &str) -> bool {
    caps.iter().any(|c| {
        c == "state.read"
            || c.strip_prefix("state.read:")
                .is_some_and(|p| scope_matches(p, scope))
    })
}

/// Checks that `manifest` grants read access to every query scope, matching
/// `clients/web/core/doors.ts::canRead` (when `derive_missing_reads` is true, omitted
/// `reads` derives from `state.read[:scope]` like `resolveEffectiveManifest`).
pub fn validate_query_read_scopes(
    manifest: &ViewCapabilityManifest,
    scopes: &BTreeSet<String>,
    path: &str,
    derive_missing_reads: bool,
    col: &mut Collector,
) {
    for scope in scopes {
        let cap_ok = has_read_cap(&manifest.capabilities, scope);
        let reads_ok = match &manifest.reads {
            Some(rs) => rs.iter().any(|p| scope_matches(p, scope)),
            None => derive_missing_reads && cap_ok,
        };
        if !cap_ok || !reads_ok {
            let cap_hint = if scope == "*" {
                "state.read".to_string()
            } else {
                format!("state.read:{scope}")
            };
            let hint = format!(
                "Add '{cap_hint}' to capabilities and '{scope}' to capabilities.reads."
            );
            col.err(
                format!("{path}.reads"),
                ERR_CAPABILITY_DENIED,
                format!("capabilities do not grant read scope '{scope}' required by queries"),
                Some(&hint),
            );
        }
    }
}

fn validate_tag_list(qm: &Map<String, Value>, key: &str, qp: &str, col: &mut Collector) -> Vec<String> {
    let Some(val) = qm.get(key) else {
        return Vec::new();
    };
    let Some(arr) = val.as_array() else {
        col.err(format!("{qp}.{key}"), "E_INVALID_DOC", format!("'{key}' must be a string array"), None);
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, item) in arr.iter().enumerate() {
        match item.as_str() {
            Some(s) if !s.is_empty() && !is_proto_segment(s) => out.push(s.to_string()),
            _ => col.err(
                format!("{qp}.{key}[{i}]"),
                "E_INVALID_DOC",
                format!("'{key}' entries must be non-empty non-prototype strings"),
                None,
            ),
        }
    }
    out
}

fn validate_table_filters(val: &Value, qp: &str, col: &mut Collector) {
    let Some(arr) = val.as_array() else {
        col.err(format!("{qp}.filters"), "E_INVALID_DOC", "'filters' must be an array", None);
        return;
    };
    for (fi, flt) in arr.iter().enumerate() {
        let fp = format!("{qp}.filters[{fi}]");
        let Some(fm) = flt.as_object() else {
            col.err(&fp, "E_INVALID_DOC", "UiTableFilter must be an object", None);
            continue;
        };
        let op = fm.get("op").and_then(Value::as_str).unwrap_or("");
        let check_col = |c: &mut Collector| {
            if !fm.get("col").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && !is_proto_segment(s)) {
                c.err(format!("{fp}.col"), "E_INVALID_DOC", "filter 'col' must be a non-empty string", None);
            }
        };
        match op {
            "eq" | "ne" | "lt" | "lte" | "gt" | "gte" | "like" => {
                check_exact_keys(fm, &["op", "col", "val"], &["op", "col", "val"], &fp, col);
                check_col(col);
                if fm.get("val").is_some_and(|v| !is_sql_scalar(v)) {
                    col.err(format!("{fp}.val"), "E_INVALID_DOC", "filter 'val' must be a scalar (string|number|boolean|null)", None);
                }
            }
            "in" => {
                check_exact_keys(fm, &["op", "col", "vals"], &["op", "col", "vals"], &fp, col);
                check_col(col);
                if !fm.get("vals").and_then(Value::as_array).is_some_and(|a| a.iter().all(is_sql_scalar)) {
                    col.err(format!("{fp}.vals"), "E_INVALID_DOC", "filter 'vals' must be an array of scalars", None);
                }
            }
            "is_null" | "is_not_null" => {
                check_exact_keys(fm, &["op", "col"], &["op", "col"], &fp, col);
                check_col(col);
            }
            _ => col.err(&fp, "E_INVALID_DOC", format!("invalid UiTableFilter op '{op}'"), None),
        }
    }
}

fn validate_doc_queries(
    queries_val: &Value,
    path: &str,
    limits: &ModeLimits,
    meta: &mut SpecValidationMeta,
    col: &mut Collector,
) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Some(qmap) = queries_val.as_object() else {
        col.err(format!("{path}.queries"), "E_INVALID_DOC", "'queries' must be an object", None);
        return names;
    };
    if qmap.len() > limits.max_queries {
        col.err(
            format!("{path}.queries"),
            "E_SIZE_LIMIT",
            format!("query count {} exceeds cap {}", qmap.len(), limits.max_queries),
            None,
        );
    }
    for (qname, qval) in qmap {
        let qp = format!("{path}.queries.{qname}");
        if !is_valid_ident(qname) {
            col.err(&qp, "invalid_identifier", format!("invalid query key '{qname}'"), None);
        } else {
            names.insert(qname.clone());
        }
        let Some(qm) = qval.as_object() else {
            col.err(&qp, "E_INVALID_DOC", "query definition must be an object", None);
            continue;
        };
        match qm.get("kind").and_then(Value::as_str) {
            Some("nodes") => {
                check_exact_keys(
                    qm,
                    &["kind", "owner", "tags", "anyTags", "excludeTags", "orderBy", "limit", "storeId"],
                    &["kind"],
                    &qp,
                    col,
                );
                if qm.get("owner").is_some_and(|v| !v.is_null() && !v.is_string()) {
                    col.err(format!("{qp}.owner"), "E_INVALID_DOC", "'owner' must be a string", None);
                }
                let tags = validate_tag_list(qm, "tags", &qp, col);
                let any_tags = validate_tag_list(qm, "anyTags", &qp, col);
                let _ = validate_tag_list(qm, "excludeTags", &qp, col);
                if tags.is_empty() && any_tags.is_empty() {
                    let empty_or_none = |k: &str| qm.get(k).is_none_or(|v| v.as_array().is_some_and(Vec::is_empty));
                    if empty_or_none("tags") && empty_or_none("anyTags") {
                        meta.query_scopes.insert("*".into());
                    }
                } else {
                    meta.query_scopes.extend(tags);
                    meta.query_scopes.extend(any_tags);
                }
                if let Some(ob) = qm.get("orderBy").filter(|v| !v.is_null()) {
                    let op = format!("{qp}.orderBy");
                    match ob.as_object() {
                        Some(om) => {
                            check_exact_keys(om, &["field", "dir"], &["field", "dir"], &op, col);
                            if !om.get("field").and_then(Value::as_str).is_some_and(is_valid_node_order_field) {
                                col.err(
                                    format!("{op}.field"),
                                    "E_INVALID_DOC",
                                    "nodes orderBy.field must be 'updated_at', 'id', or 'body.<path>'",
                                    None,
                                );
                            }
                            if !matches!(om.get("dir").and_then(Value::as_str), Some("asc" | "desc")) {
                                col.err(format!("{op}.dir"), "E_INVALID_DOC", "orderBy.dir must be 'asc' or 'desc'", None);
                            }
                        }
                        None => col.err(&op, "E_INVALID_DOC", "nodes orderBy must be {field, dir}", None),
                    }
                }
                check_bounded_limit(qm.get("limit"), &format!("{qp}.limit"), MAX_QUERY_LIMIT, col);
            }
            Some("table") => {
                check_exact_keys(
                    qm,
                    &["kind", "table", "filters", "orderBy", "limit", "storeId"],
                    &["kind", "table"],
                    &qp,
                    col,
                );
                match qm.get("table").and_then(Value::as_str) {
                    Some(t) if is_valid_ident(t) => {
                        meta.query_scopes.insert(t.to_string());
                    }
                    _ => col.err(format!("{qp}.table"), "E_INVALID_DOC", "invalid query table", None),
                }
                if let Some(fv) = qm.get("filters") {
                    validate_table_filters(fv, &qp, col);
                }
                if let Some(ob) = qm.get("orderBy") {
                    let op = format!("{qp}.orderBy");
                    match ob.as_array() {
                        Some(arr) => {
                            for (oi, item) in arr.iter().enumerate() {
                                let ip = format!("{op}[{oi}]");
                                let Some(om) = item.as_object() else {
                                    col.err(&ip, "E_INVALID_DOC", "table orderBy entry must be {col, dir}", None);
                                    continue;
                                };
                                check_exact_keys(om, &["col", "dir"], &["col", "dir"], &ip, col);
                                if !om.get("col").and_then(Value::as_str).is_some_and(|s| !s.is_empty() && !is_proto_segment(s)) {
                                    col.err(format!("{ip}.col"), "E_INVALID_DOC", "orderBy.col must be a non-empty string", None);
                                }
                                if !matches!(om.get("dir").and_then(Value::as_str), Some("asc" | "desc")) {
                                    col.err(format!("{ip}.dir"), "E_INVALID_DOC", "orderBy.dir must be 'asc' or 'desc'", None);
                                }
                            }
                        }
                        None => col.err(&op, "E_INVALID_DOC", "table orderBy must be an array of {col, dir}", None),
                    }
                }
                check_bounded_limit(qm.get("limit"), &format!("{qp}.limit"), MAX_QUERY_LIMIT, col);
            }
            other => col.err(
                format!("{qp}.kind"),
                "E_INVALID_DOC",
                format!("query kind '{}' must be 'nodes' or 'table'", other.unwrap_or("")),
                Some("Use {\"kind\": \"nodes\", \"tags\": [...], \"limit\": 100} or {\"kind\": \"table\", \"table\": \"...\", \"limit\": 100}."),
            ),
        }
        if let Some(sid) = qm.get("storeId").filter(|v| !v.is_null()) {
            match sid.as_str() {
                Some(s) if is_valid_ident(s) => {
                    meta.store_ids.insert(s.to_string());
                }
                _ => col.err(format!("{qp}.storeId"), "invalid_identifier", "invalid query storeId", None),
            }
        } else {
            meta.store_ids.insert("primary".into());
        }
    }
    names
}

fn validate_doc_form_and_params(
    obj: &Map<String, Value>,
    path: &str,
    col: &mut Collector,
) -> BTreeSet<String> {
    if let Some(fval) = obj.get("form") {
        match fval.as_object() {
            Some(fmap) => {
                for (k, v) in fmap {
                    let fp = format!("{path}.form.{k}");
                    if !ok_dotted_path(k, MAX_KEY_SEGMENTS, false) {
                        col.err(&fp, "E_INVALID_BINDING", format!("invalid form key '{k}'"), None);
                    }
                    let Some(fm) = v.as_object() else {
                        col.err(
                            &fp,
                            "E_INVALID_DOC",
                            "UiDocument form field must be an object {\"default\": <value>, \"schema\"?: {...}}",
                            Some("Wrap bare values as {\"default\": <value>}."),
                        );
                        continue;
                    };
                    check_exact_keys(fm, &["default", "schema"], &["default"], &fp, col);
                    if fm.get("schema").is_some_and(|s| !s.is_null() && !s.is_object()) {
                        col.err(format!("{fp}.schema"), "E_INVALID_DOC", "form 'schema' must be an object", None);
                    }
                }
            }
            None => col.err(format!("{path}.form"), "E_INVALID_DOC", "'form' must be an object", None),
        }
    }
    let mut params = BTreeSet::new();
    if let Some(pval) = obj.get("params") {
        match pval.as_object() {
            Some(pmap) => {
                for (k, v) in pmap {
                    let pp = format!("{path}.params.{k}");
                    if !ok_dotted_path(k, MAX_KEY_SEGMENTS, false) {
                        col.err(&pp, "E_INVALID_BINDING", format!("invalid param key '{k}'"), None);
                    } else {
                        params.insert(k.clone());
                    }
                    let Some(pm) = v.as_object() else {
                        col.err(
                            &pp,
                            "E_INVALID_DOC",
                            "UiDocument param must be a UiParamField object {\"default\": \"<string>\", \"url\"?: bool}",
                            Some("Replace bare scalar with {\"default\": \"...\", \"url\": true} (keep 'type'/'enum' in ViewClass.params_schema)."),
                        );
                        continue;
                    };
                    check_exact_keys(pm, &["default", "url"], &["default"], &pp, col);
                    if pm.get("default").is_some_and(|d| !d.is_string()) {
                        col.err(
                            format!("{pp}.default"),
                            "E_INVALID_DOC",
                            "UiParamField 'default' must be a string",
                            Some("Encode UiDocument param defaults as strings (e.g. \"all\" or \"\")."),
                        );
                    }
                    if pm.get("url").is_some_and(|u| !u.is_null() && !u.is_boolean()) {
                        col.err(format!("{pp}.url"), "E_INVALID_DOC", "UiParamField 'url' must be a boolean", None);
                    }
                }
            }
            None => col.err(format!("{path}.params"), "E_INVALID_DOC", "'params' must be an object", None),
        }
    }
    params
}

fn validate_confirm_intent(cfm: &Map<String, Value>, cpath: &str, col: &mut Collector) {
    check_exact_keys(
        cfm,
        &["title", "summary", "target", "actionLabel", "tone"],
        &["title", "summary"],
        cpath,
        col,
    );
    require_non_empty_str(cfm, "title", cpath, "empty_field", col);
    require_non_empty_str(cfm, "summary", cpath, "empty_field", col);
    for opt in ["target", "actionLabel", "tone"] {
        if cfm.get(opt).is_some_and(|v| !v.is_null() && !v.is_string()) {
            col.err(format!("{cpath}.{opt}"), "E_INVALID_DOC", format!("confirm '{opt}' must be a string"), None);
        }
    }
}

fn validate_doc_commands(
    cmds_val: &Value,
    path: &str,
    bind_ctx: DocBindCtx<'_>,
    meta: &mut SpecValidationMeta,
    col: &mut Collector,
) {
    let Some(arr) = cmds_val.as_array() else {
        col.err(format!("{path}.commands"), "E_INVALID_DOC", "'commands' must be an array", None);
        return;
    };
    let mut seen_cmds = BTreeSet::new();
    let args_ctx = DocBindCtx { in_each: false, allow_nested: true, ..bind_ctx };
    for (ci, cval) in arr.iter().enumerate() {
        let cp = format!("{path}.commands[{ci}]");
        let Some(cm) = cval.as_object() else {
            col.err(&cp, "E_INVALID_DOC", "command must be an object", None);
            continue;
        };
        check_exact_keys(
            cm,
            &["id", "title", "description", "door", "capabilities", "argsSchema", "op", "confirm"],
            &["id", "title", "description", "door", "capabilities", "op"],
            &cp,
            col,
        );
        let cid = cm.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_valid_command_id(cid) {
            col.err(format!("{cp}.id"), "E_INVALID_DOC", format!("invalid command id '{cid}'"), None);
        } else if !seen_cmds.insert(cid.to_string()) {
            col.err(format!("{cp}.id"), "E_DUPLICATE_ID", format!("duplicate command id '{cid}'"), None);
        }
        require_non_empty_str(cm, "title", &cp, "empty_field", col);
        match cm.get("description").and_then(Value::as_str) {
            Some(desc) if !desc.trim().is_empty() => {
                if desc.encode_utf16().count() > 200
                    || desc.chars().any(|c| (c as u32) <= 0x1f || (c as u32) == 0x7f)
                {
                    col.err(
                        format!("{cp}.description"),
                        "E_INVALID_DOC",
                        "description exceeds 200 UTF-16 units or has control chars",
                        None,
                    );
                }
            }
            _ => col.err(format!("{cp}.description"), "empty_field", "command description is required", None),
        }
        if cm.get("argsSchema").is_some_and(|s| !s.is_object()) {
            col.err(format!("{cp}.argsSchema"), "E_INVALID_DOC", "command argsSchema must be an object", None);
        }
        let door = cm.get("door").and_then(Value::as_str).unwrap_or("");
        if !matches!(door, "read" | "two-way" | "one-way") {
            col.err(
                format!("{cp}.door"),
                "E_INVALID_DOC",
                format!("UiDocument command door '{door}' must be kebab-case: 'read', 'two-way', or 'one-way'"),
                None,
            );
        } else if door != "read" {
            meta.has_write_actions = true;
            if meta.tainted {
                col.err(
                    format!("{cp}.door"),
                    ERR_TAINT_BLOCKED,
                    format!("command '{cid}' with door '{door}' is blocked on tainted / Ring 3b UiDocument"),
                    None,
                );
            }
        }
        let mut ccaps: Vec<&str> = Vec::new();
        match cm.get("capabilities").and_then(Value::as_array) {
            Some(raw_caps) if raw_caps.iter().all(Value::is_string) => {
                for cap in raw_caps.iter().filter_map(Value::as_str) {
                    ccaps.push(cap);
                    if !is_valid_ui_capability(cap)
                        || DISALLOWED_CMD_CAPS.contains(&cap)
                        || cap.ends_with(":*")
                        || (door == "read"
                            && !is_taint_safe_ui_capability(cap)
                            && !cap.starts_with("plugin.action:"))
                    {
                        col.err(format!("{cp}.capabilities"), ERR_CAPABILITY_DENIED, format!("disallowed capability '{cap}' on '{cid}'"), None);
                    } else if meta.tainted && !is_taint_safe_ui_capability(cap) {
                        col.err(format!("{cp}.capabilities"), ERR_TAINT_BLOCKED, format!("capability '{cap}' blocked on tainted command '{cid}'"), None);
                    }
                }
            }
            _ => col.err(format!("{cp}.capabilities"), "E_INVALID_DOC", "command capabilities must be a string array", None),
        }
        match cm.get("op").and_then(Value::as_object) {
            Some(op) if !op.is_empty() => {
                if let Some(call_val) = op.get("call") {
                    let call_path = format!("{cp}.op.call");
                    let call_obj = call_val.as_object();
                    let method = call_obj
                        .and_then(|c| c.get("method"))
                        .and_then(Value::as_str)
                        .filter(|m| !m.trim().is_empty());
                    if op.len() != 1 || call_obj.is_none() || method.is_none() {
                        col.err(&call_path, "E_INVALID_DOC", "op.call must be sole key with non-empty 'method'", None);
                    } else if let (Some(co), Some(method)) = (call_obj, method) {
                        check_exact_keys(co, &["method", "args"], &["method"], &call_path, col);
                        if !is_valid_call_method(method) {
                            col.err(
                                format!("{call_path}.method"),
                                "E_INVALID_DOC",
                                format!("invalid op.call method '{method}'"),
                                Some("Use dotted alpha-leading segments like 'plugin.kind.action' (<= 128 chars)."),
                            );
                        }
                        if let Some(args) = co.get("args") {
                            let ap = format!("{call_path}.args");
                            match args.as_object() {
                                Some(_) if !is_binding_expr(args) => {
                                    if let Err((msg, hint)) = check_literal(args, 0, args_ctx) {
                                        col.err(&ap, "E_INVALID_BINDING", format!("invalid call.args: {msg}"), Some(&hint));
                                    }
                                }
                                _ => col.err(&ap, "E_INVALID_DOC", "op.call.args must be a plain object", None),
                            }
                        }
                        let want = format!("plugin.action:{method}");
                        if meta.tainted {
                            col.err(&call_path, ERR_TAINT_BLOCKED, format!("op.call is blocked on tainted command '{cid}'"), None);
                        }
                        if !is_valid_ui_capability(&want) || want.ends_with(":*") || !ccaps.contains(&want.as_str()) {
                            col.err(format!("{cp}.capabilities"), ERR_CAPABILITY_DENIED, format!("command '{cid}' missing '{want}'"), None);
                        }
                    }
                }
            }
            _ => col.err(format!("{cp}.op"), "E_INVALID_DOC", "command op must be a non-empty object", None),
        }
        let cpath = format!("{cp}.confirm");
        if door == "one-way" {
            meta.has_one_way_actions = true;
            match cm.get("confirm").and_then(Value::as_object) {
                Some(cfm) => validate_confirm_intent(cfm, &cpath, col),
                None => col.err(
                    cpath,
                    "missing_confirm",
                    format!("one-way command '{cid}' must declare confirm intent ({{ title, summary }})"),
                    None,
                ),
            }
        } else if let Some(cfm) = cm.get("confirm").filter(|v| !v.is_null()) {
            match cfm.as_object() {
                Some(cm_obj) => validate_confirm_intent(cm_obj, &cpath, col),
                None => col.err(cpath, "E_INVALID_DOC", "command confirm must be an object", None),
            }
        }
    }
}

fn has_non_empty_doc_prop(props: Option<&Map<String, Value>>, key: &str) -> bool {
    props
        .and_then(|m| m.get(key))
        .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()))
}

/// Validates an `imp.doc@1` declarative `UiDocument` against `MountMode`, sandbox, taint, and UX rules.
pub fn validate_ui_document(
    doc: &Value,
    path: &str,
    mode: MountMode,
    tainted_override: bool,
    sandboxed: bool,
    col: &mut Collector,
) -> SpecValidationMeta {
    let mut meta = SpecValidationMeta {
        tainted: tainted_override,
        ..Default::default()
    };
    let Some(obj) = doc.as_object() else {
        col.err(path, "E_INVALID_DOC", "UiDocument must be a JSON object", None);
        return meta;
    };
    let limits = mount_mode_limits(mode);
    let byte_len = canonical_json_bytes(doc).len();
    if byte_len > limits.max_bytes {
        col.err(
            path,
            "E_SIZE_LIMIT",
            format!("UiDocument {byte_len} B exceeds '{}' mode cap {} B", mode.as_str(), limits.max_bytes),
            None,
        );
    }
    scan_tree(doc, path, 0, 48, false, false, col);
    check_exact_keys(
        obj,
        &["schemaVersion", "id", "title", "capabilities", "queries", "form", "params", "commands", "root", "nodes"],
        &["schemaVersion", "id", "root"],
        path,
        col,
    );
    if obj.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        col.err(format!("{path}.schemaVersion"), "E_INVALID_DOC", "schemaVersion must be 1", None);
    }
    if !obj.get("id").and_then(Value::as_str).is_some_and(is_valid_doc_id) {
        col.err(format!("{path}.id"), "E_INVALID_DOC", "invalid UiDocument id", None);
    }
    if obj.get("title").is_some_and(|v| !v.is_null() && !v.is_string()) {
        col.err(format!("{path}.title"), "E_INVALID_DOC", "'title' must be a string", None);
    }
    let mut parsed_caps: Option<ViewCapabilityManifest> = None;
    if let Some(caps_val) = obj.get("capabilities").filter(|v| !v.is_null()) {
        match serde_json::from_value::<ViewCapabilityManifest>(caps_val.clone()) {
            Ok(mf) => {
                meta.tainted = validate_capability_manifest(&mf, &format!("{path}.capabilities"), meta.tainted, sandboxed, col);
                parsed_caps = Some(mf);
            }
            Err(e) => col.err(format!("{path}.capabilities"), "invalid_type", format!("invalid capabilities: {e}"), None),
        }
    }
    let queries = match obj.get("queries") {
        Some(qv) => validate_doc_queries(qv, path, &limits, &mut meta, col),
        None => BTreeSet::new(),
    };
    if let Some(ref mf) = parsed_caps {
        validate_query_read_scopes(mf, &meta.query_scopes, &format!("{path}.capabilities"), false, col);
    }
    let params = validate_doc_form_and_params(obj, path, col);
    let bind_ctx = DocBindCtx {
        queries: &queries,
        params: &params,
        in_each: false,
        allow_nested: false,
    };
    if let Some(cmds_val) = obj.get("commands") {
        validate_doc_commands(cmds_val, path, bind_ctx, &mut meta, col);
    }

    let mut graph = DocGraphCtx {
        nctx: DocNodeCtx { mode, limits: &limits, bind: bind_ctx },
        nodes: BTreeMap::new(),
        tmpl_depths: BTreeMap::new(),
        visiting: BTreeSet::new(),
        memo: BTreeMap::new(),
    };
    if let Some(nodes_val) = obj.get("nodes") {
        match nodes_val.as_array() {
            Some(arr) => {
                for (ni, nval) in arr.iter().enumerate() {
                    register_doc_node(nval, &format!("{path}.nodes[{ni}]"), 1, &mut graph, col);
                }
            }
            None => col.err(format!("{path}.nodes"), "E_INVALID_DOC", "'nodes' must be an array", None),
        }
    }
    let root_id = match obj.get("root") {
        Some(Value::String(rid)) => Some(rid.clone()),
        Some(root @ Value::Object(rm)) => {
            register_doc_node(root, &format!("{path}.root"), 1, &mut graph, col);
            rm.get("id").and_then(Value::as_str).map(str::to_string)
        }
        Some(_) => {
            col.err(format!("{path}.root"), "E_INVALID_DOC", "root must be a node object or root node id string", None);
            None
        }
        None => None,
    };
    if let Some(ref rid) = root_id {
        if !graph.nodes.contains_key(rid) {
            col.err(format!("{path}.root"), "E_DANGLING_CHILD", format!("missing root node '{rid}'"), None);
        } else {
            walk_doc_dag(rid, 1, path, &mut graph, col);
        }
    }
    let all_ids: Vec<String> = graph.nodes.keys().cloned().collect();
    for nid in all_ids {
        if !graph.memo.contains_key(&nid) {
            walk_doc_dag(&nid, 1, path, &mut graph, col);
        }
    }
    meta
}

struct DocGraphCtx<'a> {
    nctx: DocNodeCtx<'a>,
    nodes: BTreeMap<String, &'a Map<String, Value>>,
    tmpl_depths: BTreeMap<String, usize>,
    visiting: BTreeSet<String>,
    memo: BTreeMap<String, usize>,
}

fn validate_doc_node_props<'a>(
    node: &'a Map<String, Value>,
    tag: &str,
    npath: &str,
    bind_ctx: DocBindCtx<'_>,
    col: &mut Collector,
) -> Option<&'a Map<String, Value>> {
    let props = match node.get("props") {
        None => None,
        Some(Value::Object(pm)) => {
            for (pk, pv) in pm {
                let pp = format!("{npath}.props.{pk}");
                if !is_valid_doc_prop_key(pk) {
                    col.err(&pp, "E_INVALID_DOC", format!("disallowed prop key '{pk}'"), None);
                } else if is_camel_aria_prop(pk) {
                    let hint = kebab_aria_hint(pk);
                    col.err(&pp, "E_INVALID_DOC", format!("camelCase ARIA prop '{pk}' is ignored as an HTML attribute"), Some(&hint));
                } else if let Err((msg, hint)) = check_binding_or_lit(pv, 0, bind_ctx) {
                    col.err(&pp, "E_INVALID_BINDING", format!("invalid binding on '{pk}': {msg}"), Some(&hint));
                } else if !is_binding_expr(pv)
                    && is_url_prop_key(pk)
                    && !pv.is_null()
                    && !pv.as_str().is_some_and(is_safe_url)
                {
                    col.err(&pp, "E_UNSAFE_URL", format!("unsafe URL on '{pk}'"), None);
                }
            }
            Some(pm)
        }
        Some(_) => {
            col.err(format!("{npath}.props"), "E_INVALID_DOC", "props must be an object", None);
            None
        }
    };
    match tag {
        "imp-kpi" => {
            if !has_non_empty_doc_prop(props, "label") {
                col.err(format!("{npath}.props.label"), "empty_field", "<imp-kpi> requires non-empty label", None);
            }
            if !has_non_empty_doc_prop(props, "unit") {
                col.err(format!("{npath}.props.unit"), "missing_unit", "<imp-kpi> requires explicit unit", None);
            }
        }
        "imp-plot" if !has_non_empty_doc_prop(props, "title") => {
            col.err(format!("{npath}.props.title"), "empty_field", "<imp-plot> requires non-empty title", None);
        }
        "imp-table"
            if !has_non_empty_doc_prop(props, "empty-label")
                && !has_non_empty_doc_prop(props, "emptyLabel") =>
        {
            col.err(format!("{npath}.props.emptyLabel"), "missing_empty_label", "<imp-table> requires empty-label/emptyLabel", None);
        }
        "imp-state-card" if props.is_some_and(|p| p.contains_key("heading")) => {
            col.err(
                format!("{npath}.props.heading"),
                "E_INVALID_DOC",
                "<imp-state-card> does not support prop 'heading'",
                Some("Rename 'heading' to 'title'."),
            );
        }
        "imp-markdown" if props.is_some_and(|p| p.contains_key("content")) => {
            col.err(
                format!("{npath}.props.content"),
                "E_INVALID_DOC",
                "<imp-markdown> in imp.doc@1 does not support prop 'content'",
                Some("Rename 'content' to 'markdown' (avoid 'src', which is URL-checked)."),
            );
        }
        _ => {}
    }
    props
}

fn validate_doc_node_bindings(
    node: &Map<String, Value>,
    tag: &str,
    npath: &str,
    bind_ctx: DocBindCtx<'_>,
    col: &mut Collector,
) {
    if let Some(when) = node.get("when").filter(|v| !v.is_null()) {
        validate_required_binding(when, &format!("{npath}.when"), "'when'", bind_ctx, col);
    }
    if node.get("skeleton").is_some_and(|v| !v.is_null() && !v.is_boolean()) {
        col.err(format!("{npath}.skeleton"), "E_INVALID_DOC", "'skeleton' must be a boolean", None);
    }
    if let Some(bind) = node.get("bind").filter(|v| !v.is_null()) {
        let bp = format!("{npath}.bind");
        match bind.as_object() {
            Some(b) => {
                check_exact_keys(b, &["scope", "key", "default", "debounceMs"], &["scope", "key"], &bp, col);
                let ok_scope = matches!(b.get("scope").and_then(Value::as_str), Some("form" | "param" | "local"));
                let ok_key = b.get("key").and_then(Value::as_str).is_some_and(|k| ok_dotted_path(k, MAX_KEY_SEGMENTS, false));
                if !ok_scope || !ok_key {
                    col.err(&bp, "E_INVALID_BINDING", "bind requires scope in form|param|local and valid dotted key", None);
                }
                if let Some(dm) = b.get("debounceMs").filter(|v| !v.is_null()) {
                    if dm.as_u64().is_none() {
                        col.err(format!("{bp}.debounceMs"), "E_INVALID_BINDING", "bind.debounceMs must be a non-negative integer", None);
                    }
                }
            }
            None => col.err(&bp, "E_INVALID_BINDING", "bind requires scope in form|param|local and non-empty key", None),
        }
    }
    if let Some(on_val) = node.get("on").filter(|v| !v.is_null()) {
        let op = format!("{npath}.on");
        match on_val.as_object() {
            Some(om) => {
                let args_ctx = DocBindCtx { allow_nested: true, ..bind_ctx };
                for (ev, act) in om {
                    let ep = format!("{op}.{ev}");
                    if !ev.starts_with("imp-") || ev.len() <= 4 {
                        col.err(&ep, "E_INVALID_BINDING", format!("event '{ev}' must start with 'imp-'"), Some("Use component events such as 'imp-action' or 'imp-change'."));
                    } else if tag == "imp-button" && ev == "imp-click" {
                        col.err(&ep, "E_INVALID_BINDING", "<imp-button> emits 'imp-action', not 'imp-click'", Some("Rename 'on.imp-click' to 'on.imp-action'."));
                    }
                    let Some(am) = act.as_object() else {
                        col.err(&ep, "E_INVALID_BINDING", "action binding must be an object {\"command\": \"...\", \"args\"?: {...}}", None);
                        continue;
                    };
                    check_exact_keys(am, &["command", "args"], &["command"], &ep, col);
                    if !am.get("command").and_then(Value::as_str).is_some_and(|c| !c.is_empty() && !is_proto_segment(c)) {
                        col.err(format!("{ep}.command"), "E_INVALID_BINDING", "action 'command' must be a non-empty string", None);
                    }
                    if let Some(args) = am.get("args") {
                        let ap = format!("{ep}.args");
                        if args.is_object() && !is_binding_expr(args) {
                            if let Err((msg, hint)) = check_literal(args, 0, args_ctx) {
                                col.err(&ap, "E_INVALID_BINDING", format!("invalid action args: {msg}"), Some(&hint));
                            }
                        } else {
                            col.err(&ap, "E_INVALID_BINDING", "action 'args' must be a plain object", None);
                        }
                    }
                }
            }
            None => col.err(&op, "E_INVALID_BINDING", "on must be an object", None),
        }
    }
}

fn validate_doc_node_common(
    node: &Map<String, Value>,
    npath: &str,
    tmpl_depth: usize,
    ctx: DocNodeCtx<'_>,
    col: &mut Collector,
) -> usize {
    check_exact_keys(
        node,
        &["id", "tag", "slot", "props", "bind", "on", "when", "skeleton", "each", "children", "childIds"],
        &["id", "tag"],
        npath,
        col,
    );
    if !node.get("id").and_then(Value::as_str).is_some_and(is_valid_doc_node_id) {
        let raw = node.get("id").and_then(Value::as_str).unwrap_or("");
        col.err(format!("{npath}.id"), "E_INVALID_DOC", format!("invalid node id '{raw}'"), None);
    }
    let has_children = node.get("children").is_some_and(|v| !v.is_null());
    let has_child_ids = node.get("childIds").is_some_and(|v| !v.is_null());
    if has_children && has_child_ids {
        col.err(npath, "E_INVALID_DOC", "node cannot specify both 'children' and 'childIds'", None);
    }
    if node.get("children").is_some_and(|v| !v.is_null() && !v.is_array()) {
        col.err(format!("{npath}.children"), "E_INVALID_DOC", "children must be an array", None);
    }
    if let Some(cids) = node.get("childIds").filter(|v| !v.is_null()) {
        if !cids.as_array().is_some_and(|a| a.iter().all(|v| v.as_str().is_some_and(is_valid_doc_node_id))) {
            col.err(format!("{npath}.childIds"), "E_INVALID_DOC", "childIds must be an array of valid node id strings", None);
        }
    }
    if let Some(slot) = node.get("slot").filter(|v| !v.is_null()) {
        if slot.as_str().is_none_or(is_proto_segment) {
            col.err(format!("{npath}.slot"), "E_INVALID_DOC", "slot must be a non-prototype string", None);
        }
    }
    let tag = node.get("tag").and_then(Value::as_str).unwrap_or("");
    if ctx.limits.denied_tags.contains(&tag) || !KNOWN_IMP_TAGS.contains(&tag) {
        col.err(
            format!("{npath}.tag"),
            "E_DISALLOWED_TAG",
            format!("tag '{tag}' is disallowed or unknown in '{}' mode", ctx.mode.as_str()),
            None,
        );
    }
    let _ = validate_doc_node_props(node, tag, npath, ctx.bind, col);
    validate_doc_node_bindings(node, tag, npath, ctx.bind, col);

    if let Some(each) = node.get("each").filter(|v| !v.is_null()) {
        let ep = format!("{npath}.each");
        let Some(em) = each.as_object() else {
            col.err(&ep, "E_INVALID_BINDING", "each requires source and template node", None);
            return 0;
        };
        check_exact_keys(em, &["source", "key", "template"], &["source", "template"], &ep, col);
        if em.contains_key("as") {
            if let Some(d) = col.errors.iter_mut().rev().find(|d| d.path == format!("{ep}.as")) {
                d.hint = Some("Remove 'each.as'; each.template always binds the current element under 'item.*' (e.g. {\"$ref\": \"item.id\"}).".into());
            }
        }
        if let Some(src) = em.get("source") {
            validate_required_binding(src, &format!("{ep}.source"), "'each.source'", ctx.bind, col);
        }
        if let Some(kv) = em.get("key").filter(|v| !v.is_null()) {
            if !kv.as_str().is_some_and(|k| ok_dotted_path(k, MAX_BINDING_SEGMENTS, false)) {
                col.err(
                    format!("{ep}.key"),
                    "E_INVALID_BINDING",
                    "each.key must be a plain dotted field-path string (not a binding object)",
                    Some("Use e.g. \"key\": \"id\" or \"key\": \"body.id\"."),
                );
            }
        }
        match em.get("template").and_then(Value::as_object) {
            Some(tmpl) => {
                let tctx = DocNodeCtx {
                    bind: DocBindCtx { in_each: true, ..ctx.bind },
                    ..ctx
                };
                return measure_doc_template(tmpl, &format!("{ep}.template"), tmpl_depth + 1, tctx, col)
                    .saturating_sub(tmpl_depth);
            }
            None if em.contains_key("template") => {
                col.err(format!("{ep}.template"), "E_INVALID_BINDING", "each.template must be a UiNode object", None);
            }
            None => {}
        }
    }
    0
}

fn measure_doc_template(
    tmpl: &Map<String, Value>,
    tpath: &str,
    depth: usize,
    ctx: DocNodeCtx<'_>,
    col: &mut Collector,
) -> usize {
    if depth > ctx.limits.max_depth {
        col.err(tpath, "E_MAX_DEPTH", format!("template exceeds '{}' max depth {}", ctx.mode.as_str(), ctx.limits.max_depth), None);
        return depth;
    }
    let sub_extra = validate_doc_node_common(tmpl, tpath, depth, ctx, col);
    let mut best = depth + sub_extra;
    if let Some(children) = tmpl.get("children").and_then(Value::as_array) {
        for (ci, ch) in children.iter().enumerate() {
            if let Some(cm) = ch.as_object() {
                best = best.max(measure_doc_template(cm, &format!("{tpath}.children[{ci}]"), depth + 1, ctx, col));
            } else {
                col.err(format!("{tpath}.children[{ci}]"), "E_INVALID_DOC", "node must be an object", None);
            }
        }
    }
    best
}

fn register_doc_node<'a>(
    node_val: &'a Value,
    npath: &str,
    inline_depth: usize,
    graph: &mut DocGraphCtx<'a>,
    col: &mut Collector,
) {
    if inline_depth > 64 {
        col.err(npath, "E_MAX_DEPTH", format!("node depth exceeds '{}' max depth {}", graph.nctx.mode.as_str(), graph.nctx.limits.max_depth), None);
        return;
    }
    let Some(node) = node_val.as_object() else {
        col.err(npath, "E_INVALID_DOC", "node must be an object", None);
        return;
    };
    let extra = validate_doc_node_common(node, npath, 0, graph.nctx, col);
    let nid_opt = node.get("id").and_then(Value::as_str);
    if let Some(nid) = nid_opt {
        if graph.nodes.contains_key(nid) {
            col.err(format!("{npath}.id"), "E_DUPLICATE_ID", format!("duplicate node id '{nid}'"), None);
            return;
        }
        if graph.nodes.len() + 1 > graph.nctx.limits.max_nodes {
            col.err(npath, "E_MAX_NODES", format!("node count exceeds '{}' cap {}", graph.nctx.mode.as_str(), graph.nctx.limits.max_nodes), None);
            return;
        }
        graph.nodes.insert(nid.to_string(), node);
        graph.tmpl_depths.insert(nid.to_string(), extra);
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        let kpi_children = children.iter().filter(|ch| ch.get("tag").and_then(Value::as_str) == Some("imp-kpi")).count();
        if kpi_children > MAX_KPIS_PER_STRIP {
            col.err(
                format!("{npath}.children"),
                "kpi_strip_overflow",
                format!("container '{}' has {kpi_children} <imp-kpi> children; maximum is {MAX_KPIS_PER_STRIP}", nid_opt.unwrap_or("")),
                None,
            );
        }
        for (ci, ch) in children.iter().enumerate() {
            register_doc_node(ch, &format!("{npath}.children[{ci}]"), inline_depth + 1, graph, col);
        }
    }
}

fn walk_doc_dag(
    nid: &str,
    depth: usize,
    path: &str,
    graph: &mut DocGraphCtx<'_>,
    col: &mut Collector,
) {
    if graph.visiting.contains(nid) {
        col.err(format!("{path}.root"), "E_CYCLE", format!("cycle detected at node '{nid}'"), None);
        return;
    }
    let extra = graph.tmpl_depths.get(nid).copied().unwrap_or(0);
    if depth + extra > graph.nctx.limits.max_depth {
        col.err(format!("{path}.root"), "E_MAX_DEPTH", format!("node '{nid}' exceeds '{}' max depth {}", graph.nctx.mode.as_str(), graph.nctx.limits.max_depth), None);
        return;
    }
    if graph.memo.get(nid).copied().unwrap_or(0) >= depth {
        return;
    }
    graph.memo.insert(nid.to_string(), depth);
    let Some(node) = graph.nodes.get(nid).copied() else {
        return;
    };
    let cids: Vec<String> = if let Some(arr) = node.get("childIds").and_then(Value::as_array) {
        let ids: Vec<String> = arr.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
        let kpi_c = ids
            .iter()
            .filter(|cid| graph.nodes.get(cid.as_str()).and_then(|n| n.get("tag")).and_then(Value::as_str) == Some("imp-kpi"))
            .count();
        if kpi_c > MAX_KPIS_PER_STRIP {
            col.err(path, "kpi_strip_overflow", format!("container '{nid}' has {kpi_c} <imp-kpi> children; maximum is {MAX_KPIS_PER_STRIP}"), None);
        }
        ids
    } else if let Some(arr) = node.get("children").and_then(Value::as_array) {
        arr.iter().filter_map(|ch| ch.get("id").and_then(Value::as_str).map(str::to_string)).collect()
    } else {
        Vec::new()
    };
    graph.visiting.insert(nid.to_string());
    for cid in &cids {
        if !graph.nodes.contains_key(cid) {
            col.err(path, "E_DANGLING_CHILD", format!("node '{nid}' references missing child '{cid}'"), None);
        } else {
            walk_doc_dag(cid, depth + 1, path, graph, col);
        }
    }
    graph.visiting.remove(nid);
}

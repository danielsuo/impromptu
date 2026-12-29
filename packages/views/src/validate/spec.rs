//! Paradigm-specific payload validators (`imp.view@1` `ViewSpec` + 15-atom UX gates,
//! `imp.doc@1` `UiDocument`, `imp.markdown@1`, and `imp.frame@1`).

use super::*;

/// Competing lifecycle body keys forbidden at any nesting depth inside a `view_overlay`
/// or inline `ViewSpec.presents` entry (`specs/canonical-view-state.md` §2.2).
pub const FORBIDDEN_OVERLAY_KEYS: &[&str] = &[
    "status",
    "decision",
    "decision_status",
    "decision_packet",
    "triage_state",
    "execution_phase",
    "phase",
    "waiting",
    "waiting_on",
    "attention",
    "verdict",
    "approval_decision",
    "blocked_kind",
    "snoozed",
    "snoozed_until",
    "snoozed_until_ms",
    "deferred_until_ms",
    "dismissed",
    "dismissed_at",
    "dismissed_at_ms",
    "dismissed_rev",
    "resolved_at_ms",
];

/// Exact Store tags forbidden on `view_overlay` nodes and `overlay_source` queries (§2.2).
pub const FORBIDDEN_OVERLAY_TAGS: &[&str] = &[
    "inbox",
    "decision:v1",
    "task",
    "flywheel_binding",
    "message",
    "post",
];

/// Colon-delimited Store tag namespaces forbidden on `view_overlay` nodes and `overlay_source`
/// queries (`specs/canonical-view-state.md`). Stored without trailing `:` so this `core`-only
/// validator does not embed sibling-owned raw tag-prefix literals.
pub const FORBIDDEN_OVERLAY_TAG_NAMESPACES: &[&str] = &[
    "waiting",
    "attention",
    "triage",
    "phase",
    "inbox_kind",
];

/// Dot-delimited Store tag prefixes forbidden on `view_overlay` nodes and `overlay_source` queries.
pub const FORBIDDEN_OVERLAY_TAG_PREFIXES: &[&str] = &["cos."];

/// Declared entity-bound protocol action verbs (`specs/canonical-view-state.md` §2.5).
pub const DECLARED_PROTOCOL_VERBS: &[&str] = &[
    "decision.resolve",
    "decision.clarify",
    "decision.snooze",
    "decision.cancel",
    "wait.clear",
    "task.transition",
    "task.review",
    "task.snooze",
    "flywheel.triage",
    "flywheel.control",
    "cos.control",
    "cos.commitment.update",
];

const OVERLAY_TITLE_MAX_CHARS: usize = 160;
const OVERLAY_SUMMARY_MAX_CHARS: usize = 1_000;
const OVERLAY_BULLETS_MAX: usize = 8;
const OVERLAY_BULLET_MAX_CHARS: usize = 240;
const OVERLAY_GROUP_KEY_MAX_CHARS: usize = 64;
const OVERLAY_VISUAL_MAX_CHARS: usize = 64;

/// Returns the first `(path, key)` matching [`FORBIDDEN_OVERLAY_KEYS`] at any nesting depth.
pub fn find_forbidden_overlay_key(val: &Value, path: &str) -> Option<(String, String)> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let kp = format!("{path}.{k}");
                if FORBIDDEN_OVERLAY_KEYS.contains(&k.as_str()) {
                    return Some((kp, k.clone()));
                }
                if let Some(found) = find_forbidden_overlay_key(v, &kp) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(arr) => {
            for (i, v) in arr.iter().enumerate() {
                if let Some(found) = find_forbidden_overlay_key(v, &format!("{path}[{i}]")) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

/// Returns `true` when `tag` is forbidden on a `view_overlay` node (`specs/canonical-view-state.md` §2.2).
pub fn is_forbidden_overlay_tag(tag: &str) -> bool {
    let t = tag.trim().to_ascii_lowercase();
    if FORBIDDEN_OVERLAY_TAGS.contains(&t.as_str()) {
        return true;
    }
    if let Some((ns, _)) = t.split_once(':') {
        if FORBIDDEN_OVERLAY_TAG_NAMESPACES.contains(&ns) {
            return true;
        }
    }
    if FORBIDDEN_OVERLAY_TAG_PREFIXES.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    t.starts_with("status:") && t != "status:active" && t != "status:trashed"
}

/// Returns `true` when `raw` targets a `view_overlay:*` node or retired `state:*:swarm.brief.*` silo.
pub fn is_forbidden_canonical_target_ref(raw: &str) -> bool {
    let s = raw.trim();
    let bare = s.strip_prefix("node:").unwrap_or(s).trim();
    if bare.starts_with("view_overlay:") {
        return true;
    }
    bare.starts_with("state:") && bare.contains(":swarm.brief.")
}

/// Validates a `view_overlay` / `presents.items[].display` JSON object against §2.1 bounds.
pub fn validate_overlay_display_bounds(val: &Value, path: &str) -> Vec<(String, String, String)> {
    let mut errs = Vec::new();
    let Some(obj) = val.as_object() else {
        errs.push((path.to_string(), "invalid_type".into(), "'display' must be an object".into()));
        return errs;
    };
    const ALLOWED: &[&str] = &[
        "title_override",
        "summary",
        "bullets",
        "group_key",
        "sort_rank",
        "visual",
    ];
    for k in obj.keys() {
        if !ALLOWED.contains(&k.as_str()) {
            errs.push((
                format!("{path}.{k}"),
                "unknown_field".into(),
                format!("unknown display field '{k}'"),
            ));
        }
    }
    for (field, max_chars) in [
        ("title_override", OVERLAY_TITLE_MAX_CHARS),
        ("summary", OVERLAY_SUMMARY_MAX_CHARS),
        ("group_key", OVERLAY_GROUP_KEY_MAX_CHARS),
    ] {
        if let Some(v) = obj.get(field).filter(|v| !v.is_null()) {
            match v.as_str() {
                Some(s) if s.chars().count() <= max_chars => {}
                Some(s) => errs.push((
                    format!("{path}.{field}"),
                    "limit_out_of_range".into(),
                    format!("'{field}' length {} exceeds {max_chars} chars", s.chars().count()),
                )),
                None => errs.push((
                    format!("{path}.{field}"),
                    "invalid_type".into(),
                    format!("'{field}' must be a string"),
                )),
            }
        }
    }
    if let Some(v) = obj.get("bullets").filter(|v| !v.is_null()) {
        match v.as_array() {
            Some(arr) => {
                if arr.len() > OVERLAY_BULLETS_MAX {
                    errs.push((
                        format!("{path}.bullets"),
                        "limit_out_of_range".into(),
                        format!("'bullets' has {} items; max is {OVERLAY_BULLETS_MAX}", arr.len()),
                    ));
                }
                for (i, item) in arr.iter().enumerate() {
                    match item.as_str() {
                        Some(s) if s.chars().count() <= OVERLAY_BULLET_MAX_CHARS => {}
                        Some(s) => errs.push((
                            format!("{path}.bullets[{i}]"),
                            "limit_out_of_range".into(),
                            format!(
                                "bullet length {} exceeds {OVERLAY_BULLET_MAX_CHARS} chars",
                                s.chars().count()
                            ),
                        )),
                        None => errs.push((
                            format!("{path}.bullets[{i}]"),
                            "invalid_type".into(),
                            "bullet must be a string".into(),
                        )),
                    }
                }
            }
            None => errs.push((
                format!("{path}.bullets"),
                "invalid_type".into(),
                "'bullets' must be an array of strings".into(),
            )),
        }
    }
    if let Some(v) = obj.get("sort_rank").filter(|v| !v.is_null()) {
        if v.as_i64().is_none() {
            errs.push((
                format!("{path}.sort_rank"),
                "invalid_type".into(),
                "'sort_rank' must be a finite integer".into(),
            ));
        }
    }
    if let Some(v) = obj.get("visual").filter(|v| !v.is_null()) {
        let vp = format!("{path}.visual");
        match v.as_object() {
            Some(vobj) => {
                for (k, vv) in vobj {
                    if !matches!(k.as_str(), "icon" | "tone" | "density" | "slot") {
                        errs.push((
                            format!("{vp}.{k}"),
                            "unknown_field".into(),
                            format!("unknown display.visual field '{k}'"),
                        ));
                        continue;
                    }
                    if vv.is_null() {
                        continue;
                    }
                    match vv.as_str() {
                        Some(s) if s.chars().count() <= OVERLAY_VISUAL_MAX_CHARS => {}
                        Some(s) => errs.push((
                            format!("{vp}.{k}"),
                            "limit_out_of_range".into(),
                            format!(
                                "visual.{k} length {} exceeds {OVERLAY_VISUAL_MAX_CHARS} chars",
                                s.chars().count()
                            ),
                        )),
                        None => errs.push((
                            format!("{vp}.{k}"),
                            "invalid_type".into(),
                            format!("visual.{k} must be a string"),
                        )),
                    }
                }
            }
            None => errs.push((vp, "invalid_type".into(), "'visual' must be an object".into())),
        }
    }
    errs
}

fn reject_overlay_path(raw: Option<&Value>, path: &str, reason: &str, col: &mut Collector) {
    if raw
        .and_then(Value::as_str)
        .is_some_and(|s| s.trim().starts_with("$overlay"))
    {
        col.err(path, "invalid_binding_path", reason, None);
    }
}

fn validate_presents_object(
    val: &Value,
    path: &str,
    source_names: &BTreeSet<String>,
    sources_map: Option<&serde_json::Map<String, Value>>,
    col: &mut Collector,
) {
    if let Some((kp, key)) = find_forbidden_overlay_key(val, path) {
        col.err(
            kp,
            "forbidden_overlay_state",
            format!("presents overlay must not carry competing lifecycle key '{key}'"),
            None,
        );
    }
    let Some(pobj) = val.as_object() else {
        col.err(path, "invalid_type", "'presents' must be an object", None);
        return;
    };
    check_exact_keys(
        pobj,
        &["source", "view_id", "overlay_source", "items"],
        &["source", "view_id"],
        path,
        col,
    );
    let src = require_non_empty_str(pobj, "source", path, "empty_field", col);
    if let Some(s) = src {
        if !source_names.contains(s) {
            col.err(
                format!("{path}.source"),
                "unknown_source",
                format!("unknown presents source '{s}'"),
                None,
            );
        }
    }
    let view_id = require_non_empty_str(pobj, "view_id", path, "empty_field", col);
    if let Some(vid) = view_id {
        if !is_valid_ident(vid) {
            col.err(
                format!("{path}.view_id"),
                "invalid_identifier",
                "presents.view_id must match [A-Za-z0-9_-]{1,64}",
                None,
            );
        }
    }
    let ov_src_val = pobj.get("overlay_source").filter(|v| !v.is_null());
    let items_val = pobj.get("items").filter(|v| !v.is_null());
    if ov_src_val.is_none() && items_val.is_none() {
        col.err(
            path,
            "missing_field",
            "presents must declare 'overlay_source' and/or 'items'",
            None,
        );
    }
    if let Some(ov_val) = ov_src_val {
        let op = format!("{path}.overlay_source");
        match ov_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            None => col.err(&op, "empty_field", "'overlay_source' must be a non-empty string", None),
            Some(os) => {
                if !source_names.contains(os) {
                    col.err(&op, "unknown_source", format!("unknown overlay_source '{os}'"), None);
                } else if src == Some(os) {
                    col.err(
                        &op,
                        "invalid_overlay_source",
                        "presents.overlay_source must differ from presents.source",
                        None,
                    );
                } else if let Some(sdef) = sources_map.and_then(|m| m.get(os)) {
                    let tags = sdef.pointer("/read/Nodes/tags").and_then(Value::as_array);
                    match tags {
                        None => col.err(
                            &op,
                            "invalid_overlay_source",
                            format!("overlay_source '{os}' must be a bounded read.Nodes source"),
                            None,
                        ),
                        Some(tarr) => {
                            let tstrs: Vec<&str> =
                                tarr.iter().filter_map(Value::as_str).map(str::trim).collect();
                            for t in &tstrs {
                                if is_forbidden_overlay_tag(t) {
                                    col.err(
                                        &op,
                                        "forbidden_overlay_tag",
                                        format!(
                                            "overlay_source '{os}' carries forbidden overlay tag '{t}'"
                                        ),
                                        None,
                                    );
                                }
                            }
                            let want_class = view_id.map(|v| format!("view:class:{v}"));
                            if !tstrs.contains(&"view_overlay")
                                || !tstrs.contains(&"status:active")
                                || want_class
                                    .as_deref()
                                    .is_some_and(|wc| !tstrs.contains(&wc))
                            {
                                col.err(
                                    &op,
                                    "invalid_overlay_source",
                                    format!(
                                        "overlay_source '{os}' must query tags ['view_overlay', 'view:class:<view_id>', 'status:active']"
                                    ),
                                    None,
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some(iv) = items_val {
        let ip = format!("{path}.items");
        match iv.as_array() {
            None => col.err(&ip, "invalid_type", "'presents.items' must be an array", None),
            Some(arr) => {
                let mut seen_refs = BTreeSet::new();
                for (i, item) in arr.iter().enumerate() {
                    let ep = format!("{ip}[{i}]");
                    let Some(iobj) = item.as_object() else {
                        col.err(&ep, "invalid_type", "presents item must be an object", None);
                        continue;
                    };
                    if let Some(tarr) = iobj.get("tags").and_then(Value::as_array) {
                        for t in tarr.iter().filter_map(Value::as_str) {
                            if is_forbidden_overlay_tag(t) {
                                col.err(
                                    format!("{ep}.tags"),
                                    "forbidden_overlay_tag",
                                    format!("presents item carries forbidden overlay tag '{t}'"),
                                    None,
                                );
                            }
                        }
                    }
                    check_exact_keys(
                        iobj,
                        &["ref", "source_rev", "display"],
                        &["ref", "source_rev", "display"],
                        &ep,
                        col,
                    );
                    if let Some(r) = require_non_empty_str(iobj, "ref", &ep, "empty_field", col) {
                        let rt = r.trim();
                        if rt.len() > 256
                            || is_proto_segment(rt)
                            || rt.chars().any(char::is_control)
                            || is_forbidden_canonical_target_ref(rt)
                        {
                            col.err(
                                format!("{ep}.ref"),
                                "invalid_overlay_ref",
                                format!(
                                    "presents item ref '{rt}' must target a canonical node (never view_overlay:* or state:*:swarm.brief.*)"
                                ),
                                None,
                            );
                        } else if !seen_refs.insert(rt.to_string()) {
                            col.err(
                                format!("{ep}.ref"),
                                "duplicate_overlay_ref",
                                format!("duplicate presents item ref '{rt}'"),
                                None,
                            );
                        }
                    }
                    if let Some(sr) = iobj.get("source_rev") {
                        if sr.as_u64().is_none_or(|n| n < 1) {
                            col.err(
                                format!("{ep}.source_rev"),
                                "invalid_source_rev",
                                "presents item source_rev must be an integer >= 1",
                                None,
                            );
                        }
                    }
                    if let Some(disp) = iobj.get("display") {
                        for (dp, code, msg) in
                            validate_overlay_display_bounds(disp, &format!("{ep}.display"))
                        {
                            col.err(dp, &code, msg, None);
                        }
                    }
                }
            }
        }
    }
}

struct ActionBindingCtx<'a> {
    door: &'a str,
    capability: Option<&'a str>,
    tainted: bool,
    params: &'a BTreeSet<String>,
}

fn validate_action_binding(
    val: &Value,
    path: &str,
    ctx: &ActionBindingCtx<'_>,
    col: &mut Collector,
) {
    let Some(bobj) = val.as_object() else {
        col.err(path, "invalid_type", "action 'binding' must be an object", None);
        return;
    };
    check_exact_keys(
        bobj,
        &["target_ref", "verb", "params", "expected_rev"],
        &["target_ref", "verb", "expected_rev"],
        path,
        col,
    );
    if ctx.tainted {
        col.err(
            path,
            ERR_TAINT_BLOCKED,
            "mutating protocol verb bindings are forbidden on tainted / Ring 3b views",
            None,
        );
    }
    if ctx.door == "read" {
        col.err(
            path,
            "door_mismatch",
            "protocol verb bindings are mutating and require door 'two_way' or 'one_way'",
            None,
        );
    }
    let verb = require_non_empty_str(bobj, "verb", path, "empty_field", col);
    if let Some(v) = verb {
        let vt = v.trim();
        if !DECLARED_PROTOCOL_VERBS.contains(&vt) {
            col.err(
                format!("{path}.verb"),
                "unknown_protocol_verb",
                format!("unknown protocol verb '{vt}'"),
                None,
            );
        } else if let Some(cap) = ctx.capability {
            let want = format!("plugin.action:{vt}");
            if cap.trim() != want {
                col.err(
                    format!("{path}.verb"),
                    "capability_mismatch",
                    format!("binding verb '{vt}' requires capability '{want}', got '{cap}'"),
                    None,
                );
            }
        }
    }
    if let Some(tr) = require_non_empty_str(bobj, "target_ref", path, "empty_field", col) {
        let tt = tr.trim();
        let tp = format!("{path}.target_ref");
        if tt.starts_with('$') {
            if tt.starts_with("$overlay") {
                col.err(
                    &tp,
                    "invalid_target_ref",
                    "binding.target_ref must resolve to a canonical node, never $overlay",
                    None,
                );
            } else {
                check_binding_path(bobj.get("target_ref"), &tp, ctx.params, col);
            }
        } else if tt.len() > 256
            || is_proto_segment(tt)
            || tt.chars().any(char::is_control)
            || is_forbidden_canonical_target_ref(tt)
        {
            col.err(
                &tp,
                "invalid_target_ref",
                format!(
                    "binding.target_ref '{tt}' must target a canonical node (never view_overlay:* or state:*:swarm.brief.*)"
                ),
                None,
            );
        }
    }
    if let Some(er) = bobj.get("expected_rev") {
        let ep = format!("{path}.expected_rev");
        if let Some(s) = er.as_str() {
            let st = s.trim();
            if st.starts_with("$overlay")
                || !(st.starts_with("$row.")
                    || st.starts_with("$selected.")
                    || st.starts_with("$params.")
                    || st.starts_with("$arg."))
            {
                col.err(
                    &ep,
                    "invalid_expected_rev",
                    "binding.expected_rev must be a positive integer or canonical $row/$selected/$params/$arg path (never $overlay.source_rev)",
                    None,
                );
            } else {
                check_binding_path(Some(er), &ep, ctx.params, col);
            }
        } else if er.as_u64().is_none_or(|n| n < 1) {
            col.err(
                &ep,
                "invalid_expected_rev",
                "binding.expected_rev must be an integer >= 1 or canonical binding path",
                None,
            );
        }
    }
    if let Some(pv) = bobj.get("params").filter(|v| !v.is_null()) {
        match pv.as_object() {
            None => col.err(
                format!("{path}.params"),
                "invalid_type",
                "binding.params must be an object",
                None,
            ),
            Some(pmap) => {
                if verb.map(str::trim) == Some("cos.control")
                    && pmap
                        .get("action")
                        .and_then(Value::as_str)
                        .is_some_and(|a| matches!(a.trim(), "approve_draft" | "cancel_run"))
                    && ctx.door != "one_way"
                {
                    col.err(
                        path,
                        "door_mismatch",
                        "cos.control approve_draft/cancel_run requires door 'one_way'",
                        None,
                    );
                }
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct SpecValidationMeta {
    pub tainted: bool,
    pub has_write_actions: bool,
    pub has_one_way_actions: bool,
    pub store_ids: BTreeSet<String>,
    pub query_scopes: BTreeSet<String>,
}

/// Validates an `imp.view@1` declarative `ViewSpec` (1:1 parity with `validate_view.py`).
pub fn validate_view_spec(
    spec: &Value,
    path: &str,
    tainted_override: bool,
    col: &mut Collector,
) -> SpecValidationMeta {
    let mut meta = SpecValidationMeta::default();
    let Some(obj) = spec.as_object() else {
        col.err(path, "schema_error", "ViewSpec must be a JSON object", None);
        return meta;
    };
    let byte_len = canonical_json_bytes(spec).len();
    if byte_len > MAX_VIEW_SPEC_BYTES {
        col.err(
            path,
            "size_exceeded",
            format!("ViewSpec size {byte_len} B exceeds {MAX_VIEW_SPEC_BYTES} B (32 KiB) cap"),
            None,
        );
    }
    scan_tree(spec, path, 0, MAX_VIEW_DEPTH * 3, true, false, col);
    check_exact_keys(
        obj,
        &[
            "v",
            "id",
            "title",
            "layout",
            "sources",
            "params",
            "actions",
            "capabilities",
            "tainted",
            "surfaceTainted",
            "surface_tainted",
            "presents",
            "atoms",
        ],
        &["v", "title", "atoms"],
        path,
        col,
    );
    if obj.get("v").and_then(Value::as_u64) != Some(1) {
        col.err(format!("{path}.v"), "unsupported_version", "expected ViewSpec v == 1", None);
    }
    if let Some(id_val) = obj.get("id").filter(|v| !v.is_null()) {
        if !id_val.as_str().is_some_and(is_valid_ident) {
            col.err(
                format!("{path}.id"),
                "invalid_identifier",
                "ViewSpec id must match [A-Za-z0-9_-]{1,64}",
                None,
            );
        }
    }
    require_non_empty_str(obj, "title", path, "empty_field", col);
    if let Some(layout_val) = obj.get("layout") {
        if !layout_val
            .as_str()
            .is_some_and(|l| matches!(l, "stack" | "grid" | "split"))
        {
            col.err(
                format!("{path}.layout"),
                "invalid_layout",
                "layout must be 'stack', 'grid', or 'split'",
                None,
            );
        }
    }

    let mut tainted = tainted_override;
    for tflag in ["tainted", "surfaceTainted", "surface_tainted"] {
        if let Some(v) = obj.get(tflag) {
            match v.as_bool() {
                Some(b) => tainted |= b,
                None => col.err(
                    format!("{path}.{tflag}"),
                    "invalid_type",
                    format!("'{tflag}' must be a boolean"),
                    None,
                ),
            }
        }
    }
    meta.tainted = tainted;

    // Params
    let mut param_names = BTreeSet::new();
    if let Some(params_val) = obj.get("params") {
        match params_val.as_object() {
            Some(pmap) => {
                for (pname, pdef_val) in pmap {
                    let pp = format!("{path}.params.{pname}");
                    if !is_valid_ident(pname) {
                        col.err(&pp, "invalid_identifier", format!("invalid param name '{pname}'"), None);
                    } else {
                        param_names.insert(pname.clone());
                    }
                    let Some(pdef) = pdef_val.as_object() else {
                        col.err(&pp, "invalid_type", "param definition must be an object", None);
                        continue;
                    };
                    check_exact_keys(pdef, &["type", "default", "url"], &["type"], &pp, col);
                    if let Some(uv) = pdef.get("url").filter(|v| !v.is_null()) {
                        if !uv.is_boolean() {
                            col.err(format!("{pp}.url"), "invalid_type", "'url' must be a boolean", None);
                        }
                    }
                    match pdef.get("type").and_then(Value::as_str).and_then(parse_param_type) {
                        Some(pt) => {
                            if let Some(def) = pdef.get("default").filter(|v| !v.is_null()) {
                                if !param_value_matches(pt, def) {
                                    col.err(
                                        format!("{pp}.default"),
                                        "invalid_param_default",
                                        format!("default does not match type '{}'", pt.as_str()),
                                        None,
                                    );
                                }
                            }
                        }
                        None => col.err(
                            format!("{pp}.type"),
                            "invalid_param_type",
                            "param type must be string|number|boolean|string_list",
                            None,
                        ),
                    }
                }
            }
            None => col.err(format!("{path}.params"), "invalid_type", "'params' must be an object", None),
        }
    }

    // Capabilities
    let mut declared_caps = BTreeSet::new();
    if let Some(caps_val) = obj.get("capabilities") {
        match caps_val.as_array() {
            Some(arr) => {
                for (idx, item) in arr.iter().enumerate() {
                    let cp = format!("{path}.capabilities[{idx}]");
                    let Some(cap) = item.as_str() else {
                        col.err(&cp, "invalid_type", "capability entry must be a string", None);
                        continue;
                    };
                    declared_caps.insert(cap.trim().to_string());
                    if is_denied_surface_capability(cap) {
                        col.err(
                            &cp,
                            "capability_denied",
                            format!("capability '{cap}' is forbidden on View surfaces"),
                            None,
                        );
                    } else if tainted && !is_read_only_view_capability(cap) {
                        col.err(
                            &cp,
                            ERR_TAINT_BLOCKED,
                            format!("non-read-only capability '{cap}' is forbidden on tainted / Ring 3b views"),
                            None,
                        );
                    }
                }
            }
            None => col.err(
                format!("{path}.capabilities"),
                "invalid_type",
                "'capabilities' must be an array of strings",
                None,
            ),
        }
    }

    // Sources (bounded `1..=MAX_VIEW_SOURCES` when declared; omit for static views)
    let mut source_names = BTreeSet::new();
    if let Some(sources_val) = obj.get("sources") {
        match sources_val.as_object() {
            Some(smap) => {
                if smap.is_empty() {
                    col.err(
                        format!("{path}.sources"),
                        "empty_sources",
                        format!("explicit ViewSpec 'sources' must declare 1..={MAX_VIEW_SOURCES} sources"),
                        Some("Omit 'sources' for static text/glance views, or declare at least 1 source."),
                    );
                } else if smap.len() > MAX_VIEW_SOURCES {
                    col.err(
                        format!("{path}.sources"),
                        "too_many_sources",
                        format!(
                            "ViewSpec declares {} sources; maximum is {MAX_VIEW_SOURCES}",
                            smap.len()
                        ),
                        Some("Keep at most 8 bounded sources per ViewSpec, or use an aggregator block / imp.doc@1."),
                    );
                }
                let multi_source = smap.len() > 1;
                for (sname, sdef_val) in smap {
                    let sp = format!("{path}.sources.{sname}");
                    if !is_valid_ident(sname) {
                        col.err(&sp, "invalid_identifier", format!("invalid source name '{sname}'"), None);
                    } else {
                        source_names.insert(sname.clone());
                    }
                    let Some(sdef) = sdef_val.as_object() else {
                        col.err(&sp, "invalid_type", "source definition must be an object", None);
                        continue;
                    };
                    check_exact_keys(
                        sdef,
                        &["read", "rpc", "capability", "store_id", "where", "sort"],
                        &[],
                        &sp,
                        col,
                    );
                    if let Some(sid_val) = sdef.get("store_id").filter(|v| !v.is_null()) {
                        match sid_val.as_str() {
                            Some(sid) if is_valid_ident(sid) => {
                                meta.store_ids.insert(sid.to_string());
                            }
                            _ => col.err(
                                format!("{sp}.store_id"),
                                "invalid_identifier",
                                "invalid source store_id",
                                None,
                            ),
                        }
                    } else {
                        meta.store_ids.insert("primary".into());
                    }
                    let read_opt = sdef.get("read").filter(|v| !v.is_null());
                    let rpc_opt = sdef.get("rpc").filter(|v| !v.is_null());
                    match (read_opt, rpc_opt) {
                        (Some(_), Some(_)) => col.err(
                            &sp,
                            "ambiguous_source",
                            format!("source '{sname}' must specify 'read' XOR 'rpc', not both"),
                            None,
                        ),
                        (None, None) => col.err(
                            &sp,
                            "missing_source_backend",
                            format!("source '{sname}' requires 'read' or 'rpc'"),
                            None,
                        ),
                        (Some(r), None) => validate_store_read(r, &format!("{sp}.read"), false, col),
                        (None, Some(rpc)) => validate_rpc_source(rpc, &format!("{sp}.rpc"), tainted, multi_source, col),
                    }
                    containers::validate_source_capability(sname, sdef, &declared_caps, multi_source, &sp, col);
                    if let Some(w_val) = sdef.get("where") {
                        match w_val.as_array() {
                            Some(clauses) => {
                                for (wi, cval) in clauses.iter().enumerate() {
                                    let wp = format!("{sp}.where[{wi}]");
                                    let Some(cm) = cval.as_object() else {
                                        col.err(&wp, "invalid_type", "FilterClause must be an object", None);
                                        continue;
                                    };
                                    check_exact_keys(cm, &["path", "op", "value"], &["path", "op", "value"], &wp, col);
                                    check_binding_path(cm.get("path"), &format!("{wp}.path"), &param_names, col);
                                    reject_overlay_path(cm.get("path"), &format!("{wp}.path"), "source where filters must target canonical fields, never $overlay", col);
                                    if !cm
                                        .get("op")
                                        .and_then(Value::as_str)
                                        .is_some_and(|op| matches!(op, "eq" | "neq" | "in" | "contains"))
                                    {
                                        col.err(format!("{wp}.op"), "invalid_filter_op", "op must be eq|neq|in|contains", None);
                                    }
                                }
                            }
                            None => col.err(format!("{sp}.where"), "invalid_type", "'where' must be an array", None),
                        }
                    }
                    if let Some(sort_val) = sdef.get("sort").filter(|v| !v.is_null()) {
                        match sort_val.as_object() {
                            Some(sm) => {
                                check_exact_keys(sm, &["path", "dir"], &["path", "dir"], &format!("{sp}.sort"), col);
                                check_binding_path(sm.get("path"), &format!("{sp}.sort.path"), &param_names, col);
                                reject_overlay_path(sm.get("path"), &format!("{sp}.sort.path"), "source sort must target canonical fields, never $overlay", col);
                                if !sm.get("dir").and_then(Value::as_str).is_some_and(|d| matches!(d, "asc" | "desc")) {
                                    col.err(format!("{sp}.sort.dir"), "invalid_sort_dir", "sort.dir must be 'asc' or 'desc'", None);
                                }
                            }
                            None => col.err(format!("{sp}.sort"), "invalid_type", "'sort' must be an object", None),
                        }
                    }
                }
            }
            None => col.err(format!("{path}.sources"), "invalid_type", "'sources' must be an object", None),
        }
    }

    // Optional Case 1 `presents` read-only overlay binding (`specs/canonical-view-state.md`)
    let has_presents = obj.get("presents").is_some_and(|v| !v.is_null());
    if let Some(pval) = obj.get("presents").filter(|v| !v.is_null()) {
        validate_presents_object(
            pval,
            &format!("{path}.presents"),
            &source_names,
            obj.get("sources").and_then(Value::as_object),
            col,
        );
    }

    // Actions (door gating, taint rejection, mandatory `ConfirmSpec` on `one_way`)
    let mut action_doors: BTreeMap<String, String> = BTreeMap::new();
    let mut one_way_actions: BTreeSet<String> = BTreeSet::new();
    if let Some(actions_val) = obj.get("actions") {
        match actions_val.as_object() {
            Some(amap) => {
                for (aname, adef_val) in amap {
                    let ap = format!("{path}.actions.{aname}");
                    if !is_valid_ident(aname) {
                        col.err(&ap, "invalid_identifier", format!("invalid action name '{aname}'"), None);
                    }
                    let Some(adef) = adef_val.as_object() else {
                        col.err(&ap, "invalid_type", "action definition must be an object", None);
                        continue;
                    };
                    check_exact_keys(
                        adef,
                        &["label", "door", "capability", "target", "args", "binding", "undo", "confirm"],
                        &["label", "door", "capability"],
                        &ap,
                        col,
                    );
                    require_non_empty_str(adef, "label", &ap, "empty_field", col);
                    let door = adef.get("door").and_then(Value::as_str).unwrap_or("");
                    if !matches!(door, "read" | "two_way" | "one_way") {
                        col.err(
                            format!("{ap}.door"),
                            "invalid_door",
                            "action door must be 'read', 'two_way', or 'one_way'",
                            None,
                        );
                    } else {
                        action_doors.insert(aname.clone(), door.to_string());
                        if door != "read" {
                            meta.has_write_actions = true;
                        }
                        if tainted && door != "read" {
                            col.err(
                                format!("{ap}.door"),
                                ERR_TAINT_BLOCKED,
                                format!("action '{aname}' with door '{door}' is forbidden on tainted / Ring 3b views"),
                                None,
                            );
                        }
                    }
                    let action_cap = require_non_empty_str(adef, "capability", &ap, "empty_field", col);
                    if let Some(acap) = action_cap {
                        if is_denied_surface_capability(acap) {
                            col.err(
                                format!("{ap}.capability"),
                                "capability_denied",
                                format!("forbidden capability '{acap}'"),
                                None,
                            );
                        } else if door == "read"
                            && (acap.starts_with("store.write") || acap.starts_with("state.write"))
                        {
                            col.err(
                                format!("{ap}.capability"),
                                "door_mismatch",
                                format!("read action '{aname}' cannot request write capability '{acap}'"),
                                None,
                            );
                        } else if tainted && !is_read_only_view_capability(acap) {
                            col.err(
                                format!("{ap}.capability"),
                                ERR_TAINT_BLOCKED,
                                format!("action '{aname}' capability '{acap}' is blocked on tainted / Ring 3b views"),
                                None,
                            );
                        }
                    }
                    if let Some(bval) = adef.get("binding").filter(|v| !v.is_null()) {
                        if adef.contains_key("target") || adef.contains_key("args") {
                            col.err(
                                format!("{ap}.binding"),
                                "conflicting_action_target",
                                "action 'binding' is mutually exclusive with legacy 'target' and 'args'",
                                None,
                            );
                        }
                        validate_action_binding(
                            bval,
                            &format!("{ap}.binding"),
                            &ActionBindingCtx {
                                door,
                                capability: action_cap,
                                tainted,
                                params: &param_names,
                            },
                            col,
                        );
                    } else {
                        if has_presents && matches!(door, "two_way" | "one_way") {
                            col.err(
                                format!("{ap}.binding"),
                                "missing_binding",
                                format!("mutating action '{aname}' in a presents-backed ViewSpec must declare 'binding'"),
                                None,
                            );
                        }
                        if !adef.contains_key("target") {
                            col.err(
                                format!("{ap}.target"),
                                "missing_field",
                                "missing required field 'target' (or 'binding')",
                                None,
                            );
                        } else if let Some(target) = require_non_empty_str(adef, "target", &ap, "empty_field", col) {
                            if let Some(rest) = target.strip_prefix("rpc:") {
                                let parts: Vec<&str> = rest.split(':').collect();
                                if parts.len() != 3
                                    || !is_valid_plugin_ident(parts[0])
                                    || !is_valid_plugin_ident(parts[1])
                                    || parts[2].trim().is_empty()
                                {
                                    col.err(
                                        format!("{ap}.target"),
                                        "invalid_rpc_target",
                                        format!("rpc target '{target}' must match 'rpc:<plugin>:<kind>:<action>'"),
                                        None,
                                    );
                                }
                            }
                        }
                    }
                    if door == "one_way" {
                        meta.has_one_way_actions = true;
                        one_way_actions.insert(aname.clone());
                        validate_confirm_object(
                            adef.get("confirm"),
                            &format!("{ap}.confirm"),
                            col,
                        );
                    }
                }
            }
            None => col.err(format!("{path}.actions"), "invalid_type", "'actions' must be an object", None),
        }
    }

    // Atoms (15-atom vocabulary + dashboard UX lint rules)
    let mut gated_one_way = BTreeSet::new();
    let mut kpis_by_region: BTreeMap<String, usize> = BTreeMap::new();
    let mut primary_btns_by_region: BTreeMap<String, usize> = BTreeMap::new();
    let mut primary_focal_count = 0usize;
    let mut seen_atom_ids = BTreeSet::new();
    let mut total_atoms = 0usize;

    match obj.get("atoms").and_then(Value::as_array) {
        Some(atoms) if !atoms.is_empty() => {
            let mut scan_ctx = AtomScanCtx {
                sources: &source_names,
                params: &param_names,
                action_doors: &action_doors,
                one_way_actions: &one_way_actions,
                gated_one_way: &mut gated_one_way,
                kpis_by_region: &mut kpis_by_region,
                primary_btns_by_region: &mut primary_btns_by_region,
                primary_focal_count: &mut primary_focal_count,
                seen_atom_ids: &mut seen_atom_ids,
                total_atoms: &mut total_atoms,
                depth: 1,
                section_depth: 0,
                region_scope: String::new(),
            };
            containers::validate_atom_list(atoms, &format!("{path}.atoms"), &mut scan_ctx, col);
            if total_atoms > MAX_VIEW_ATOMS {
                col.err(
                    format!("{path}.atoms"),
                    "too_many_atoms",
                    format!("ViewSpec declares {total_atoms} atoms; maximum is {MAX_VIEW_ATOMS}"),
                    None,
                );
            }
        }
        _ => col.err(
            format!("{path}.atoms"),
            "empty_atoms",
            "ViewSpec must contain at least 1 atom",
            None,
        ),
    }

    for (reg, count) in kpis_by_region {
        if count > MAX_KPIS_PER_STRIP {
            col.err(
                format!("{path}.atoms"),
                "kpi_strip_overflow",
                format!("region '{reg}' declares {count} metric_chip tiles; maximum is {MAX_KPIS_PER_STRIP}"),
                None,
            );
        }
    }
    for (reg, count) in primary_btns_by_region {
        if count > 1 {
            col.err(
                format!("{path}.atoms"),
                "multiple_primary_ctas",
                format!("region '{reg}' declares {count} primary buttons; at most 1 primary CTA is allowed"),
                None,
            );
        }
    }
    if primary_focal_count > MAX_PRIMARY_REGIONS_WARN {
        col.warn(
            format!("{path}.atoms"),
            "cognitive_density",
            format!(
                "ViewSpec declares {primary_focal_count} primary focal regions; recommended ceiling is {MAX_PRIMARY_REGIONS_WARN}"
            ),
            None,
        );
    }
    for aname in one_way_actions.difference(&gated_one_way) {
        col.err(
            format!("{path}.actions.{aname}"),
            "unconfirmed_one_way",
            format!("one_way action '{aname}' has no matching confirm_gate atom"),
            None,
        );
    }
    meta
}

pub(super) fn validate_confirm_object(val: Option<&Value>, path: &str, col: &mut Collector) {
    let Some(cfm) = val.and_then(Value::as_object) else {
        col.err(
            path,
            "missing_confirm",
            "one_way action must declare ConfirmSpec { title, summary, blast_radius, confirm_label }",
            None,
        );
        return;
    };
    check_exact_keys(
        cfm,
        &[
            "title",
            "summary",
            "blast_radius",
            "confirm_label",
            "cancel_label",
            "tone",
        ],
        &["title", "summary", "blast_radius", "confirm_label"],
        path,
        col,
    );
    for ck in ["title", "summary", "blast_radius", "confirm_label"] {
        require_non_empty_str(cfm, ck, path, "empty_field", col);
    }
    for ck in ["title", "summary", "blast_radius", "confirm_label", "cancel_label"] {
        if cfm.get(ck).and_then(Value::as_str).is_some_and(|v| v.contains("$overlay")) {
            col.err(
                format!("{path}.{ck}"),
                "forbidden_overlay_confirm",
                "one_way confirm text must use literal canonical fields, never $overlay",
                None,
            );
        }
    }
}

pub(super) struct AtomScanCtx<'a> {
    pub(super) sources: &'a BTreeSet<String>,
    pub(super) params: &'a BTreeSet<String>,
    pub(super) action_doors: &'a BTreeMap<String, String>,
    pub(super) one_way_actions: &'a BTreeSet<String>,
    pub(super) gated_one_way: &'a mut BTreeSet<String>,
    pub(super) kpis_by_region: &'a mut BTreeMap<String, usize>,
    pub(super) primary_btns_by_region: &'a mut BTreeMap<String, usize>,
    pub(super) primary_focal_count: &'a mut usize,
    pub(super) seen_atom_ids: &'a mut BTreeSet<String>,
    pub(super) total_atoms: &'a mut usize,
    pub(super) depth: usize,
    pub(super) section_depth: usize,
    pub(super) region_scope: String,
}

fn require_declared_source(
    atom: &Map<String, Value>,
    ap: &str,
    sources: &BTreeSet<String>,
    col: &mut Collector,
) {
    let ok = atom
        .get("source")
        .and_then(Value::as_str)
        .is_some_and(|s| sources.contains(s));
    if !ok {
        col.err(
            format!("{ap}.source"),
            "unknown_source",
            "atom references undeclared source",
            None,
        );
    }
}

pub(super) fn validate_view_atom(
    atom: &Map<String, Value>,
    ap: &str,
    ctx: &mut AtomScanCtx<'_>,
    col: &mut Collector,
) {
    let reg_key = match atom.get("region").filter(|v| !v.is_null()) {
        Some(v) => match v.as_str() {
            Some(r @ ("nav" | "main" | "detail")) => r.to_string(),
            _ => {
                col.err(format!("{ap}.region"), "invalid_region", "region must be nav|main|detail", None);
                "main".into()
            }
        },
        None => "main".into(),
    };
    let reg_key = if ctx.region_scope.is_empty() { reg_key } else { ctx.region_scope.clone() };
    if let Some(aid_val) = atom.get("id").filter(|v| !v.is_null()) {
        match aid_val.as_str() {
            Some(aid) if is_valid_ident(aid) => {
                if !ctx.seen_atom_ids.insert(aid.to_string()) {
                    col.err(format!("{ap}.id"), "E_DUPLICATE_ID", format!("duplicate atom id '{aid}'"), None);
                }
            }
            _ => col.err(format!("{ap}.id"), "invalid_identifier", "invalid atom id", None),
        }
    }
    let kind = atom.get("kind").and_then(Value::as_str).unwrap_or("");
    match kind {
        "metric_chip" => {
            *ctx.kpis_by_region.entry(reg_key).or_insert(0) += 1;
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "label",
                    "source",
                    "agg",
                    "value_path",
                    "unit",
                    "explain",
                    "tone",
                    "empty_label",
                ],
                &["kind", "label", "source", "agg", "unit", "explain", "empty_label"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            require_non_empty_str(atom, "label", ap, "empty_field", col);
            match atom.get("agg").and_then(Value::as_str) {
                Some(agg @ ("count" | "sum" | "avg" | "min" | "max" | "pct")) => {
                    if agg != "count" && atom.get("value_path").filter(|v| !v.is_null()).is_none() {
                        col.err(
                            format!("{ap}.value_path"),
                            "missing_value_path",
                            format!("agg '{agg}' requires value_path"),
                            None,
                        );
                    } else if let Some(vp) = atom.get("value_path").filter(|v| !v.is_null()) {
                        check_binding_path(Some(vp), &format!("{ap}.value_path"), ctx.params, col);
                    }
                }
                _ => col.err(format!("{ap}.agg"), "invalid_agg", "agg must be count|sum|avg|min|max|pct", None),
            }
            require_non_empty_str(atom, "unit", ap, "missing_unit", col);
            require_non_empty_str(atom, "explain", ap, "missing_explain", col);
            require_non_empty_str(atom, "empty_label", ap, "missing_empty_label", col);
        }
        "sparkline" => {
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "source",
                    "value_path",
                    "label",
                    "unit",
                    "explain",
                    "tone",
                    "fill",
                    "show_min_max",
                    "empty_label",
                ],
                &["kind", "source", "value_path", "label", "unit", "explain", "empty_label"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            check_binding_path(atom.get("value_path"), &format!("{ap}.value_path"), ctx.params, col);
            require_non_empty_str(atom, "label", ap, "empty_field", col);
            require_non_empty_str(atom, "unit", ap, "missing_unit", col);
            require_non_empty_str(atom, "explain", ap, "missing_explain", col);
            require_non_empty_str(atom, "empty_label", ap, "missing_empty_label", col);
        }
        "chart" => {
            *ctx.primary_focal_count += 1;
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "source",
                    "label",
                    "unit",
                    "explain",
                    "chart_type",
                    "x_path",
                    "y_path",
                    "series_path",
                    "series",
                    "y_scale",
                    "empty_label",
                ],
                &["kind", "source", "label", "unit", "explain", "x_path", "empty_label"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            require_non_empty_str(atom, "label", ap, "empty_field", col);
            require_non_empty_str(atom, "unit", ap, "missing_unit", col);
            require_non_empty_str(atom, "explain", ap, "missing_explain", col);
            require_non_empty_str(atom, "empty_label", ap, "missing_empty_label", col);
            check_binding_path(atom.get("x_path"), &format!("{ap}.x_path"), ctx.params, col);
            if let Some(ct_val) = atom.get("chart_type") {
                match ct_val.as_str() {
                    Some("line" | "area" | "bar") => {}
                    Some(ct) if ANTIPATTERN_CHART_TYPES.contains(&ct.to_ascii_lowercase().as_str()) => {
                        col.err(
                            format!("{ap}.chart_type"),
                            "chart_antipattern",
                            format!("chart_type '{ct}' is a rejected perceptual encoding"),
                            None,
                        );
                    }
                    _ => col.err(
                        format!("{ap}.chart_type"),
                        "invalid_chart_type",
                        "chart_type must be line|area|bar",
                        None,
                    ),
                }
            }
            if let Some(ys_val) = atom.get("y_scale") {
                if !ys_val.as_str().is_some_and(|s| matches!(s, "linear" | "log")) {
                    col.err(format!("{ap}.y_scale"), "invalid_y_scale", "y_scale must be linear|log", None);
                }
            }
            if let Some(sp) = atom.get("series_path").filter(|v| !v.is_null()) {
                check_binding_path(Some(sp), &format!("{ap}.series_path"), ctx.params, col);
            }
            let series = match atom.get("series") {
                Some(Value::Array(arr)) => arr.as_slice(),
                Some(_) => {
                    col.err(format!("{ap}.series"), "invalid_type", "'series' must be an array", None);
                    &[]
                }
                None => &[],
            };
            if let Some(yp) = atom.get("y_path").filter(|v| !v.is_null()) {
                check_binding_path(Some(yp), &format!("{ap}.y_path"), ctx.params, col);
            } else if series.is_empty() {
                col.err(ap, "missing_chart_series", "chart requires 'y_path' or non-empty 'series'", None);
            }
            if series.len() > MAX_CHART_SERIES {
                col.err(
                    format!("{ap}.series"),
                    "too_many_chart_series",
                    format!("chart declares {} series; maximum is {MAX_CHART_SERIES}", series.len()),
                    None,
                );
            }
            for (si, sitem) in series.iter().enumerate() {
                let sp = format!("{ap}.series[{si}]");
                let Some(sm) = sitem.as_object() else {
                    col.err(&sp, "invalid_type", "series entry must be an object", None);
                    continue;
                };
                check_exact_keys(
                    sm,
                    &["key", "label", "value_path", "tone"],
                    &["key", "label", "value_path"],
                    &sp,
                    col,
                );
                require_non_empty_str(sm, "key", &sp, "empty_field", col);
                require_non_empty_str(sm, "label", &sp, "empty_field", col);
                check_binding_path(sm.get("value_path"), &format!("{sp}.value_path"), ctx.params, col);
            }
        }
        "table" => {
            *ctx.primary_focal_count += 1;
            check_exact_keys(
                atom,
                &["kind", "id", "region", "source", "row_key", "columns", "select_as", "empty_label"],
                &["kind", "source", "row_key", "columns", "empty_label"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            check_binding_path(atom.get("row_key"), &format!("{ap}.row_key"), ctx.params, col);
            require_non_empty_str(atom, "empty_label", ap, "missing_empty_label", col);
            match atom.get("columns").and_then(Value::as_array) {
                Some(cols) if !cols.is_empty() => {
                    for (ci, cval) in cols.iter().enumerate() {
                        let cp = format!("{ap}.columns[{ci}]");
                        let Some(cm) = cval.as_object() else {
                            col.err(&cp, "invalid_type", "column must be an object", None);
                            continue;
                        };
                        check_exact_keys(
                            cm,
                            &["key", "label", "path", "format", "numeric", "empty_label"],
                            &["key", "label", "path"],
                            &cp,
                            col,
                        );
                        require_non_empty_str(cm, "key", &cp, "empty_field", col);
                        require_non_empty_str(cm, "label", &cp, "empty_field", col);
                        check_binding_path(cm.get("path"), &format!("{cp}.path"), ctx.params, col);
                        if let Some(fmt_val) = cm.get("format").filter(|v| !v.is_null()) {
                            match fmt_val.as_str() {
                                Some(fmt @ ("compact" | "duration" | "pct")) => {
                                    if cm.get("numeric").and_then(Value::as_bool) != Some(true) {
                                        col.warn(
                                            format!("{cp}.numeric"),
                                            "numeric_alignment",
                                            format!("column with numeric format '{fmt}' should set numeric: true"),
                                            None,
                                        );
                                    }
                                }
                                Some("time_pt") => {}
                                _ => col.err(
                                    format!("{cp}.format"),
                                    "invalid_format",
                                    "format must be compact|duration|time_pt|pct",
                                    None,
                                ),
                            }
                        }
                    }
                }
                _ => col.err(format!("{ap}.columns"), "empty_columns", "table must declare at least 1 column", None),
            }
        }
        "feed" => {
            *ctx.primary_focal_count += 1;
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "source",
                    "row_key",
                    "author",
                    "avatar_text",
                    "timestamp",
                    "body",
                    "role",
                    "chips",
                    "unread",
                    "empty_label",
                    "select_as",
                ],
                &["kind", "source", "row_key", "author", "body", "empty_label"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            for pk in ["row_key", "author", "body"] {
                check_binding_path(atom.get(pk), &format!("{ap}.{pk}"), ctx.params, col);
            }
            for optk in ["avatar_text", "timestamp", "role", "unread"] {
                if let Some(v) = atom.get(optk).filter(|v| !v.is_null()) {
                    check_binding_path(Some(v), &format!("{ap}.{optk}"), ctx.params, col);
                }
            }
            if let Some(chips) = atom.get("chips").and_then(Value::as_array) {
                for (ci, chip) in chips.iter().enumerate() {
                    check_binding_path(Some(chip), &format!("{ap}.chips[{ci}]"), ctx.params, col);
                }
            }
            require_non_empty_str(atom, "empty_label", ap, "missing_empty_label", col);
        }
        "list" => {
            *ctx.primary_focal_count += 1;
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "source",
                    "row_key",
                    "primary",
                    "secondary",
                    "badge",
                    "empty_label",
                    "select_as",
                    "row_actions",
                ],
                &["kind", "source", "row_key", "primary", "empty_label"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            check_binding_path(atom.get("row_key"), &format!("{ap}.row_key"), ctx.params, col);
            check_binding_path(atom.get("primary"), &format!("{ap}.primary"), ctx.params, col);
            for optk in ["secondary", "badge"] {
                if let Some(v) = atom.get(optk).filter(|v| !v.is_null()) {
                    check_binding_path(Some(v), &format!("{ap}.{optk}"), ctx.params, col);
                }
            }
            require_non_empty_str(atom, "empty_label", ap, "missing_empty_label", col);
            if let Some(ras) = atom.get("row_actions").and_then(Value::as_array) {
                for (ri, rval) in ras.iter().enumerate() {
                    let aid = rval.as_str().unwrap_or("");
                    if !ctx.action_doors.contains_key(aid) {
                        col.err(format!("{ap}.row_actions[{ri}]"), "unknown_action", format!("unknown action '{aid}'"), None);
                    } else if ctx.one_way_actions.contains(aid) {
                        col.err(
                            format!("{ap}.row_actions[{ri}]"),
                            "unconfirmed_one_way",
                            format!("one_way action '{aid}' must use confirm_gate, not bare list row_actions"),
                            None,
                        );
                    }
                }
            }
        }
        "board" => {
            *ctx.primary_focal_count += 1;
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "source",
                    "row_key",
                    "lane_path",
                    "lanes",
                    "card_title",
                    "card_meta",
                    "move_action",
                    "select_as",
                    "empty_lane_label",
                ],
                &["kind", "source", "row_key", "lane_path", "lanes", "card_title"],
                ap,
                col,
            );
            require_declared_source(atom, ap, ctx.sources, col);
            for pk in ["row_key", "lane_path", "card_title"] {
                check_binding_path(atom.get(pk), &format!("{ap}.{pk}"), ctx.params, col);
            }
            if let Some(cm) = atom.get("card_meta").filter(|v| !v.is_null()) {
                check_binding_path(Some(cm), &format!("{ap}.card_meta"), ctx.params, col);
            }
            match atom.get("lanes").and_then(Value::as_array) {
                Some(lanes) if !lanes.is_empty() => {
                    if lanes.len() > MAX_BOARD_LANES {
                        col.warn(
                            format!("{ap}.lanes"),
                            "too_many_lanes",
                            format!("board has {} lanes; keep <= {MAX_BOARD_LANES}", lanes.len()),
                            None,
                        );
                    }
                    for (li, lval) in lanes.iter().enumerate() {
                        let lp = format!("{ap}.lanes[{li}]");
                        let Some(lm) = lval.as_object() else {
                            col.err(&lp, "invalid_type", "lane must be an object", None);
                            continue;
                        };
                        check_exact_keys(lm, &["id", "label", "tone"], &["id", "label"], &lp, col);
                        require_non_empty_str(lm, "id", &lp, "empty_field", col);
                        require_non_empty_str(lm, "label", &lp, "empty_field", col);
                    }
                }
                _ => col.err(format!("{ap}.lanes"), "empty_lanes", "board must declare at least 1 lane", None),
            }
            if atom
                .get("empty_lane_label")
                .and_then(Value::as_str)
                .is_none_or(|s| s.trim().is_empty())
            {
                col.warn(
                    format!("{ap}.empty_lane_label"),
                    "missing_empty_label",
                    "set empty_lane_label for empty board lanes",
                    None,
                );
            }
            if let Some(maid_val) = atom.get("move_action").filter(|v| !v.is_null()) {
                let maid = maid_val.as_str().unwrap_or("");
                match ctx.action_doors.get(maid).map(String::as_str) {
                    None => col.err(format!("{ap}.move_action"), "unknown_action", format!("unknown move_action '{maid}'"), None),
                    Some("two_way") => {}
                    Some(_) => col.err(
                        format!("{ap}.move_action"),
                        "door_mismatch",
                        format!("board move_action '{maid}' must be two_way"),
                        None,
                    ),
                }
            }
        }
        "kv" => {
            check_exact_keys(
                atom,
                &["kind", "id", "region", "source", "bind", "title", "fields", "empty_label"],
                &["kind", "fields"],
                ap,
                col,
            );
            if atom.get("source").filter(|v| !v.is_null()).is_some() {
                require_declared_source(atom, ap, ctx.sources, col);
            } else if let Some(b) = atom.get("bind").filter(|v| !v.is_null()) {
                check_binding_path(Some(b), &format!("{ap}.bind"), ctx.params, col);
            } else {
                col.err(ap, "missing_binding", "kv atom requires 'source' or 'bind'", None);
            }
            match atom.get("fields").and_then(Value::as_array) {
                Some(fields) if !fields.is_empty() => {
                    for (fi, fval) in fields.iter().enumerate() {
                        let fp = format!("{ap}.fields[{fi}]");
                        let Some(fm) = fval.as_object() else {
                            col.err(&fp, "invalid_type", "kv field must be an object", None);
                            continue;
                        };
                        check_exact_keys(
                            fm,
                            &["label", "path", "format", "empty_label"],
                            &["label", "path"],
                            &fp,
                            col,
                        );
                        require_non_empty_str(fm, "label", &fp, "empty_field", col);
                        check_binding_path(fm.get("path"), &format!("{fp}.path"), ctx.params, col);
                        if let Some(fmt) = fm.get("format").filter(|v| !v.is_null()) {
                            if !fmt
                                .as_str()
                                .is_some_and(|s| matches!(s, "compact" | "duration" | "time_pt" | "pct"))
                            {
                                col.err(
                                    format!("{fp}.format"),
                                    "invalid_format",
                                    "format must be compact|duration|time_pt|pct",
                                    None,
                                );
                            }
                        }
                    }
                }
                _ => col.err(format!("{ap}.fields"), "empty_field", "kv atom requires non-empty fields", None),
            }
        }
        "filter_bar" => {
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "source",
                    "search_param",
                    "placeholder",
                    "filters",
                    "sort_param",
                    "sort_options",
                ],
                &[],
                ap,
                col,
            );
            if atom.get("source").filter(|v| !v.is_null()).is_some() {
                require_declared_source(atom, ap, ctx.sources, col);
            }
            for pk in ["search_param", "sort_param"] {
                if let Some(pv) = atom.get(pk).filter(|v| !v.is_null()) {
                    if !pv.as_str().is_some_and(|s| ctx.params.contains(s)) {
                        col.err(format!("{ap}.{pk}"), "unknown_param", format!("unknown {pk}"), None);
                    }
                }
            }
            if let Some(flts) = atom.get("filters").and_then(Value::as_array) {
                for (fi, fval) in flts.iter().enumerate() {
                    let fp = format!("{ap}.filters[{fi}]");
                    let Some(fm) = fval.as_object() else {
                        col.err(&fp, "invalid_type", "filter item must be an object", None);
                        continue;
                    };
                    check_exact_keys(
                        fm,
                        &["param", "label", "options", "source", "from_source_field"],
                        &["param", "label"],
                        &fp,
                        col,
                    );
                    if !fm.get("param").and_then(Value::as_str).is_some_and(|s| ctx.params.contains(s)) {
                        col.err(format!("{fp}.param"), "unknown_param", "unknown filter param", None);
                    }
                    require_non_empty_str(fm, "label", &fp, "empty_field", col);
                    if fm.get("source").filter(|v| !v.is_null()).is_some() {
                        require_declared_source(fm, &fp, ctx.sources, col);
                    }
                    if let Some(fsf) = fm.get("from_source_field").filter(|v| !v.is_null()) {
                        check_binding_path(Some(fsf), &format!("{fp}.from_source_field"), ctx.params, col);
                    }
                }
            }
        }
        "text" => {
            check_exact_keys(
                atom,
                &["kind", "id", "region", "variant", "template", "title", "tone", "source", "value_path"],
                &["kind", "variant", "template"],
                ap,
                col,
            );
            match (
                atom.get("source").filter(|v| !v.is_null()),
                atom.get("value_path").filter(|v| !v.is_null()),
            ) {
                (Some(_), Some(vp)) => {
                    require_declared_source(atom, ap, ctx.sources, col);
                    check_binding_path(Some(vp), &format!("{ap}.value_path"), ctx.params, col);
                }
                (Some(_), None) | (None, Some(_)) => col.err(
                    ap,
                    "missing_binding",
                    "text atom must specify both 'source' and 'value_path' together",
                    None,
                ),
                (None, None) => {}
            }
            if !atom
                .get("variant")
                .and_then(Value::as_str)
                .is_some_and(|v| matches!(v, "heading" | "body" | "muted" | "banner"))
            {
                col.err(
                    format!("{ap}.variant"),
                    "invalid_variant",
                    "text variant must be heading|body|muted|banner",
                    None,
                );
            }
            require_non_empty_str(atom, "template", ap, "empty_field", col);
        }
        "button" => {
            check_exact_keys(
                atom,
                &["kind", "id", "region", "label", "action_id", "args", "variant", "icon"],
                &["kind", "label", "action_id"],
                ap,
                col,
            );
            require_non_empty_str(atom, "label", ap, "empty_field", col);
            let baid = atom.get("action_id").and_then(Value::as_str).unwrap_or("");
            if !ctx.action_doors.contains_key(baid) {
                col.err(format!("{ap}.action_id"), "unknown_action", format!("unknown action_id '{baid}'"), None);
            } else if ctx.one_way_actions.contains(baid) {
                col.err(
                    format!("{ap}.action_id"),
                    "unconfirmed_one_way",
                    format!("one_way action '{baid}' cannot bind to a plain button; use confirm_gate"),
                    None,
                );
            }
            if atom
                .get("variant")
                .and_then(Value::as_str)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("primary"))
            {
                *ctx.primary_btns_by_region.entry(reg_key).or_insert(0) += 1;
            }
        }
        "confirm_gate" => {
            check_exact_keys(
                atom,
                &[
                    "kind",
                    "id",
                    "region",
                    "action_id",
                    "trigger_label",
                    "title",
                    "summary",
                    "blast_radius",
                    "confirm_label",
                    "cancel_label",
                    "tone",
                ],
                &[
                    "kind",
                    "action_id",
                    "trigger_label",
                    "title",
                    "summary",
                    "blast_radius",
                    "confirm_label",
                ],
                ap,
                col,
            );
            for ck in ["trigger_label", "title", "summary", "blast_radius", "confirm_label"] {
                require_non_empty_str(atom, ck, ap, "empty_field", col);
            }
            for ck in ["trigger_label", "title", "summary", "blast_radius", "confirm_label", "cancel_label"] {
                if atom.get(ck).and_then(Value::as_str).is_some_and(|v| v.contains("$overlay")) {
                    col.err(
                        format!("{ap}.{ck}"),
                        "forbidden_overlay_confirm",
                        "confirm_gate text must use literal canonical fields, never $overlay",
                        None,
                    );
                }
            }
            let caid = atom.get("action_id").and_then(Value::as_str).unwrap_or("");
            match ctx.action_doors.get(caid).map(String::as_str) {
                None => col.err(
                    format!("{ap}.action_id"),
                    "unknown_action",
                    format!("unknown confirm_gate action_id '{caid}'"),
                    None,
                ),
                Some("one_way") => {
                    ctx.gated_one_way.insert(caid.to_string());
                }
                Some(_) => col.err(
                    format!("{ap}.action_id"),
                    "door_mismatch",
                    format!("confirm_gate action '{caid}' must be one_way"),
                    None,
                ),
            }
        }
        _ if containers::validate_container_atom(kind, atom, ap, &reg_key, ctx, col) => {}
        _ => col.err(
            format!("{ap}.kind"),
            "schema_error",
            format!("unknown ViewAtom kind '{kind}'"),
            None,
        ),
    }
}

/// Input parameters for [`validate_spec_for_paradigm_with_validator`].
pub struct SpecValidationInput<'a> {
    pub paradigm: ViewParadigm,
    pub spec: &'a Value,
    pub path: &'a str,
    pub ring: ViewTrustRing,
    pub mode: MountMode,
    pub tainted: bool,
}

/// Extracts [`SpecValidationMeta`] (`tainted`, `has_write_actions`, `has_one_way_actions`,
/// `store_ids`) from an `imp.view@1` spec when structural validation is delegated to an injected
/// [`impromptu_core::pkg::UiManifestValidator`].
pub fn extract_view_spec_meta(spec: &Value, tainted_override: bool) -> SpecValidationMeta {
    let mut meta = SpecValidationMeta {
        tainted: tainted_override,
        ..Default::default()
    };
    let Some(obj) = spec.as_object() else {
        return meta;
    };
    for tflag in ["tainted", "surfaceTainted", "surface_tainted"] {
        if obj.get(tflag).and_then(Value::as_bool) == Some(true) {
            meta.tainted = true;
        }
    }
    if let Some(sources) = obj.get("sources").and_then(Value::as_object) {
        for sdef_val in sources.values() {
            let Some(sdef) = sdef_val.as_object() else {
                continue;
            };
            if let Some(sid_val) = sdef.get("store_id").filter(|v| !v.is_null()) {
                if let Some(sid) = sid_val.as_str().filter(|s| is_valid_ident(s)) {
                    meta.store_ids.insert(sid.to_string());
                }
            } else {
                meta.store_ids.insert("primary".into());
            }
        }
    }
    if let Some(actions) = obj.get("actions").and_then(Value::as_object) {
        for act in actions.values() {
            match act.get("door").and_then(Value::as_str) {
                Some("two_way") => meta.has_write_actions = true,
                Some("one_way") => {
                    meta.has_write_actions = true;
                    meta.has_one_way_actions = true;
                }
                _ => {}
            }
        }
    }
    meta
}

/// Validates `spec` for the given `paradigm`, delegating `imp.view@1` validation to `validator`
/// when injected by the composition root (`specs/packages.md` §2.6 `W3.1`).
pub fn validate_spec_for_paradigm_with_validator(
    input: &SpecValidationInput<'_>,
    validator: Option<&dyn impromptu_core::pkg::UiManifestValidator>,
    col: &mut Collector,
) -> SpecValidationMeta {
    let eff_tainted = input.tainted || input.ring == ViewTrustRing::Ring3b;
    if input.paradigm == ViewParadigm::ImpViewV1 {
        if let Some(v) = validator {
            if let Err(err) = v.validate_view_spec_with_taint(input.spec, eff_tainted) {
                let err_path = match err.path.as_deref() {
                    Some("$") | Some("view_spec") | None => input.path.to_string(),
                    Some(rest) if rest.starts_with("$.") => {
                        format!("{}{}", input.path, &rest[1..])
                    }
                    Some(other) => other.to_string(),
                };
                let (code, msg) = if let Some(stripped) = err
                    .message
                    .strip_prefix(&format!("{ERR_TAINT_BLOCKED}: "))
                {
                    (ERR_TAINT_BLOCKED, stripped.to_string())
                } else {
                    (err.code.as_str(), err.message)
                };
                col.err(err_path, code, msg, None);
            }
            return extract_view_spec_meta(input.spec, eff_tainted);
        }
    }
    validate_spec_for_paradigm(
        input.paradigm,
        input.spec,
        input.path,
        input.ring,
        input.mode,
        input.tainted,
        col,
    )
}

/// Validates `spec` for the given `paradigm`, trust ring, mount mode, and taint state.
pub fn validate_spec_for_paradigm(
    paradigm: ViewParadigm,
    spec: &Value,
    path: &str,
    ring: ViewTrustRing,
    mode: MountMode,
    tainted: bool,
    col: &mut Collector,
) -> SpecValidationMeta {
    let eff_tainted = tainted || ring == ViewTrustRing::Ring3b;
    match paradigm {
        ViewParadigm::ImpViewV1 => validate_view_spec(spec, path, eff_tainted, col),
        ViewParadigm::ImpDocV1 => {
            validate_ui_document(spec, path, mode, eff_tainted, !ring.is_first_party(), col)
        }
        ViewParadigm::ImpMarkdownV1 => {
            let meta = SpecValidationMeta {
                tainted: eff_tainted,
                ..Default::default()
            };
            let Some(obj) = spec.as_object() else {
                col.err(path, "schema_error", "imp.markdown@1 spec must be an object", None);
                return meta;
            };
            let byte_len = canonical_json_bytes(spec).len();
            if byte_len > MAX_WIDGET_SOURCE_BYTES {
                col.err(path, "size_exceeded", "imp.markdown@1 spec exceeds 64 KiB cap", None);
            }
            scan_tree(spec, path, 0, 12, false, true, col);
            check_exact_keys(
                obj,
                &["v", "path", "content", "title", "empty_label"],
                &[],
                path,
                col,
            );
            let has_p = obj.get("path").filter(|v| !v.is_null()).is_some();
            let has_c = obj.get("content").filter(|v| !v.is_null()).is_some();
            if has_p == has_c {
                col.err(path, "schema_error", "imp.markdown@1 spec requires 'path' XOR 'content'", None);
            } else if has_p {
                if !obj
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| is_confined_rel_path(p, Some(".md"), false))
                {
                    col.err(
                        format!("{path}.path"),
                        "unsafe_path",
                        "markdown spec.path must be a confined relative '*.md' path",
                        None,
                    );
                }
            } else {
                require_non_empty_str(obj, "content", path, "empty_field", col);
            }
            if obj.contains_key("empty_label") {
                require_non_empty_str(obj, "empty_label", path, "missing_empty_label", col);
            }
            meta
        }
        ViewParadigm::ImpFrameV1 => {
            let meta = SpecValidationMeta {
                tainted: eff_tainted,
                ..Default::default()
            };
            if eff_tainted {
                col.err(
                    path,
                    ERR_TAINT_BLOCKED,
                    "imp.frame@1 is forbidden on Ring 3b and tainted ViewClasses (0 JS allowed)",
                    Some("Use declarative imp.view@1, imp.doc@1, or imp.markdown@1."),
                );
            }
            let Some(obj) = spec.as_object() else {
                col.err(path, "schema_error", "imp.frame@1 spec must be an object", None);
                return meta;
            };
            scan_tree(spec, path, 0, 12, false, true, col);
            check_exact_keys(
                obj,
                &["entry", "module_ts", "title", "protocol"],
                &[],
                path,
                col,
            );
            let has_e = obj.get("entry").filter(|v| !v.is_null()).is_some();
            let has_m = obj.get("module_ts").filter(|v| !v.is_null()).is_some();
            if has_e == has_m {
                col.err(path, "schema_error", "imp.frame@1 spec requires 'entry' XOR 'module_ts'", None);
            } else if has_e {
                if !obj
                    .get("entry")
                    .and_then(Value::as_str)
                    .is_some_and(|e| is_confined_rel_path(e, None, false))
                {
                    col.err(
                        format!("{path}.entry"),
                        "unsafe_path",
                        "imp.frame@1 entry must be a confined relative path",
                        None,
                    );
                }
            } else if let Some(mts) = require_non_empty_str(obj, "module_ts", path, "empty_field", col) {
                if mts.len() > MAX_WIDGET_SOURCE_BYTES {
                    col.err(
                        format!("{path}.module_ts"),
                        "size_exceeded",
                        "module_ts exceeds 64 KiB cap",
                        None,
                    );
                }
            }
            if let Some(proto) = obj.get("protocol").filter(|v| !v.is_null()) {
                if !proto.as_str().is_some_and(|p| matches!(p, "imp" | "mcp-apps")) {
                    col.err(
                        format!("{path}.protocol"),
                        "invalid_protocol",
                        "protocol must be 'imp' or 'mcp-apps'",
                        None,
                    );
                }
            }
            meta
        }
        ViewParadigm::ImpModuleV1 => {
            let meta = SpecValidationMeta {
                tainted: eff_tainted,
                ..Default::default()
            };
            col.err(
                path,
                if eff_tainted {
                    ERR_TAINT_BLOCKED
                } else {
                    ERR_CAPABILITY_DENIED
                },
                "imp.module@1 is strictly reserved for server-discovered compiled Ring 1 (ring1a/ring1b, first-party) plugin manifests and cannot be authored via ViewClass specs (OD-5(A))",
                Some("Use declarative imp.view@1, imp.doc@1, imp.markdown@1, or sandboxed imp.frame@1."),
            );
            meta
        }
    }
}


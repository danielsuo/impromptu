//! Paradigm-specific payload validators (`imp.view@1` `ViewSpec` + 12-atom UX gates,
//! `imp.doc@1` `UiDocument`, `imp.markdown@1`, and `imp.frame@1`).

use super::*;

#[derive(Debug, Default)]
pub struct SpecValidationMeta {
    pub tainted: bool,
    pub has_write_actions: bool,
    pub has_one_way_actions: bool,
    pub store_ids: BTreeSet<String>,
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
                    check_exact_keys(pdef, &["type", "default"], &["type"], &pp, col);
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
    if let Some(caps_val) = obj.get("capabilities") {
        match caps_val.as_array() {
            Some(arr) => {
                for (idx, item) in arr.iter().enumerate() {
                    let cp = format!("{path}.capabilities[{idx}]");
                    let Some(cap) = item.as_str() else {
                        col.err(&cp, "invalid_type", "capability entry must be a string", None);
                        continue;
                    };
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

    // Sources (`MAX_VIEW_SOURCES = 1`, `OD-6(A)`)
    let mut source_names = BTreeSet::new();
    if let Some(sources_val) = obj.get("sources") {
        match sources_val.as_object() {
            Some(smap) => {
                if smap.len() > MAX_VIEW_SOURCES {
                    col.err(
                        format!("{path}.sources"),
                        "too_many_sources",
                        format!(
                            "ViewSpec declares {} sources; maximum is {MAX_VIEW_SOURCES}",
                            smap.len()
                        ),
                        Some("Compose multiple single-source ViewInstances or use imp.doc@1."),
                    );
                }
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
                        &["read", "rpc", "store_id", "where", "sort"],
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
                        (None, Some(rpc)) => validate_rpc_source(rpc, &format!("{sp}.rpc"), tainted, col),
                    }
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
                        &["label", "door", "capability", "target", "args", "undo", "confirm"],
                        &["label", "door", "capability", "target"],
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
                    if let Some(acap) = require_non_empty_str(adef, "capability", &ap, "empty_field", col) {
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
                    if let Some(target) = require_non_empty_str(adef, "target", &ap, "empty_field", col) {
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

    // Atoms (12-atom vocabulary + dashboard UX lint rules)
    let mut gated_one_way = BTreeSet::new();
    let mut kpis_by_region: BTreeMap<String, usize> = BTreeMap::new();
    let mut primary_btns_by_region: BTreeMap<String, usize> = BTreeMap::new();
    let mut primary_focal_count = 0usize;
    let mut seen_atom_ids = BTreeSet::new();

    match obj.get("atoms").and_then(Value::as_array) {
        Some(atoms) if !atoms.is_empty() => {
            if atoms.len() > MAX_VIEW_ATOMS {
                col.err(
                    format!("{path}.atoms"),
                    "too_many_atoms",
                    format!("ViewSpec declares {} atoms; maximum is {MAX_VIEW_ATOMS}", atoms.len()),
                    None,
                );
            }
            for (idx, aval) in atoms.iter().enumerate() {
                let ap = format!("{path}.atoms[{idx}]");
                let Some(atom) = aval.as_object() else {
                    col.err(&ap, "invalid_type", "atom must be an object", None);
                    continue;
                };
                validate_view_atom(
                    atom,
                    &ap,
                    AtomScanCtx {
                        sources: &source_names,
                        params: &param_names,
                        action_doors: &action_doors,
                        one_way_actions: &one_way_actions,
                        gated_one_way: &mut gated_one_way,
                        kpis_by_region: &mut kpis_by_region,
                        primary_btns_by_region: &mut primary_btns_by_region,
                        primary_focal_count: &mut primary_focal_count,
                        seen_atom_ids: &mut seen_atom_ids,
                    },
                    col,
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

fn validate_confirm_object(val: Option<&Value>, path: &str, col: &mut Collector) {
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
}

struct AtomScanCtx<'a> {
    sources: &'a BTreeSet<String>,
    params: &'a BTreeSet<String>,
    action_doors: &'a BTreeMap<String, String>,
    one_way_actions: &'a BTreeSet<String>,
    gated_one_way: &'a mut BTreeSet<String>,
    kpis_by_region: &'a mut BTreeMap<String, usize>,
    primary_btns_by_region: &'a mut BTreeMap<String, usize>,
    primary_focal_count: &'a mut usize,
    seen_atom_ids: &'a mut BTreeSet<String>,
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

fn validate_view_atom(
    atom: &Map<String, Value>,
    ap: &str,
    ctx: AtomScanCtx<'_>,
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
                        &["param", "label", "options", "from_source_field"],
                        &["param", "label"],
                        &fp,
                        col,
                    );
                    if !fm.get("param").and_then(Value::as_str).is_some_and(|s| ctx.params.contains(s)) {
                        col.err(format!("{fp}.param"), "unknown_param", "unknown filter param", None);
                    }
                    require_non_empty_str(fm, "label", &fp, "empty_field", col);
                    if let Some(fsf) = fm.get("from_source_field").filter(|v| !v.is_null()) {
                        check_binding_path(Some(fsf), &format!("{fp}.from_source_field"), ctx.params, col);
                    }
                }
            }
        }
        "text" => {
            check_exact_keys(
                atom,
                &["kind", "id", "region", "variant", "template", "title", "tone"],
                &["kind", "variant", "template"],
                ap,
                col,
            );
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
        _ => col.err(
            format!("{ap}.kind"),
            "schema_error",
            format!("unknown ViewAtom kind '{kind}'"),
            None,
        ),
    }
}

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
            format!(
                "UiDocument {byte_len} B exceeds '{}' mode cap {} B",
                mode.as_str(),
                limits.max_bytes
            ),
            None,
        );
    }
    scan_tree(doc, path, 0, 48, false, false, col);
    check_exact_keys(
        obj,
        &[
            "schemaVersion",
            "id",
            "title",
            "capabilities",
            "queries",
            "form",
            "params",
            "commands",
            "root",
            "nodes",
        ],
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
    if let Some(caps_val) = obj.get("capabilities").filter(|v| !v.is_null()) {
        match serde_json::from_value::<ViewCapabilityManifest>(caps_val.clone()) {
            Ok(mf) => {
                meta.tainted = validate_capability_manifest(
                    &mf,
                    &format!("{path}.capabilities"),
                    meta.tainted,
                    sandboxed,
                    col,
                );
            }
            Err(e) => col.err(
                format!("{path}.capabilities"),
                "invalid_type",
                format!("invalid capabilities: {e}"),
                None,
            ),
        }
    }
    if let Some(queries_val) = obj.get("queries") {
        match queries_val.as_object() {
            Some(qmap) => {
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
                    }
                    if let Some(qm) = qval.as_object() {
                        if let Some(sid) = qm.get("store_id").or_else(|| qm.get("storeId")).filter(|v| !v.is_null()) {
                            match sid.as_str() {
                                Some(s) if is_valid_ident(s) => {
                                    meta.store_ids.insert(s.to_string());
                                }
                                _ => col.err(format!("{qp}.store_id"), "invalid_identifier", "invalid query store_id", None),
                            }
                        } else {
                            meta.store_ids.insert("primary".into());
                        }
                        if let Some(read) = qm.get("read") {
                            validate_store_read(read, &format!("{qp}.read"), false, col);
                        } else if matches!(
                            qm.get("kind").and_then(Value::as_str),
                            Some("nodes" | "table" | "events" | "node_tag_entries")
                        ) {
                            check_bounded_limit(qm.get("limit"), &format!("{qp}.limit"), MAX_QUERY_LIMIT, col);
                        }
                    } else {
                        col.err(&qp, "invalid_type", "query definition must be an object", None);
                    }
                }
            }
            None => col.err(format!("{path}.queries"), "invalid_type", "'queries' must be an object", None),
        }
    }
    if let Some(cmds_val) = obj.get("commands") {
        validate_doc_commands(cmds_val, path, &mut meta, col);
    }

    let mut graph = DocGraphCtx {
        mode,
        limits: &limits,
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
            None => col.err(
                format!("{path}.nodes"),
                "E_INVALID_DOC",
                "'nodes' must be an array",
                None,
            ),
        }
    }
    let root_id = match obj.get("root") {
        Some(Value::String(rid)) => Some(rid.clone()),
        Some(root @ Value::Object(rm)) => {
            register_doc_node(root, &format!("{path}.root"), 1, &mut graph, col);
            rm.get("id").and_then(Value::as_str).map(str::to_string)
        }
        Some(_) => {
            col.err(
                format!("{path}.root"),
                "E_INVALID_DOC",
                "root must be a node object or root node id string",
                None,
            );
            None
        }
        None => None,
    };
    if let Some(ref rid) = root_id {
        if !graph.nodes.contains_key(rid) {
            col.err(
                format!("{path}.root"),
                "E_DANGLING_CHILD",
                format!("missing root node '{rid}'"),
                None,
            );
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

fn validate_doc_commands(
    cmds_val: &Value,
    path: &str,
    meta: &mut SpecValidationMeta,
    col: &mut Collector,
) {
    let Some(arr) = cmds_val.as_array() else {
        col.err(
            format!("{path}.commands"),
            "E_INVALID_DOC",
            "'commands' must be an array",
            None,
        );
        return;
    };
    let mut seen_cmds = BTreeSet::new();
    for (ci, cval) in arr.iter().enumerate() {
        let cp = format!("{path}.commands[{ci}]");
        let Some(cm) = cval.as_object() else {
            col.err(&cp, "E_INVALID_DOC", "command must be an object", None);
            continue;
        };
        check_exact_keys(
            cm,
            &[
                "id",
                "title",
                "description",
                "door",
                "capabilities",
                "argsSchema",
                "op",
                "confirm",
            ],
            &["id", "title", "description", "door", "capabilities", "op"],
            &cp,
            col,
        );
        let cid = cm.get("id").and_then(Value::as_str).unwrap_or("");
        if !is_valid_command_id(cid) {
            col.err(
                format!("{cp}.id"),
                "E_INVALID_DOC",
                format!("invalid command id '{cid}'"),
                None,
            );
        } else if !seen_cmds.insert(cid.to_string()) {
            col.err(
                format!("{cp}.id"),
                "E_DUPLICATE_ID",
                format!("duplicate command id '{cid}'"),
                None,
            );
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
            _ => col.err(
                format!("{cp}.description"),
                "empty_field",
                "command description is required",
                None,
            ),
        }
        if let Some(schema) = cm.get("argsSchema") {
            if !schema.is_object() {
                col.err(
                    format!("{cp}.argsSchema"),
                    "E_INVALID_DOC",
                    "command argsSchema must be an object",
                    None,
                );
            }
        }
        let door = cm.get("door").and_then(Value::as_str).unwrap_or("");
        if !matches!(door, "read" | "two-way" | "one-way") {
            col.err(
                format!("{cp}.door"),
                "E_INVALID_DOC",
                format!(
                    "UiDocument command door '{door}' must be kebab-case: 'read', 'two-way', or 'one-way'"
                ),
                None,
            );
        } else if door != "read" {
            meta.has_write_actions = true;
            if meta.tainted {
                col.err(
                    format!("{cp}.door"),
                    ERR_TAINT_BLOCKED,
                    format!(
                        "command '{cid}' with door '{door}' is blocked on tainted / Ring 3b UiDocument"
                    ),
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
                        col.err(
                            format!("{cp}.capabilities"),
                            ERR_CAPABILITY_DENIED,
                            format!("disallowed capability '{cap}' on '{cid}'"),
                            None,
                        );
                    } else if meta.tainted && !is_taint_safe_ui_capability(cap) {
                        col.err(
                            format!("{cp}.capabilities"),
                            ERR_TAINT_BLOCKED,
                            format!("capability '{cap}' blocked on tainted command '{cid}'"),
                            None,
                        );
                    }
                }
            }
            _ => col.err(
                format!("{cp}.capabilities"),
                "E_INVALID_DOC",
                "command capabilities must be a string array",
                None,
            ),
        }
        match cm.get("op").and_then(Value::as_object) {
            Some(op) if !op.is_empty() => {
                if let Some(call_val) = op.get("call") {
                    let call_obj = call_val.as_object();
                    let method = call_obj
                        .and_then(|c| c.get("method"))
                        .and_then(Value::as_str)
                        .filter(|m| !m.trim().is_empty());
                    if op.len() != 1 || method.is_none() {
                        col.err(
                            format!("{cp}.op.call"),
                            "E_INVALID_DOC",
                            "op.call must be sole key with non-empty 'method'",
                            None,
                        );
                    } else if let Some(method) = method {
                        let want = format!("plugin.action:{method}");
                        if meta.tainted {
                            col.err(
                                format!("{cp}.op.call"),
                                ERR_TAINT_BLOCKED,
                                format!("op.call is blocked on tainted command '{cid}'"),
                                None,
                            );
                        }
                        if !is_valid_ui_capability(&want)
                            || want.ends_with(":*")
                            || !ccaps.contains(&want.as_str())
                        {
                            col.err(
                                format!("{cp}.capabilities"),
                                ERR_CAPABILITY_DENIED,
                                format!("command '{cid}' missing '{want}'"),
                                None,
                            );
                        }
                    }
                }
            }
            _ => col.err(
                format!("{cp}.op"),
                "E_INVALID_DOC",
                "command op must be a non-empty object",
                None,
            ),
        }
        if door == "one-way" {
            meta.has_one_way_actions = true;
            let cpath = format!("{cp}.confirm");
            match cm.get("confirm").and_then(Value::as_object) {
                Some(cfm) => {
                    require_non_empty_str(cfm, "title", &cpath, "empty_field", col);
                    require_non_empty_str(cfm, "summary", &cpath, "empty_field", col);
                }
                None => col.err(
                    cpath,
                    "missing_confirm",
                    format!("one-way command '{cid}' must declare confirm intent ({{ title, summary }})"),
                    None,
                ),
            }
        } else if let Some(cfm) = cm.get("confirm") {
            if !cfm.is_object() {
                col.err(
                    format!("{cp}.confirm"),
                    "E_INVALID_DOC",
                    "command confirm must be an object",
                    None,
                );
            }
        }
    }
}

struct DocGraphCtx<'a> {
    mode: MountMode,
    limits: &'a ModeLimits,
    nodes: BTreeMap<String, &'a Map<String, Value>>,
    tmpl_depths: BTreeMap<String, usize>,
    visiting: BTreeSet<String>,
    memo: BTreeMap<String, usize>,
}

fn validate_doc_node_common(
    node: &Map<String, Value>,
    npath: &str,
    tmpl_depth: usize,
    mode: MountMode,
    limits: &ModeLimits,
    col: &mut Collector,
) -> usize {
    check_exact_keys(
        node,
        &[
            "id", "tag", "slot", "props", "bind", "on", "when", "skeleton", "each", "children",
            "childIds",
        ],
        &["id", "tag"],
        npath,
        col,
    );
    if !node
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(is_valid_doc_node_id)
    {
        let raw = node.get("id").and_then(Value::as_str).unwrap_or("");
        col.err(
            format!("{npath}.id"),
            "E_INVALID_DOC",
            format!("invalid node id '{raw}'"),
            None,
        );
    }
    let has_children = node.get("children").is_some_and(|v| !v.is_null());
    let has_child_ids = node.get("childIds").is_some_and(|v| !v.is_null());
    if has_children && has_child_ids {
        col.err(
            npath,
            "E_INVALID_DOC",
            "node cannot specify both 'children' and 'childIds'",
            None,
        );
    }
    if let Some(children) = node.get("children").filter(|v| !v.is_null()) {
        if !children.is_array() {
            col.err(
                format!("{npath}.children"),
                "E_INVALID_DOC",
                "children must be an array",
                None,
            );
        }
    }
    if let Some(cids) = node.get("childIds").filter(|v| !v.is_null()) {
        match cids.as_array() {
            Some(arr)
                if arr
                    .iter()
                    .all(|v| v.as_str().is_some_and(is_valid_doc_node_id)) => {}
            _ => col.err(
                format!("{npath}.childIds"),
                "E_INVALID_DOC",
                "childIds must be an array of valid node id strings",
                None,
            ),
        }
    }
    if let Some(slot) = node.get("slot").filter(|v| !v.is_null()) {
        if slot.as_str().is_none_or(is_proto_segment) {
            col.err(
                format!("{npath}.slot"),
                "E_INVALID_DOC",
                "slot must be a non-prototype string",
                None,
            );
        }
    }
    let tag = node.get("tag").and_then(Value::as_str).unwrap_or("");
    if limits.denied_tags.contains(&tag) || !KNOWN_IMP_TAGS.contains(&tag) {
        col.err(
            format!("{npath}.tag"),
            "E_DISALLOWED_TAG",
            format!("tag '{tag}' is disallowed or unknown in '{}' mode", mode.as_str()),
            None,
        );
    }
    let props = match node.get("props") {
        None => None,
        Some(Value::Object(pm)) => {
            for pk in pm.keys() {
                if !is_valid_doc_prop_key(pk) {
                    col.err(
                        format!("{npath}.props.{pk}"),
                        "E_INVALID_DOC",
                        format!("disallowed prop key '{pk}'"),
                        None,
                    );
                }
            }
            Some(pm)
        }
        Some(_) => {
            col.err(
                format!("{npath}.props"),
                "E_INVALID_DOC",
                "props must be an object",
                None,
            );
            None
        }
    };
    match tag {
        "imp-kpi" => {
            if !has_non_empty_doc_prop(props, "label") {
                col.err(
                    format!("{npath}.props.label"),
                    "empty_field",
                    "<imp-kpi> requires non-empty label",
                    None,
                );
            }
            if !has_non_empty_doc_prop(props, "unit") {
                col.err(
                    format!("{npath}.props.unit"),
                    "missing_unit",
                    "<imp-kpi> requires explicit unit",
                    None,
                );
            }
        }
        "imp-plot" => {
            if !has_non_empty_doc_prop(props, "title") {
                col.err(
                    format!("{npath}.props.title"),
                    "empty_field",
                    "<imp-plot> requires non-empty title",
                    None,
                );
            }
        }
        "imp-table"
            if !has_non_empty_doc_prop(props, "empty-label")
                && !has_non_empty_doc_prop(props, "emptyLabel") =>
        {
            col.err(
                format!("{npath}.props.emptyLabel"),
                "missing_empty_label",
                "<imp-table> requires empty-label/emptyLabel",
                None,
            );
        }
        _ => {}
    }
    if let Some(bind) = node.get("bind").filter(|v| !v.is_null()) {
        let valid = bind.as_object().is_some_and(|b| {
            matches!(
                b.get("scope").and_then(Value::as_str),
                Some("form" | "param" | "local")
            ) && b
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(|k| !k.trim().is_empty())
        });
        if !valid {
            col.err(
                format!("{npath}.bind"),
                "E_INVALID_BINDING",
                "bind requires scope in form|param|local and non-empty key",
                None,
            );
        }
    }
    if let Some(on_val) = node.get("on").filter(|v| !v.is_null()) {
        if !on_val.is_object() {
            col.err(
                format!("{npath}.on"),
                "E_INVALID_BINDING",
                "on must be an object",
                None,
            );
        }
    }
    if let Some(each) = node.get("each").filter(|v| !v.is_null()) {
        match each
            .as_object()
            .filter(|e| e.contains_key("source"))
            .and_then(|e| e.get("template").and_then(Value::as_object))
        {
            Some(tmpl) => {
                return measure_doc_template(
                    tmpl,
                    &format!("{npath}.each.template"),
                    tmpl_depth + 1,
                    mode,
                    limits,
                    col,
                )
                .saturating_sub(tmpl_depth);
            }
            None => col.err(
                format!("{npath}.each"),
                "E_INVALID_BINDING",
                "each requires source and template node",
                None,
            ),
        }
    }
    0
}

fn measure_doc_template(
    tmpl: &Map<String, Value>,
    tpath: &str,
    depth: usize,
    mode: MountMode,
    limits: &ModeLimits,
    col: &mut Collector,
) -> usize {
    if depth > limits.max_depth {
        col.err(
            tpath,
            "E_MAX_DEPTH",
            format!("template exceeds '{}' max depth {}", mode.as_str(), limits.max_depth),
            None,
        );
        return depth;
    }
    let sub_extra = validate_doc_node_common(tmpl, tpath, depth, mode, limits, col);
    let mut best = depth + sub_extra;
    if let Some(children) = tmpl.get("children").and_then(Value::as_array) {
        for (ci, ch) in children.iter().enumerate() {
            if let Some(cm) = ch.as_object() {
                best = best.max(measure_doc_template(
                    cm,
                    &format!("{tpath}.children[{ci}]"),
                    depth + 1,
                    mode,
                    limits,
                    col,
                ));
            } else {
                col.err(
                    format!("{tpath}.children[{ci}]"),
                    "E_INVALID_DOC",
                    "node must be an object",
                    None,
                );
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
        col.err(
            npath,
            "E_MAX_DEPTH",
            format!(
                "node depth exceeds '{}' max depth {}",
                graph.mode.as_str(),
                graph.limits.max_depth
            ),
            None,
        );
        return;
    }
    let Some(node) = node_val.as_object() else {
        col.err(npath, "E_INVALID_DOC", "node must be an object", None);
        return;
    };
    let extra = validate_doc_node_common(node, npath, 0, graph.mode, graph.limits, col);
    let nid_opt = node.get("id").and_then(Value::as_str);
    if let Some(nid) = nid_opt {
        if graph.nodes.contains_key(nid) {
            col.err(
                format!("{npath}.id"),
                "E_DUPLICATE_ID",
                format!("duplicate node id '{nid}'"),
                None,
            );
            return;
        }
        if graph.nodes.len() + 1 > graph.limits.max_nodes {
            col.err(
                npath,
                "E_MAX_NODES",
                format!(
                    "node count exceeds '{}' cap {}",
                    graph.mode.as_str(),
                    graph.limits.max_nodes
                ),
                None,
            );
            return;
        }
        graph.nodes.insert(nid.to_string(), node);
        graph.tmpl_depths.insert(nid.to_string(), extra);
    }
    if let Some(children) = node.get("children").and_then(Value::as_array) {
        let kpi_children = children
            .iter()
            .filter(|ch| ch.get("tag").and_then(Value::as_str) == Some("imp-kpi"))
            .count();
        if kpi_children > MAX_KPIS_PER_STRIP {
            col.err(
                format!("{npath}.children"),
                "kpi_strip_overflow",
                format!(
                    "container '{}' has {kpi_children} <imp-kpi> children; maximum is {MAX_KPIS_PER_STRIP}",
                    nid_opt.unwrap_or("")
                ),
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
        col.err(
            format!("{path}.root"),
            "E_CYCLE",
            format!("cycle detected at node '{nid}'"),
            None,
        );
        return;
    }
    let extra = graph.tmpl_depths.get(nid).copied().unwrap_or(0);
    if depth + extra > graph.limits.max_depth {
        col.err(
            format!("{path}.root"),
            "E_MAX_DEPTH",
            format!(
                "node '{nid}' exceeds '{}' max depth {}",
                graph.mode.as_str(),
                graph.limits.max_depth
            ),
            None,
        );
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
        let ids: Vec<String> = arr
            .iter()
            .filter_map(|c| c.as_str().map(str::to_string))
            .collect();
        let kpi_c = ids
            .iter()
            .filter(|cid| {
                graph
                    .nodes
                    .get(cid.as_str())
                    .and_then(|n| n.get("tag"))
                    .and_then(Value::as_str)
                    == Some("imp-kpi")
            })
            .count();
        if kpi_c > MAX_KPIS_PER_STRIP {
            col.err(
                path,
                "kpi_strip_overflow",
                format!(
                    "container '{nid}' has {kpi_c} <imp-kpi> children; maximum is {MAX_KPIS_PER_STRIP}"
                ),
                None,
            );
        }
        ids
    } else if let Some(arr) = node.get("children").and_then(Value::as_array) {
        arr.iter()
            .filter_map(|ch| ch.get("id").and_then(Value::as_str).map(str::to_string))
            .collect()
    } else {
        Vec::new()
    };
    graph.visiting.insert(nid.to_string());
    for cid in &cids {
        if !graph.nodes.contains_key(cid) {
            col.err(
                path,
                "E_DANGLING_CHILD",
                format!("node '{nid}' references missing child '{cid}'"),
                None,
            );
        } else {
            walk_doc_dag(cid, depth + 1, path, graph, col);
        }
    }
    graph.visiting.remove(nid);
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


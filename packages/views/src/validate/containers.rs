//! Multi-source capability checks, duplicate-key JSON parsing, and recursive
//! container-atom (`section`, `tabs`, `action_bar`) validation for `imp.view@1`.

use super::spec::{validate_confirm_object, validate_view_atom, AtomScanCtx};
use super::{
    check_exact_keys, is_proto_segment, is_valid_ident, is_valid_ui_capability,
    require_non_empty_str, Collector, MAX_ACTION_BAR_ITEMS, MAX_SECTION_COLUMNS,
    MAX_SECTION_NESTING_DEPTH, MAX_VIEW_DEPTH, MAX_VIEW_TABS,
};
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::collections::BTreeSet;
use std::fmt;

struct NoDupSeed<'a> {
    path: &'a str,
    depth: usize,
}

impl<'de> DeserializeSeed<'de> for NoDupSeed<'_> {
    type Value = Value;
    fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for NoDupSeed<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON without duplicate keys")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> { Ok(Value::Bool(v)) }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> { Ok(Value::Number(v.into())) }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> { Ok(Value::Number(v.into())) }
    fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Value, E> {
        Number::from_f64(v).map(Value::Number).ok_or_else(|| E::custom("non-finite number"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> { Ok(Value::String(v.to_owned())) }
    fn visit_string<E>(self, v: String) -> Result<Value, E> { Ok(Value::String(v)) }
    fn visit_none<E>(self) -> Result<Value, E> { Ok(Value::Null) }
    fn visit_unit<E>(self) -> Result<Value, E> { Ok(Value::Null) }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        if self.depth > 64 {
            return Err(serde::de::Error::custom("JSON nesting depth exceeded"));
        }
        let mut out = Vec::new();
        let mut idx = 0usize;
        while let Some(v) = {
            let p = format!("{}[{idx}]", self.path);
            seq.next_element_seed(NoDupSeed { path: &p, depth: self.depth + 1 })?
        } {
            out.push(v);
            idx += 1;
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        if self.depth > 64 {
            return Err(serde::de::Error::custom("JSON nesting depth exceeded"));
        }
        let mut out = Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if out.contains_key(&k) {
                let code = if self.path == "$.sources" || self.path == "$.spec.sources" {
                    "duplicate_source"
                } else {
                    "duplicate_key"
                };
                return Err(serde::de::Error::custom(format!("{code}: {}.{k}", self.path)));
            }
            let p = format!("{}.{k}", self.path);
            let v = map.next_value_seed(NoDupSeed { path: &p, depth: self.depth + 1 })?;
            out.insert(k, v);
        }
        Ok(Value::Object(out))
    }
}

/// Parses raw JSON text while rejecting duplicate keys (including duplicate `$.sources` entries).
pub fn parse_json_strict_no_dups(raw: &str) -> Result<Value, String> {
    let mut de = serde_json::Deserializer::from_str(raw);
    NoDupSeed { path: "$", depth: 0 }
        .deserialize(&mut de)
        .and_then(|v| de.end().map(|()| v))
        .map_err(|e| e.to_string())
}

pub(super) fn is_scoped_state_read_cap(raw: &str) -> bool {
    let c = raw.trim();
    let Some(scope) = c.strip_prefix("state.read:") else {
        return false;
    };
    !scope.is_empty()
        && scope != "*"
        && !c.ends_with(":*")
        && !scope.contains("..")
        && !scope.split(['.', '/', ':']).any(is_proto_segment)
        && is_valid_ui_capability(c)
}

fn collect_read_scopes(read: &Value, out: &mut BTreeSet<String>) {
    let Some(obj) = read.as_object() else { return };
    if let Some(n) = obj.get("Nodes").and_then(Value::as_object) {
        for key in ["tags", "any_tags"] {
            if let Some(arr) = n.get(key).and_then(Value::as_array) {
                for t in arr.iter().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(t.to_string());
                }
            }
        }
    } else if let Some(n) = obj.get("NodeTagEntries").and_then(Value::as_object) {
        if let Some(t) = n.get("tag").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            out.insert(t.to_string());
        }
    } else if let Some(t) = obj
        .get("TableQuery")
        .or_else(|| obj.get("TableGet"))
        .and_then(|v| v.get("table"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert(t.to_string());
    } else if obj.contains_key("EventsSince") {
        out.insert("events".to_string());
    } else if obj.contains_key("Edges") {
        out.insert("edges".to_string());
    } else if let Some(reads) = read.pointer("/Snapshot/reads").and_then(Value::as_array) {
        for sub in reads {
            if sub.get("Snapshot").is_none() {
                collect_read_scopes(sub, out);
            }
        }
    }
}

pub(super) fn validate_source_capability(
    sname: &str,
    sdef: &Map<String, Value>,
    declared_caps: &BTreeSet<String>,
    multi_source: bool,
    sp: &str,
    col: &mut Collector,
) {
    let cap_opt = sdef.get("capability").filter(|v| !v.is_null());
    if let Some(cv) = cap_opt {
        match cv.as_str().map(str::trim) {
            Some(c) if is_scoped_state_read_cap(c) => {
                if !declared_caps.contains(c) {
                    col.err(
                        format!("{sp}.capability"),
                        "missing_source_capability",
                        format!("source '{sname}' capability '{c}' must also be listed in $.capabilities"),
                        None,
                    );
                }
            }
            _ => col.err(
                format!("{sp}.capability"),
                "invalid_source_capability",
                format!("source '{sname}' capability must be a concrete 'state.read:<scope>'"),
                None,
            ),
        }
    }
    if !multi_source {
        return;
    }
    let mut scopes = BTreeSet::new();
    if let Some(r) = sdef.get("read").filter(|v| !v.is_null()) {
        collect_read_scopes(r, &mut scopes);
    } else if let Some(rpc) = sdef.get("rpc").and_then(Value::as_object) {
        if let Some(ep) = rpc.get("endpoint").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(seg) = ep.strip_prefix("/api/").and_then(|r| r.split('/').next()).filter(|s| !s.is_empty()) {
                scopes.insert(seg.to_string());
            }
        } else if let Some(pl) = rpc.get("plugin").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            scopes.insert(pl.to_string());
        }
    }
    if scopes.is_empty() {
        if cap_opt.is_none() {
            col.err(
                format!("{sp}.capability"),
                "missing_source_capability",
                format!("multi-source '{sname}' requires an explicit 'state.read:<scope>' capability"),
                None,
            );
        }
        return;
    }
    for scope in scopes {
        let req = format!("state.read:{scope}");
        if !is_scoped_state_read_cap(&req) || !declared_caps.contains(&req) {
            col.err(
                format!("{sp}.capability"),
                "missing_source_capability",
                format!("multi-source '{sname}' requires '{req}' in $.capabilities"),
                None,
            );
        }
    }
}

pub(super) fn validate_atom_list(
    atoms: &[Value],
    prefix: &str,
    ctx: &mut AtomScanCtx<'_>,
    col: &mut Collector,
) {
    if ctx.depth > MAX_VIEW_DEPTH {
        col.err(
            prefix,
            "depth_exceeded",
            format!("ViewSpec atom nesting depth {} exceeds maximum {MAX_VIEW_DEPTH}", ctx.depth),
            None,
        );
        return;
    }
    for (idx, aval) in atoms.iter().enumerate() {
        let ap = format!("{prefix}[{idx}]");
        *ctx.total_atoms += 1;
        let Some(atom) = aval.as_object() else {
            col.err(&ap, "invalid_type", "atom must be an object", None);
            continue;
        };
        validate_view_atom(atom, &ap, ctx, col);
    }
}

pub(super) fn validate_container_atom(
    kind: &str,
    atom: &Map<String, Value>,
    ap: &str,
    reg_key: &str,
    ctx: &mut AtomScanCtx<'_>,
    col: &mut Collector,
) -> bool {
    match kind {
        "section" => {
            check_exact_keys(
                atom,
                &["kind", "id", "region", "title", "open", "layout", "columns", "atoms"],
                &["kind", "title", "atoms"],
                ap,
                col,
            );
            require_non_empty_str(atom, "title", ap, "empty_field", col);
            if let Some(ov) = atom.get("open") {
                if !ov.is_boolean() {
                    col.err(format!("{ap}.open"), "invalid_type", "'open' must be a boolean", None);
                }
            }
            if let Some(lv) = atom.get("layout") {
                if !lv.as_str().is_some_and(|l| matches!(l, "stack" | "grid")) {
                    col.err(format!("{ap}.layout"), "invalid_layout", "section layout must be 'stack' or 'grid'", None);
                }
            }
            if let Some(cv) = atom.get("columns").filter(|v| !v.is_null()) {
                match cv.as_u64() {
                    Some(n) if (1..=u64::from(MAX_SECTION_COLUMNS)).contains(&n) => {}
                    _ => col.err(
                        format!("{ap}.columns"),
                        "invalid_columns",
                        format!("section columns must be in 1..={MAX_SECTION_COLUMNS}"),
                        None,
                    ),
                }
            }
            let next_sec = ctx.section_depth + 1;
            if next_sec > MAX_SECTION_NESTING_DEPTH {
                col.err(
                    ap,
                    "nested_section_depth",
                    format!("section nesting depth {next_sec} exceeds maximum {MAX_SECTION_NESTING_DEPTH}"),
                    None,
                );
            }
            match atom.get("atoms").and_then(Value::as_array) {
                Some(kids) if !kids.is_empty() => {
                    let (pd, ps) = (ctx.depth, ctx.section_depth);
                    ctx.depth = pd + 1;
                    ctx.section_depth = next_sec;
                    validate_atom_list(kids, &format!("{ap}.atoms"), ctx, col);
                    ctx.depth = pd;
                    ctx.section_depth = ps;
                }
                _ => col.err(format!("{ap}.atoms"), "empty_atoms", "section must contain at least 1 atom", None),
            }
            true
        }
        "tabs" => {
            check_exact_keys(
                atom,
                &["kind", "id", "region", "param", "default_tab", "tabs"],
                &["kind", "tabs"],
                ap,
                col,
            );
            if let Some(pv) = atom.get("param").filter(|v| !v.is_null()) {
                if !pv.as_str().is_some_and(|s| ctx.params.contains(s)) {
                    col.err(format!("{ap}.param"), "unknown_param", "unknown tabs param", None);
                }
            }
            let mut seen = BTreeSet::new();
            match atom.get("tabs").and_then(Value::as_array) {
                Some(tabs) if !tabs.is_empty() => {
                    if tabs.len() > MAX_VIEW_TABS {
                        col.err(
                            format!("{ap}.tabs"),
                            "too_many_tabs",
                            format!("tabs atom declares {} tabs; maximum is {MAX_VIEW_TABS}", tabs.len()),
                            None,
                        );
                    }
                    let base_focal = *ctx.primary_focal_count;
                    let mut max_tab_focal = 0usize;
                    for (ti, tv) in tabs.iter().enumerate() {
                        let tp = format!("{ap}.tabs[{ti}]");
                        let Some(tm) = tv.as_object() else {
                            col.err(&tp, "invalid_type", "tab must be an object", None);
                            continue;
                        };
                        check_exact_keys(tm, &["id", "label", "atoms"], &["id", "label", "atoms"], &tp, col);
                        let tid = match tm.get("id").and_then(Value::as_str) {
                            Some(id) if is_valid_ident(id) => {
                                if !seen.insert(id.to_string()) {
                                    col.err(format!("{tp}.id"), "duplicate_tab", format!("duplicate tab id '{id}'"), None);
                                }
                                id.to_string()
                            }
                            _ => {
                                col.err(format!("{tp}.id"), "invalid_identifier", "invalid tab id", None);
                                format!("tab_{ti}")
                            }
                        };
                        require_non_empty_str(tm, "label", &tp, "empty_field", col);
                        match tm.get("atoms").and_then(Value::as_array) {
                            Some(kids) if !kids.is_empty() => {
                                let (pd, pscope) = (ctx.depth, ctx.region_scope.clone());
                                ctx.depth = pd + 1;
                                ctx.region_scope = format!("{reg_key}:tab:{tid}");
                                *ctx.primary_focal_count = 0;
                                validate_atom_list(kids, &format!("{tp}.atoms"), ctx, col);
                                max_tab_focal = max_tab_focal.max(*ctx.primary_focal_count);
                                ctx.depth = pd;
                                ctx.region_scope = pscope;
                            }
                            _ => col.err(format!("{tp}.atoms"), "empty_atoms", "tab must contain at least 1 atom", None),
                        }
                    }
                    *ctx.primary_focal_count = base_focal + max_tab_focal;
                }
                _ => col.err(format!("{ap}.tabs"), "empty_tabs", "tabs atom must declare at least 1 tab", None),
            }
            if let Some(dt) = atom.get("default_tab").filter(|v| !v.is_null()) {
                if !dt.as_str().is_some_and(|s| seen.contains(s)) {
                    col.err(format!("{ap}.default_tab"), "unknown_tab", "default_tab does not match any tab id", None);
                }
            }
            true
        }
        "action_bar" => {
            check_exact_keys(atom, &["kind", "id", "region", "label", "items"], &["kind", "items"], ap, col);
            if let Some(lv) = atom.get("label").filter(|v| !v.is_null()) {
                if !lv.is_string() {
                    col.err(format!("{ap}.label"), "invalid_type", "'label' must be a string", None);
                }
            }
            match atom.get("items").and_then(Value::as_array) {
                Some(items) if !items.is_empty() => {
                    if items.len() > MAX_ACTION_BAR_ITEMS {
                        col.err(
                            format!("{ap}.items"),
                            "too_many_actions",
                            format!("action_bar declares {} items; maximum is {MAX_ACTION_BAR_ITEMS}", items.len()),
                            None,
                        );
                    }
                    for (ii, iv) in items.iter().enumerate() {
                        let ip = format!("{ap}.items[{ii}]");
                        let Some(im) = iv.as_object() else {
                            col.err(&ip, "invalid_type", "action_bar item must be an object", None);
                            continue;
                        };
                        check_exact_keys(
                            im,
                            &["action_id", "label", "args", "variant", "icon", "confirm"],
                            &["action_id"],
                            &ip,
                            col,
                        );
                        if im.get("label").filter(|v| !v.is_null()).is_some() {
                            require_non_empty_str(im, "label", &ip, "empty_field", col);
                        }
                        if let Some(av) = im.get("args").filter(|v| !v.is_null()) {
                            if !av.is_object() {
                                col.err(format!("{ip}.args"), "invalid_type", "'args' must be an object", None);
                            }
                        }
                        let aid = im.get("action_id").and_then(Value::as_str).unwrap_or("");
                        match ctx.action_doors.get(aid).map(String::as_str) {
                            None => col.err(format!("{ip}.action_id"), "unknown_action", format!("unknown action_id '{aid}'"), None),
                            Some("one_way") => {
                                if let Some(cfm) = im.get("confirm").filter(|v| !v.is_null()) {
                                    validate_confirm_object(Some(cfm), &format!("{ip}.confirm"), col);
                                }
                                ctx.gated_one_way.insert(aid.to_string());
                            }
                            Some(_) => {
                                if im.get("confirm").filter(|v| !v.is_null()).is_some() {
                                    col.err(
                                        format!("{ip}.confirm"),
                                        "door_mismatch",
                                        format!("confirm override is only valid on one_way actions ('{aid}')"),
                                        None,
                                    );
                                }
                            }
                        }
                        if im
                            .get("variant")
                            .and_then(Value::as_str)
                            .is_some_and(|v| v.trim().eq_ignore_ascii_case("primary"))
                        {
                            *ctx.primary_btns_by_region.entry(reg_key.to_string()).or_insert(0) += 1;
                        }
                    }
                }
                _ => col.err(format!("{ap}.items"), "empty_actions", "action_bar must declare at least 1 item", None),
            }
            true
        }
        _ => false,
    }
}

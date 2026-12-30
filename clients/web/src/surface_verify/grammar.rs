//! Multi-source `ViewSpec` duplicate-key JSON parsing, bounded query/capability checks,
//! and recursive container-atom (`section`, `tabs`, `action_bar`) validation.

use super::{
    check_path_field, is_valid_ui_capability, require_non_empty, require_source,
    validate_collection_atom, validate_control_atom, validate_detail_and_metric_atom, ConfirmSpec,
    DoorClass, RpcSourceSpec, StoreReadFilter, VerifyDiagnostic, ViewAtom, ViewSpec,
    MAX_ACTION_BAR_ITEMS, MAX_SECTION_COLUMNS, MAX_SECTION_NESTING_DEPTH, MAX_VIEW_ATOMS,
    MAX_VIEW_DEPTH, MAX_VIEW_QUERY_LIMIT, MAX_VIEW_TABS,
};
use impromptu_core::pkg::is_proto_segment;
use impromptu_core::state::{validate_store_identifier as validate_identifier, StoreRead};
use serde::de::{DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::collections::BTreeSet;
use std::fmt;

struct StrictJsonSeed<'a> {
    path: &'a str,
    depth: usize,
    dups: &'a mut Vec<(String, String)>,
}

impl<'de> DeserializeSeed<'de> for StrictJsonSeed<'_> {
    type Value = Value;

    fn deserialize<D: serde::Deserializer<'de>>(self, de: D) -> Result<Value, D::Error> {
        de.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for StrictJsonSeed<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value without duplicate object keys")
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
            let child = format!("{}[{idx}]", self.path);
            seq.next_element_seed(StrictJsonSeed {
                path: &child,
                depth: self.depth + 1,
                dups: self.dups,
            })?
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
        while let Some(key) = map.next_key::<String>()? {
            let child = format!("{}.{key}", self.path);
            if out.contains_key(&key) {
                self.dups.push((self.path.to_string(), key.clone()));
            }
            let val = map.next_value_seed(StrictJsonSeed {
                path: &child,
                depth: self.depth + 1,
                dups: self.dups,
            })?;
            out.insert(key, val);
        }
        Ok(Value::Object(out))
    }
}

/// Parses raw JSON while rejecting duplicate object keys (emitting `duplicate_source`
/// for duplicate entries under `$.sources` or `$.spec.sources`).
pub fn parse_json_no_duplicate_keys(raw_json: &str) -> Result<Value, Vec<VerifyDiagnostic>> {
    let mut dups = Vec::new();
    let mut de = serde_json::Deserializer::from_str(raw_json);
    let val = StrictJsonSeed { path: "$", depth: 0, dups: &mut dups }
        .deserialize(&mut de)
        .and_then(|v| de.end().map(|()| v))
        .map_err(|e| {
            vec![VerifyDiagnostic::new(
                "$",
                "invalid_json",
                format!("malformed ViewSpec JSON: {e}"),
                None,
            )]
        })?;
    if !dups.is_empty() {
        return Err(dups
            .into_iter()
            .map(|(parent, key)| {
                let is_src = parent == "$.sources" || parent == "$.spec.sources";
                VerifyDiagnostic::new(
                    format!("{parent}.{key}"),
                    if is_src { "duplicate_source" } else { "duplicate_key" },
                    if is_src {
                        format!("duplicate source name '{key}'")
                    } else {
                        format!("duplicate JSON key '{key}'")
                    },
                    None,
                )
            })
            .collect());
    }
    Ok(val)
}

/// Returns `true` for a concrete, non-wildcard `state.read:<scope>` capability.
pub fn is_scoped_state_read_cap(raw: &str) -> bool {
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

pub(super) fn check_query_limit(
    limit: Option<usize>,
    required: bool,
    path: &str,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    match limit {
        None if required => diags.push(VerifyDiagnostic::new(
            path,
            "unbounded_query",
            format!("multi-source query must declare an explicit limit in 1..={MAX_VIEW_QUERY_LIMIT}"),
            Some("Add '\"limit\": 100' (maximum 500) to every source in a multi-source ViewSpec."),
        )),
        None => {}
        Some(0) => diags.push(VerifyDiagnostic::new(
            path,
            "limit_out_of_range",
            format!("query limit must be in 1..={MAX_VIEW_QUERY_LIMIT}"),
            None,
        )),
        Some(n) if n > MAX_VIEW_QUERY_LIMIT => diags.push(VerifyDiagnostic::new(
            path,
            "limit_too_large",
            format!("query limit {n} must be <= {MAX_VIEW_QUERY_LIMIT}"),
            None,
        )),
        Some(_) => {}
    }
}

fn collect_read_scopes(read: &StoreRead, out: &mut BTreeSet<String>) {
    match read {
        StoreRead::Nodes { tags, any_tags, .. } => {
            for t in tags.iter().chain(any_tags.iter()).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                out.insert(t.to_string());
            }
        }
        StoreRead::NodeTagEntries { tag, .. } => {
            if let Some(t) = tag.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                out.insert(t.to_string());
            }
        }
        StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => {
            let t = table.trim();
            if !t.is_empty() {
                out.insert(t.to_string());
            }
        }
        StoreRead::EventsSince { .. } | StoreRead::EventsQuery { .. } => {
            out.insert("events".to_string());
        }
        StoreRead::Edges { .. } => {
            out.insert("edges".to_string());
        }
        StoreRead::Snapshot { reads } => {
            for sub in reads {
                if !matches!(sub, StoreRead::Snapshot { .. }) {
                    collect_read_scopes(sub, out);
                }
            }
        }
        StoreRead::Node { .. }
        | StoreRead::TagCounts { .. }
        | StoreRead::HeadSeq
        | StoreRead::AfterCursor
        | StoreRead::SyncMeta => {}
    }
}

fn collect_rpc_scopes(rpc: &RpcSourceSpec, out: &mut BTreeSet<String>) {
    if let Some(ep) = rpc.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(seg) = ep.strip_prefix("/api/").and_then(|r| r.split('/').next()) {
            if !seg.is_empty() {
                out.insert(seg.to_string());
            }
        }
    } else if let Some(pl) = rpc.plugin.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        out.insert(pl.to_string());
    }
}

pub(super) fn validate_source_capability(
    name: &str,
    src: &StoreReadFilter,
    declared_caps: &BTreeSet<&str>,
    multi_source: bool,
    path: &str,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    if let Some(raw_cap) = src.capability.as_deref() {
        let cap = raw_cap.trim();
        if !is_scoped_state_read_cap(cap) {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.capability"),
                "invalid_source_capability",
                format!("source '{name}' capability '{raw_cap}' must be a concrete 'state.read:<scope>'"),
                Some("Use a non-wildcard 'state.read:<scope>' matching the source scope."),
            ));
        } else if !declared_caps.contains(cap) {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.capability"),
                "missing_source_capability",
                format!("source '{name}' capability '{cap}' must also be listed in $.capabilities"),
                None,
            ));
        }
    }
    if !multi_source {
        return;
    }
    let mut scopes = BTreeSet::new();
    if let Some(read) = &src.read {
        collect_read_scopes(read, &mut scopes);
    } else if let Some(rpc) = &src.rpc {
        collect_rpc_scopes(rpc, &mut scopes);
    }
    if scopes.is_empty() {
        if src.capability.is_none() {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.capability"),
                "missing_source_capability",
                format!("multi-source '{name}' requires an explicit 'state.read:<scope>' capability"),
                Some("Set source.capability to 'state.read:<scope>' and list it in $.capabilities."),
            ));
        }
        return;
    }
    for scope in scopes {
        let req = format!("state.read:{scope}");
        if !is_scoped_state_read_cap(&req) || !declared_caps.contains(req.as_str()) {
            diags.push(VerifyDiagnostic::new(
                format!("{path}.capability"),
                "missing_source_capability",
                format!("multi-source '{name}' requires '{req}' in $.capabilities"),
                Some("Declare a concrete 'state.read:<scope>' in $.capabilities for each source."),
            ));
        }
    }
}

pub(super) fn validate_confirm_spec(c: &ConfirmSpec, path: &str, diags: &mut Vec<VerifyDiagnostic>) {
    require_non_empty(&c.title, &format!("{path}.title"), "empty_field", "confirm.title required", diags);
    require_non_empty(&c.summary, &format!("{path}.summary"), "empty_field", "confirm.summary required", diags);
    require_non_empty(&c.blast_radius, &format!("{path}.blast_radius"), "empty_field", "confirm.blast_radius required", diags);
    require_non_empty(&c.confirm_label, &format!("{path}.confirm_label"), "empty_field", "confirm.confirm_label required", diags);
}

pub(super) fn validate_atom_tree(spec: &ViewSpec, diags: &mut Vec<VerifyDiagnostic>) {
    if spec.atoms.is_empty() {
        diags.push(VerifyDiagnostic::new("$.atoms", "empty_atoms", "ViewSpec must contain at least 1 atom", None));
        return;
    }
    let mut total = 0usize;
    walk_atoms(spec, &spec.atoms, "$.atoms", 1, 0, &mut total, diags);
    if total > MAX_VIEW_ATOMS {
        diags.push(VerifyDiagnostic::new(
            "$.atoms",
            "too_many_atoms",
            format!("ViewSpec has {total} atoms; maximum is {MAX_VIEW_ATOMS}"),
            None,
        ));
    }
}

fn walk_atoms(
    spec: &ViewSpec,
    atoms: &[ViewAtom],
    prefix: &str,
    depth: usize,
    section_depth: usize,
    total: &mut usize,
    diags: &mut Vec<VerifyDiagnostic>,
) {
    if depth > MAX_VIEW_DEPTH {
        diags.push(VerifyDiagnostic::new(
            prefix,
            "depth_exceeded",
            format!("ViewSpec atom nesting depth {depth} exceeds maximum {MAX_VIEW_DEPTH}"),
            None,
        ));
        return;
    }
    for (i, atom) in atoms.iter().enumerate() {
        *total += 1;
        let p = format!("{prefix}[{i}]");
        validate_collection_atom(spec, &p, atom, diags);
        validate_detail_and_metric_atom(spec, &p, atom, diags);
        validate_control_atom(spec, &p, atom, diags);
        match atom {
            ViewAtom::Text { source, value_path, .. } => match (source, value_path) {
                (Some(s), Some(vp)) => {
                    require_source(spec, s, &format!("{p}.source"), diags);
                    check_path_field(vp, &format!("{p}.value_path"), diags);
                }
                (Some(_), None) | (None, Some(_)) => diags.push(VerifyDiagnostic::new(
                    &p,
                    "missing_binding",
                    "text atom must specify both 'source' and 'value_path' together",
                    None,
                )),
                (None, None) => {}
            },
            ViewAtom::Section { title, columns, atoms: children, .. } => {
                require_non_empty(title, &format!("{p}.title"), "empty_field", "section title is required", diags);
                if let Some(cols) = columns {
                    if !(1..=MAX_SECTION_COLUMNS).contains(cols) {
                        diags.push(VerifyDiagnostic::new(
                            format!("{p}.columns"),
                            "invalid_columns",
                            format!("section columns must be in 1..={MAX_SECTION_COLUMNS}"),
                            None,
                        ));
                    }
                }
                let next_sec = section_depth + 1;
                if next_sec > MAX_SECTION_NESTING_DEPTH {
                    diags.push(VerifyDiagnostic::new(
                        &p,
                        "nested_section_depth",
                        format!("section nesting depth {next_sec} exceeds maximum {MAX_SECTION_NESTING_DEPTH}"),
                        None,
                    ));
                }
                if children.is_empty() {
                    diags.push(VerifyDiagnostic::new(format!("{p}.atoms"), "empty_atoms", "section must contain at least 1 atom", None));
                } else {
                    walk_atoms(spec, children, &format!("{p}.atoms"), depth + 1, next_sec, total, diags);
                }
            }
            ViewAtom::Tabs { param, default_tab, tabs, .. } => {
                if let Some(pm) = param {
                    if !spec.params.contains_key(pm) {
                        diags.push(VerifyDiagnostic::new(format!("{p}.param"), "unknown_param", format!("unknown tabs param '{pm}'"), None));
                    }
                }
                if tabs.is_empty() || tabs.len() > MAX_VIEW_TABS {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.tabs"),
                        if tabs.is_empty() { "empty_tabs" } else { "too_many_tabs" },
                        format!("tabs atom must declare 1..={MAX_VIEW_TABS} tabs (got {})", tabs.len()),
                        None,
                    ));
                }
                let mut seen = BTreeSet::new();
                for (ti, tab) in tabs.iter().enumerate() {
                    let tp = format!("{p}.tabs[{ti}]");
                    if let Err(e) = validate_identifier("tab", &tab.id) {
                        diags.push(VerifyDiagnostic::new(format!("{tp}.id"), "invalid_identifier", e, None));
                    } else if !seen.insert(tab.id.as_str()) {
                        diags.push(VerifyDiagnostic::new(format!("{tp}.id"), "duplicate_tab", format!("duplicate tab id '{}'", tab.id), None));
                    }
                    require_non_empty(&tab.label, &format!("{tp}.label"), "empty_field", "tab label is required", diags);
                    if tab.atoms.is_empty() {
                        diags.push(VerifyDiagnostic::new(format!("{tp}.atoms"), "empty_atoms", "tab must contain at least 1 atom", None));
                    } else {
                        walk_atoms(spec, &tab.atoms, &format!("{tp}.atoms"), depth + 1, section_depth, total, diags);
                    }
                }
                if let Some(dt) = default_tab {
                    if !seen.contains(dt.as_str()) {
                        diags.push(VerifyDiagnostic::new(format!("{p}.default_tab"), "unknown_tab", format!("default_tab '{dt}' does not match any tab id"), None));
                    }
                }
            }
            ViewAtom::ActionBar { items, .. } => {
                if items.is_empty() || items.len() > MAX_ACTION_BAR_ITEMS {
                    diags.push(VerifyDiagnostic::new(
                        format!("{p}.items"),
                        if items.is_empty() { "empty_actions" } else { "too_many_actions" },
                        format!("action_bar must declare 1..={MAX_ACTION_BAR_ITEMS} items (got {})", items.len()),
                        None,
                    ));
                }
                for (ii, item) in items.iter().enumerate() {
                    let ip = format!("{p}.items[{ii}]");
                    if let Some(lbl) = item.label.as_deref() {
                        require_non_empty(lbl, &format!("{ip}.label"), "empty_field", "action_bar item label must be non-empty", diags);
                    }
                    match spec.actions.get(&item.action_id) {
                        None => diags.push(VerifyDiagnostic::new(
                            format!("{ip}.action_id"),
                            "unknown_action",
                            format!("unknown action_id '{}'", item.action_id),
                            None,
                        )),
                        Some(act) => {
                            if let Some(c) = &item.confirm {
                                if act.door != DoorClass::OneWay {
                                    diags.push(VerifyDiagnostic::new(
                                        format!("{ip}.confirm"),
                                        "door_mismatch",
                                        format!("confirm override is only valid on one_way actions ('{}')", item.action_id),
                                        None,
                                    ));
                                } else {
                                    validate_confirm_spec(c, &format!("{ip}.confirm"), diags);
                                }
                            } else if act.door == DoorClass::OneWay && act.confirm.is_none() {
                                diags.push(VerifyDiagnostic::new(
                                    format!("{ip}.confirm"),
                                    "missing_confirm",
                                    format!("one_way action '{}' requires confirm metadata", item.action_id),
                                    None,
                                ));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

//! Pure JSON-Schema & `MethodSpec` directional compatibility checking against `core::rpc` v1.

use impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION;
use impromptu_turn::plugin::{contract_method_spec, host_methods};
use impromptu_core::rpc::MethodSpec;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatCode {
    ManifestLoadError,
    RpcVersionMismatch,
    ContractVersionMismatch,
    MissingRpcVersion,
    MissingCapabilities,
    WildcardEmitAllow,
    MissingToolDoor,
    InvalidToolSchema,
    DeprecatedCallbackIncludeState,
    DeprecatedCallbackNonLossy,
    PluginMethodSpecIncompatible,
    LiveToolSchemaDrift,
    RegistryEntryUnfetched,
    RegistrySourceInvalid,
    LiveProbeError,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatFinding {
    pub plugin: String,
    pub manifest: String,
    pub code: CompatCode,
    pub severity: Severity,
    pub path: String,
    pub message: String,
    pub auto_fixable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_fix: Option<String>,
}

impl CompatFinding {
    pub(super) fn new(
        plugin: &str,
        manifest: &str,
        code: CompatCode,
        severity: Severity,
        path: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            plugin: plugin.to_string(),
            manifest: manifest.to_string(),
            code,
            severity,
            path: path.into(),
            message: message.into(),
            auto_fixable: false,
            suggested_fix: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SchemaDir {
    Input,
    Output,
}

fn str_list(v: Option<&Value>) -> Vec<&str> {
    match v {
        Some(Value::String(s)) => vec![s.as_str()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn branches(v: &Value) -> Option<&Vec<Value>> {
    v.get("anyOf").or_else(|| v.get("oneOf")).and_then(Value::as_array)
}

fn check_schema_compatible(
    path: &str,
    base: &Value,
    cur: &Value,
    dir: SchemaDir,
    errors: &mut Vec<String>,
) {
    if base == cur {
        return;
    }
    if base.is_boolean() || cur.is_boolean() {
        errors.push(format!("{path}: boolean schema changed from {base} to {cur}"));
        return;
    }
    if let (Some(bv), Some(cv)) = (branches(base), branches(cur)) {
        let (need, pool, label) =
            if dir == SchemaDir::Input { (bv, cv, "input") } else { (cv, bv, "output") };
        for (i, want) in need.iter().enumerate() {
            let p = format!("{path}[{i}]");
            if !pool.iter().any(|cand| {
                let (b, c) = if dir == SchemaDir::Input { (want, cand) } else { (cand, want) };
                let mut sub_errs = Vec::new();
                check_schema_compatible(&p, b, c, dir, &mut sub_errs);
                sub_errs.is_empty()
            }) {
                errors.push(format!("{path}: incompatible {label} union variant [{i}]"));
            }
        }
        return;
    }
    if branches(base).is_some() != branches(cur).is_some() {
        errors.push(format!("{path}: union structure changed incompatibly"));
        return;
    }
    let (bt, ct) = (str_list(base.get("type")), str_list(cur.get("type")));
    if bt.is_empty() != ct.is_empty() {
        errors.push(format!("{path}: schema type presence changed"));
        return;
    }
    if !bt.is_empty() {
        let (sub, sup, lbl) =
            if dir == SchemaDir::Input { (&bt, &ct, "input") } else { (&ct, &bt, "output") };
        for bad in sub.iter().filter(|t| !sup.contains(t)) {
            errors.push(format!("{path}: {lbl} type '{bad}' incompatible ({bt:?} -> {ct:?})"));
        }
    }
    if base.get("const") != cur.get("const") || base.get("format") != cur.get("format") {
        errors.push(format!("{path}: const/format changed"));
    }
    if let (Some(be), Some(ce)) =
        (base.get("enum").and_then(Value::as_array), cur.get("enum").and_then(Value::as_array))
    {
        let (sub, sup, lbl) =
            if dir == SchemaDir::Input { (be, ce, "input") } else { (ce, be, "output") };
        for bad in sub.iter().filter(|v| !sup.contains(v)) {
            errors.push(format!("{path}: {lbl} enum variant {bad} incompatible"));
        }
    }
    let (br, cr) = (str_list(base.get("required")), str_list(cur.get("required")));
    let (sub, sup, lbl) = if dir == SchemaDir::Input {
        (&cr, &br, "new required input")
    } else {
        (&br, &cr, "dropped required output")
    };
    for bad in sub.iter().filter(|r| !sup.contains(r)) {
        errors.push(format!("{path}: {lbl} field '{bad}'"));
    }
    if let Some(bp) = base.get("properties").and_then(Value::as_object) {
        match cur.get("properties").and_then(Value::as_object) {
            None => errors.push(format!("{path}: properties removed")),
            Some(cp) => {
                for (k, bv) in bp {
                    match cp.get(k) {
                        None => errors.push(format!("{path}: property '{k}' removed")),
                        Some(cv) => {
                            check_schema_compatible(&format!("{path}.{k}"), bv, cv, dir, errors);
                        }
                    }
                }
            }
        }
    }
    if let (Some(bi), Some(ci)) = (base.get("items"), cur.get("items")) {
        check_schema_compatible(&format!("{path}[]"), bi, ci, dir, errors);
    }
    if let (Some(ba), Some(ca)) =
        (base.get("additionalProperties"), cur.get("additionalProperties"))
    {
        if ba.is_object() && ca.is_object() {
            check_schema_compatible(&format!("{path}.*"), ba, ca, dir, errors);
        } else if ba != ca {
            errors.push(format!("{path}: additionalProperties changed from {ba} to {ca}"));
        }
    }
}

pub fn check_protocol_schema_compatible(baseline: &Value, current: &Value) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(base_ver) = baseline["rpc_version"].as_u64() else {
        return vec!["baseline schema missing rpc_version".into()];
    };
    let Some(cur_ver) = current["rpc_version"].as_u64() else {
        return vec!["current schema missing rpc_version".into()];
    };
    if cur_ver < base_ver {
        return vec![format!("rpc_version regressed from {base_ver} to {cur_ver}")];
    }
    if cur_ver > base_ver {
        return errors;
    }
    let Some(base_methods) = baseline["rpc_methods"].as_array() else {
        return vec!["baseline schema missing rpc_methods".into()];
    };
    let Some(cur_methods) = current["rpc_methods"].as_array() else {
        return vec!["current schema missing rpc_methods".into()];
    };
    let cur_map: BTreeMap<&str, &Value> =
        cur_methods.iter().filter_map(|m| m["method"].as_str().map(|n| (n, m))).collect();
    for bm in base_methods {
        let Some(name) = bm["method"].as_str() else {
            errors.push("baseline method missing name".into());
            continue;
        };
        let Some(cm) = cur_map.get(name) else {
            errors.push(format!("RPC method '{name}' removed without version bump"));
            continue;
        };
        for key in ["output_schema", "chunk_schema"] {
            if bm.get(key).is_some_and(|v| !v.is_null())
                != cm.get(key).is_some_and(|v| !v.is_null())
            {
                errors.push(format!("method '{name}' changed {key} presence without version bump"));
            }
        }
        check_schema_compatible(
            &format!("{name}.input"),
            &bm["input_schema"],
            &cm["input_schema"],
            SchemaDir::Input,
            &mut errors,
        );
        for (key, lbl) in [("output_schema", "output"), ("chunk_schema", "chunk")] {
            if !bm[key].is_null() && !cm[key].is_null() {
                check_schema_compatible(
                    &format!("{name}.{lbl}"),
                    &bm[key],
                    &cm[key],
                    SchemaDir::Output,
                    &mut errors,
                );
            }
        }
    }
    check_schema_compatible(
        "manifest",
        &baseline["manifest"],
        &current["manifest"],
        SchemaDir::Input,
        &mut errors,
    );
    check_schema_compatible(
        "capability",
        &baseline["capability"],
        &current["capability"],
        SchemaDir::Input,
        &mut errors,
    );
    errors
}

fn check_single_method_spec(
    plugin: &str,
    manifest_s: &str,
    rel: &str,
    host_set: &BTreeSet<String>,
    item: Value,
    findings: &mut Vec<CompatFinding>,
) {
    let ms: MethodSpec = match serde_json::from_value(item) {
        Ok(m) => m,
        Err(e) => {
            findings.push(CompatFinding::new(
                plugin,
                manifest_s,
                CompatCode::PluginMethodSpecIncompatible,
                Severity::Error,
                rel,
                format!("invalid MethodSpec in {rel}: {e}"),
            ));
            return;
        }
    };
    if let Err(e) = ms.validate() {
        findings.push(CompatFinding::new(
            plugin,
            manifest_s,
            CompatCode::PluginMethodSpecIncompatible,
            Severity::Error,
            format!("{rel}:{}", ms.method),
            e,
        ));
        return;
    }
    let Some(host_spec) = contract_method_spec(&ms.method) else { return };
    let Ok(host_v) = serde_json::to_value(&host_spec) else { return };
    let Ok(plug_v) = serde_json::to_value(&ms) else { return };
    let (base, cur) =
        if host_set.contains(&ms.method) { (&plug_v, &host_v) } else { (&host_v, &plug_v) };
    let mut errs = Vec::new();
    if host_spec.output_schema.is_some() != ms.output_schema.is_some() {
        errs.push(format!("method '{}' changed output_schema presence", ms.method));
    }
    if host_spec.chunk_schema.is_some() != ms.chunk_schema.is_some() {
        errs.push(format!("method '{}' changed chunk_schema presence", ms.method));
    }
    check_schema_compatible(
        &format!("{}.input", ms.method),
        &base["input_schema"],
        &cur["input_schema"],
        SchemaDir::Input,
        &mut errs,
    );
    for (key, lbl) in [("output_schema", "output"), ("chunk_schema", "chunk")] {
        if let (Some(b), Some(c)) =
            (base.get(key).filter(|v| !v.is_null()), cur.get(key).filter(|v| !v.is_null()))
        {
            check_schema_compatible(
                &format!("{}.{lbl}", ms.method),
                b,
                c,
                SchemaDir::Output,
                &mut errs,
            );
        }
    }
    for e in errs {
        findings.push(CompatFinding::new(
            plugin,
            manifest_s,
            CompatCode::PluginMethodSpecIncompatible,
            Severity::Error,
            format!("{rel}:{}", ms.method),
            e,
        ));
    }
}

pub(super) fn check_plugin_method_specs(
    plugin: &str,
    dir: &Path,
    manifest_s: &str,
    findings: &mut Vec<CompatFinding>,
) {
    let Some(path) = ["rpc_schema.json", "rpc_methods.json"]
        .into_iter()
        .map(|f| dir.join(f))
        .find(|p| p.is_file())
    else {
        return;
    };
    let rel = path.file_name().and_then(|s| s.to_str()).unwrap_or("rpc_schema.json");
    let raw = match std::fs::read_to_string(&path) {
        Ok(r) => r,
        Err(e) => {
            findings.push(CompatFinding::new(
                plugin,
                manifest_s,
                CompatCode::PluginMethodSpecIncompatible,
                Severity::Error,
                rel,
                format!("failed to read {}: {e}", path.display()),
            ));
            return;
        }
    };
    let val: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(e) => {
            findings.push(CompatFinding::new(
                plugin,
                manifest_s,
                CompatCode::PluginMethodSpecIncompatible,
                Severity::Error,
                rel,
                format!("invalid JSON in {}: {e}", path.display()),
            ));
            return;
        }
    };
    if let Some(ver) = val.get("rpc_version").and_then(Value::as_u64) {
        if ver != u64::from(CORE_PLUGIN_RPC_VERSION) {
            findings.push(CompatFinding::new(
                plugin,
                manifest_s,
                CompatCode::RpcVersionMismatch,
                Severity::Error,
                format!("{rel}.rpc_version"),
                format!(
                    "plugin '{plugin}' {rel} declares rpc_version={ver}, host requires {CORE_PLUGIN_RPC_VERSION}"
                ),
            ));
        }
    }
    let Some(methods_val) = val
        .as_array()
        .or_else(|| val.get("rpc_methods").and_then(Value::as_array))
        .cloned()
    else {
        findings.push(CompatFinding::new(
            plugin,
            manifest_s,
            CompatCode::PluginMethodSpecIncompatible,
            Severity::Error,
            rel,
            format!("{rel} must be a MethodSpec array or an object with `rpc_methods`"),
        ));
        return;
    };

    let host_set: BTreeSet<String> = host_methods().into_iter().map(|m| m.method).collect();
    for item in methods_val {
        check_single_method_spec(plugin, manifest_s, rel, &host_set, item, findings);
    }
}

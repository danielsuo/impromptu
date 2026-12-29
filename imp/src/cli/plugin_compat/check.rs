//! Single-plugin manifest validation, live probing, unified diff generation, and issue formatting.

use super::super::plugin_check::{diff_tools, probe_live_tools};
use super::super::plugin_compat_schema::{
    check_plugin_method_specs, CompatCode, CompatFinding, Severity,
};
use super::patch::generate_fixed_toml;
use super::CompatPluginReport;
use crate::runtime::plugin_fs::validate_and_load_plugin_path;
use impromptu_core::plugin::{is_store_backend_plugin, PluginManifest, PluginSpec, ToolDecl, CORE_PLUGIN_RPC_VERSION};
use impromptu_core::rpc::validate_schema_definition;
use std::path::{Path, PathBuf};
use toml_edit::{DocumentMut, Item};

pub(super) fn find_baseline_schema_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let cwd = std::env::current_dir().ok()?;
    let rel = Path::new("core").join("tests").join("rpc_schema_v1.json");
    for anc in cwd.ancestors() {
        let cand = anc.join(&rel);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn check_deprecated_callback_tables(
    plugin: &str,
    manifest_s: &str,
    doc: &DocumentMut,
    findings: &mut Vec<CompatFinding>,
) {
    for key in ["callbacks", "events"] {
        let Some(aot) = doc.get(key).and_then(Item::as_array_of_tables) else {
            continue;
        };
        for (idx, tbl) in aot.iter().enumerate() {
            let pat = tbl.get("pattern").and_then(Item::as_str).unwrap_or("?");
            if tbl.get("include_state").and_then(Item::as_bool) == Some(true) {
                findings.push(CompatFinding {
                    plugin: plugin.to_string(),
                    manifest: manifest_s.to_string(),
                    code: CompatCode::DeprecatedCallbackIncludeState,
                    severity: Severity::Warning,
                    path: format!("{key}[{idx}].include_state"),
                    message: format!(
                        "callback '{pat}' uses deprecated `include_state = true`; migrate to `state = \"full\"` (or narrower StateView)"
                    ),
                    auto_fixable: true,
                    suggested_fix: Some("replace `include_state = true` with `state = \"full\"`".into()),
                });
            }
            if tbl.get("non_lossy").and_then(Item::as_bool) == Some(true) {
                findings.push(CompatFinding {
                    plugin: plugin.to_string(),
                    manifest: manifest_s.to_string(),
                    code: CompatCode::DeprecatedCallbackNonLossy,
                    severity: Severity::Warning,
                    path: format!("{key}[{idx}].non_lossy"),
                    message: format!(
                        "callback '{pat}' uses deprecated `non_lossy = true`; migrate to `delivery = \"reliable\"`"
                    ),
                    auto_fixable: true,
                    suggested_fix: Some("replace `non_lossy = true` with `delivery = \"reliable\"`".into()),
                });
            }
        }
    }
}

fn check_manifest_versions_and_tables(
    raw: &str,
    manifest_path: &Path,
    manifest_s: &str,
    plugin_name: &mut String,
    findings: &mut Vec<CompatFinding>,
) -> Option<DocumentMut> {
    let doc_res: Result<DocumentMut, _> = raw.parse();
    let manifest_res = impromptu_core::pkg::runtime::parse_config_str(Some("toml"), raw)
        .and_then(|v| serde_json::from_value::<PluginManifest>(v).map_err(|e| e.to_string()));

    if let Ok(ref m) = manifest_res {
        if let Some(n) = m.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            *plugin_name = n.to_string();
        }
        if let Some(ver) = m.rpc_version {
            if ver != CORE_PLUGIN_RPC_VERSION {
                findings.push(CompatFinding {
                    plugin: plugin_name.clone(),
                    manifest: manifest_s.to_string(),
                    code: CompatCode::RpcVersionMismatch,
                    severity: Severity::Error,
                    path: "rpc_version".into(),
                    message: format!(
                        "plugin '{plugin_name}' declares rpc_version={ver}, host requires rpc_version={CORE_PLUGIN_RPC_VERSION}"
                    ),
                    auto_fixable: false,
                    suggested_fix: None,
                });
            }
        }
        for (contract, ver) in &m.contracts {
            if *ver != CORE_PLUGIN_RPC_VERSION {
                findings.push(CompatFinding {
                    plugin: plugin_name.clone(),
                    manifest: manifest_s.to_string(),
                    code: CompatCode::ContractVersionMismatch,
                    severity: Severity::Error,
                    path: format!("contracts.{contract}"),
                    message: format!(
                        "plugin '{plugin_name}' contract '{contract}' requires rpc_version={ver}, host provides {CORE_PLUGIN_RPC_VERSION}"
                    ),
                    auto_fixable: false,
                    suggested_fix: None,
                });
            }
        }
    }

    match doc_res {
        Ok(doc) => {
            check_deprecated_callback_tables(plugin_name, manifest_s, &doc, findings);
            let is_runnable = manifest_res
                .as_ref()
                .is_ok_and(|m| m.cmd.as_ref().is_some_and(|c| !c.clone().into_vec().is_empty()));
            if is_runnable {
                if doc.get("rpc_version").and_then(Item::as_integer).is_none() {
                    findings.push(CompatFinding {
                        plugin: plugin_name.clone(),
                        manifest: manifest_s.to_string(),
                        code: CompatCode::MissingRpcVersion,
                        severity: Severity::Error,
                        path: "rpc_version".into(),
                        message: format!(
                            "runnable plugin.toml must declare `rpc_version = {CORE_PLUGIN_RPC_VERSION}`"
                        ),
                        auto_fixable: true,
                        suggested_fix: Some(format!("insert `rpc_version = {CORE_PLUGIN_RPC_VERSION}`")),
                    });
                }
                if !doc.contains_key("capabilities") {
                    findings.push(CompatFinding {
                        plugin: plugin_name.clone(),
                        manifest: manifest_s.to_string(),
                        code: CompatCode::MissingCapabilities,
                        severity: Severity::Error,
                        path: "capabilities".into(),
                        message: "runnable plugin.toml must declare `[capabilities]`".into(),
                        auto_fixable: true,
                        suggested_fix: Some("insert `[capabilities]` derived from declared tools/events".into()),
                    });
                }
            }
            Some(doc)
        }
        Err(e) => {
            findings.push(CompatFinding {
                plugin: plugin_name.clone(),
                manifest: manifest_s.to_string(),
                code: CompatCode::ManifestLoadError,
                severity: Severity::Error,
                path: "plugin.toml".into(),
                message: format!("invalid TOML in {}: {e}", manifest_path.display()),
                auto_fixable: false,
                suggested_fix: None,
            });
            None
        }
    }
}

async fn check_loaded_spec(
    spec: &PluginSpec,
    doc: Option<&DocumentMut>,
    manifest_s: &str,
    live: bool,
    findings: &mut Vec<CompatFinding>,
) -> (bool, Option<Vec<ToolDecl>>) {
    let plugin_name = &spec.name;
    if let Some(doc) = doc {
        let doc_emit_wildcard = doc
            .get("capabilities")
            .and_then(|c| c.get("emit_allow"))
            .and_then(Item::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str().is_some_and(|s| s.trim() == "*")));
        if doc_emit_wildcard || spec.emit_allow.iter().any(|k| k.trim() == "*") {
            findings.push(CompatFinding {
                plugin: plugin_name.clone(),
                manifest: manifest_s.to_string(),
                code: CompatCode::WildcardEmitAllow,
                severity: Severity::Error,
                path: "capabilities.emit_allow".into(),
                message: "wildcard `emit_allow = [\"*\"]` violates least privilege".into(),
                auto_fixable: false,
                suggested_fix: None,
            });
        }
    }

    for t in &spec.tools {
        if t.door.is_none() {
            findings.push(CompatFinding {
                plugin: plugin_name.clone(),
                manifest: manifest_s.to_string(),
                code: CompatCode::MissingToolDoor,
                severity: Severity::Error,
                path: format!("tools.{}.door", t.name),
                message: format!(
                    "tool '{}' must declare explicit `door = \"read\" | \"two_way\" | \"one_way\"`",
                    t.name
                ),
                auto_fixable: live,
                suggested_fix: live.then(|| "sync explicit `door` from live plugin".into()),
            });
        }
        if !t.parameters.is_null() {
            if let Err(e) = validate_schema_definition(&t.parameters) {
                findings.push(CompatFinding {
                    plugin: plugin_name.clone(),
                    manifest: manifest_s.to_string(),
                    code: CompatCode::InvalidToolSchema,
                    severity: Severity::Error,
                    path: format!("tools.{}.parameters", t.name),
                    message: format!("tool '{}' invalid JSON Schema: {e}", t.name),
                    auto_fixable: false,
                    suggested_fix: None,
                });
            }
        }
    }

    let mut live_probed = false;
    let mut live_tools_opt = None;
    if live && !spec.cmd.is_empty() && !is_store_backend_plugin(&spec.name) {
        live_probed = true;
        match probe_live_tools(spec).await {
            Ok(live_tools) => {
                for msg in diff_tools(&spec.tools, &live_tools) {
                    findings.push(CompatFinding {
                        plugin: plugin_name.clone(),
                        manifest: manifest_s.to_string(),
                        code: CompatCode::LiveToolSchemaDrift,
                        severity: Severity::Error,
                        path: "tools".into(),
                        message: msg,
                        auto_fixable: true,
                        suggested_fix: Some("sync `[[tools]]` from live `tools/list`".into()),
                    });
                }
                live_tools_opt = Some(live_tools);
            }
            Err(e) => {
                findings.push(CompatFinding {
                    plugin: plugin_name.clone(),
                    manifest: manifest_s.to_string(),
                    code: CompatCode::LiveProbeError,
                    severity: Severity::Error,
                    path: "cmd".into(),
                    message: e,
                    auto_fixable: false,
                    suggested_fix: None,
                });
            }
        }
    }
    (live_probed, live_tools_opt)
}

pub(super) async fn check_plugin_dir(
    dir: &Path,
    plugin_hint: &str,
    source: Option<String>,
    issue_target: Option<String>,
    live: bool,
) -> (CompatPluginReport, Option<(String, String, PathBuf)>) {
    let manifest_path = dir.join("plugin.toml");
    let manifest_s = manifest_path.display().to_string();
    let mut findings = Vec::new();
    let mut plugin_name = plugin_hint.to_string();

    let raw = match std::fs::read_to_string(&manifest_path) {
        Ok(r) => r,
        Err(e) => {
            findings.push(CompatFinding {
                plugin: plugin_name.clone(),
                manifest: manifest_s.clone(),
                code: CompatCode::ManifestLoadError,
                severity: Severity::Error,
                path: "plugin.toml".into(),
                message: format!("failed to read {}: {e}", manifest_path.display()),
                auto_fixable: false,
                suggested_fix: None,
            });
            return (
                CompatPluginReport {
                    plugin: plugin_name,
                    source,
                    issue_target,
                    manifest: manifest_s,
                    ok: false,
                    live_probed: false,
                    findings,
                },
                None,
            );
        }
    };

    let doc_opt = check_manifest_versions_and_tables(
        &raw,
        &manifest_path,
        &manifest_s,
        &mut plugin_name,
        &mut findings,
    );

    let mut live_probed = false;
    let mut live_tools_opt: Option<Vec<ToolDecl>> = None;
    match validate_and_load_plugin_path(&dir.to_string_lossy(), None) {
        Err(e) => {
            let already_flagged_ver = findings.iter().any(|f| {
                matches!(f.code, CompatCode::RpcVersionMismatch | CompatCode::ContractVersionMismatch)
            });
            if !already_flagged_ver {
                findings.push(CompatFinding {
                    plugin: plugin_name.clone(),
                    manifest: manifest_s.clone(),
                    code: CompatCode::ManifestLoadError,
                    severity: Severity::Error,
                    path: "plugin.toml".into(),
                    message: e,
                    auto_fixable: false,
                    suggested_fix: None,
                });
            }
        }
        Ok(spec) => {
            plugin_name = spec.name.clone();
            let (probed, lt) =
                check_loaded_spec(&spec, doc_opt.as_ref(), &manifest_s, live, &mut findings).await;
            live_probed = probed;
            live_tools_opt = lt;
        }
    }

    check_plugin_method_specs(&plugin_name, dir, &manifest_s, &mut findings);

    let patch_candidate =
        generate_fixed_toml(&raw, dir, &findings, live_tools_opt.as_deref())
            .map(|fixed| (raw, fixed, manifest_path));

    let ok = !findings.iter().any(|f| f.severity == Severity::Error);
    (
        CompatPluginReport {
            plugin: plugin_name,
            source,
            issue_target,
            manifest: manifest_s,
            ok,
            live_probed,
            findings,
        },
        patch_candidate,
    )
}

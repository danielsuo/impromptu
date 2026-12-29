//! Unified diff generation, deterministic `plugin.toml` auto-fixer, and issue formatting.

use super::super::plugin::{
    derive_capabilities, derive_capabilities_from_manifest, render_capabilities_table,
};
use super::super::plugin_check::render_tool_table;
use super::super::plugin_compat_schema::{CompatCode, CompatFinding, Severity};
use super::{CompatPluginReport, IssuePayload};
use crate::runtime::plugin_fs::validate_and_load_plugin_path;
use impromptu_core::plugin::{PluginManifest, ToolDecl, CORE_PLUGIN_RPC_VERSION};
use std::path::Path;
use toml_edit::{ArrayOfTables, DocumentMut, Item};

pub(super) fn build_unified_diff(label: &str, old: &str, new: &str) -> String {
    if old == new {
        return String::new();
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let mut ops: Vec<(char, &str)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push((' ', a[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(('-', a[i]));
            i += 1;
        } else {
            ops.push(('+', b[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(('-', a[i]));
        i += 1;
    }
    while j < m {
        ops.push(('+', b[j]));
        j += 1;
    }

    let mut out = format!("--- a/{label}\n+++ b/{label}\n");
    let ctx = 3usize;
    let changed: Vec<usize> =
        ops.iter().enumerate().filter_map(|(k, (c, _))| (*c != ' ').then_some(k)).collect();
    if changed.is_empty() {
        return String::new();
    }
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for idx in changed {
        let start = idx.saturating_sub(ctx);
        let end = (idx + ctx + 1).min(ops.len());
        if let Some(last) = hunks.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        hunks.push((start, end));
    }
    for (start, end) in hunks {
        let old_before = ops[..start].iter().filter(|(c, _)| *c != '+').count();
        let new_before = ops[..start].iter().filter(|(c, _)| *c != '-').count();
        let old_len = ops[start..end].iter().filter(|(c, _)| *c != '+').count();
        let new_len = ops[start..end].iter().filter(|(c, _)| *c != '-').count();
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            old_before + 1,
            old_len,
            new_before + 1,
            new_len
        ));
        for (c, line) in &ops[start..end] {
            out.push(*c);
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub(super) fn generate_fixed_toml(
    raw: &str,
    dir: &Path,
    findings: &[CompatFinding],
    live_tools: Option<&[ToolDecl]>,
) -> Option<String> {
    if !findings.iter().any(|f| f.auto_fixable) {
        return None;
    }
    let mut doc: DocumentMut = raw.parse().ok()?;
    let mut touched = false;

    if findings.iter().any(|f| f.code == CompatCode::MissingRpcVersion) {
        doc.insert("rpc_version", toml_edit::value(i64::from(CORE_PLUGIN_RPC_VERSION)));
        touched = true;
    }

    if findings.iter().any(|f| f.code == CompatCode::MissingCapabilities) {
        let cap_tbl = impromptu_core::pkg::runtime::parse_config_str(Some("toml"), raw)
            .ok()
            .and_then(|val| serde_json::from_value::<PluginManifest>(val).ok())
            .map(|manifest| {
                let caps = match validate_and_load_plugin_path(&dir.to_string_lossy(), None) {
                    Ok(spec) => derive_capabilities(&spec, &manifest),
                    Err(_) => derive_capabilities_from_manifest(&manifest),
                };
                render_capabilities_table(&caps)
            })
            .unwrap_or_else(|| render_capabilities_table(&Default::default()));
        doc.insert("capabilities", Item::Table(cap_tbl));
        touched = true;
    }

    for key in ["callbacks", "events"] {
        if let Some(aot) = doc.get_mut(key).and_then(Item::as_array_of_tables_mut) {
            for tbl in aot.iter_mut() {
                if tbl.get("include_state").and_then(Item::as_bool) == Some(true) {
                    tbl.remove("include_state");
                    if !tbl.contains_key("state") {
                        tbl.insert("state", toml_edit::value("full"));
                    }
                    touched = true;
                }
                if tbl.get("non_lossy").and_then(Item::as_bool) == Some(true) {
                    tbl.remove("non_lossy");
                    if !tbl.contains_key("delivery") {
                        tbl.insert("delivery", toml_edit::value("reliable"));
                    }
                    touched = true;
                }
            }
        }
    }

    if let Some(lt) = live_tools {
        if findings.iter().any(|f| {
            matches!(f.code, CompatCode::LiveToolSchemaDrift | CompatCode::MissingToolDoor)
        }) {
            doc.remove("tools");
            if !lt.is_empty() {
                let mut aot = ArrayOfTables::new();
                for tool in lt {
                    aot.push(render_tool_table(tool));
                }
                doc.insert("tools", Item::ArrayOfTables(aot));
            }
            touched = true;
        }
    }

    if !touched {
        return None;
    }
    let mut rendered = doc.to_string();
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    let _parsed: DocumentMut = rendered.parse().ok()?;
    if rendered == raw { None } else { Some(rendered) }
}

pub(super) fn build_issue_payload(
    report: &CompatPluginReport,
    patch_preview: Option<String>,
    live: bool,
) -> IssuePayload {
    let err_cnt = report.findings.iter().filter(|f| f.severity == Severity::Error).count();
    let severity = if err_cnt > 0 { Severity::Error } else { Severity::Warning };
    let title = format!(
        "[impromptu compat] {}: {} compatibility finding(s) against core::rpc v{CORE_PLUGIN_RPC_VERSION}",
        report.plugin,
        report.findings.len()
    );
    let mut labels =
        vec!["plugin-compat".to_string(), format!("core-rpc-v{CORE_PLUGIN_RPC_VERSION}")];
    if err_cnt > 0 {
        labels.push("breaking".to_string());
    }
    let live_flag = if live { " --live" } else { "" };
    let repro_cmd = match report.source.as_deref() {
        Some(src) => format!("imp pkg compat {src}{live_flag} --json"),
        None => format!("imp pkg compat {}{live_flag} --json", report.manifest),
    };
    let mut md = format!(
        "## Impromptu Compatibility Report (`{}`)\n\n\
         - **Target core::rpc version**: `{CORE_PLUGIN_RPC_VERSION}`\n\
         - **Manifest**: `{}`\n",
        report.plugin, report.manifest
    );
    if let Some(src) = &report.source {
        md.push_str(&format!("- **Source**: `{src}`\n"));
    }
    md.push_str(&format!("- **Reproduce**: `{repro_cmd}`\n\n### Findings\n"));
    for f in &report.findings {
        let sev = match f.severity {
            Severity::Error => "ERROR",
            Severity::Warning => "WARN",
        };
        md.push_str(&format!(
            "- **[{sev}]** `{}` (`{}`): {}\n",
            f.path,
            serde_json::to_string(&f.code).unwrap_or_default().trim_matches('"'),
            f.message
        ));
    }
    if let Some(diff) = &patch_preview {
        md.push_str("\n### Suggested Auto-Fix Patch\n```diff\n");
        md.push_str(diff);
        if !diff.ends_with('\n') {
            md.push('\n');
        }
        md.push_str("```\n");
    }

    IssuePayload {
        plugin: report.plugin.clone(),
        source: report.source.clone(),
        issue_target: report.issue_target.clone(),
        title,
        labels,
        severity,
        findings: report.findings.clone(),
        repro_cmd,
        patch_preview,
        body_markdown: md,
        issue_file: None,
    }
}

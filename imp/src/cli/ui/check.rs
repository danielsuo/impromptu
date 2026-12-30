//! Static CSP, path confinement, theme token, and bundle validation for `imp ui check`.

use super::MAX_WIDGET_ASSET_BYTES;
use crate::runtime::plugin_fs::{resolve_widget_descriptor, validate_and_load_plugin_path};
use crate::runtime::stack::canonical_root_check;
use crate::runtime::try_load_config;
use impromptu_core::plugin::{is_safe_iframe_url, is_valid_plugin_ident, Capability, ManifestCapabilities, PluginManifest, WidgetDescriptor, WidgetMode};
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub(super) struct CheckDiagnostic {
    pub code: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub(super) struct CheckReport {
    pub ok: bool,
    pub target: String,
    pub kind: String,
    pub widgets_checked: usize,
    pub layouts_checked: usize,
    pub uses_theme_vars: bool,
    pub uses_imp_widget: bool,
    pub diagnostics: Vec<CheckDiagnostic>,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl CheckReport {
    pub(super) fn fail(&mut self, code: &str, path: &str, message: impl Into<String>) {
        let message = message.into();
        self.errors.push(format!("[{code}] {path}: {message}"));
        self.diagnostics.push(CheckDiagnostic { code: code.into(), path: path.into(), message });
    }
}

fn strip_js_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            let ch = src[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == q || (b == b'\n' && q != b'`') {
                quote = None;
            }
            continue;
        }
        if b == b'\'' || b == b'"' || b == b'`' {
            quote = Some(b);
            escaped = false;
            out.push(b as char);
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = src[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_tag_blocks(html: &str, tag: &str) -> (String, Vec<String>) {
    let lower = html.to_ascii_lowercase();
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let mut outside = String::with_capacity(html.len());
    let mut bodies = Vec::new();
    let mut pos = 0;
    while let Some(rel_start) = lower[pos..].find(&open_pat) {
        let start = pos + rel_start;
        let after_open = start + open_pat.len();
        let next_ch = lower.as_bytes().get(after_open).copied();
        if !matches!(next_ch, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/')) {
            outside.push_str(&html[pos..after_open]);
            pos = after_open;
            continue;
        }
        outside.push_str(&html[pos..start]);
        let Some(rel_gt) = lower[start..].find('>') else {
            outside.push_str(&html[start..]);
            pos = html.len();
            break;
        };
        let tag_end = start + rel_gt + 1;
        outside.push_str(&html[start..tag_end]);
        if let Some(rel_close) = lower[tag_end..].find(&close_pat) {
            let body_end = tag_end + rel_close;
            bodies.push(html[tag_end..body_end].to_string());
            let close_end = body_end + close_pat.len();
            outside.push_str(&html[body_end..close_end]);
            pos = close_end;
        } else {
            pos = tag_end;
        }
    }
    outside.push_str(&html[pos..]);
    (outside, bodies)
}

fn is_js_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn contains_js_needle(line: &str, needle: &str) -> bool {
    if needle == "http://" || needle == "https://" {
        return line.contains(needle);
    }
    let bytes = line.as_bytes();
    let check_start = needle.as_bytes().first().is_some_and(|b| is_js_ident_byte(*b));
    let check_end = needle.as_bytes().last().is_some_and(|b| is_js_ident_byte(*b));
    let mut pos = 0;
    while let Some(rel) = line[pos..].find(needle) {
        let start = pos + rel;
        let end = start + needle.len();
        let start_ok = !check_start || start == 0 || !is_js_ident_byte(bytes[start - 1]);
        let end_ok = !check_end || end >= bytes.len() || !is_js_ident_byte(bytes[end]);
        if start_ok && end_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

fn check_js_csp_safety(js: &str, label: &str, errors: &mut Vec<String>) {
    let clean = strip_js_comments(js);
    const FORBIDDEN: &[(&str, &str)] = &[
        ("fetch(", "fetch() is blocked by /widget_frame CSP (`connect-src 'none'`); use IMP_WIDGET.store() or IMP_WIDGET.action()"),
        ("XMLHttpRequest", "XMLHttpRequest is blocked by /widget_frame CSP (`connect-src 'none'`)"),
        ("WebSocket", "WebSocket is blocked by /widget_frame CSP (`connect-src 'none'`)"),
        ("EventSource", "EventSource is blocked by /widget_frame CSP (`connect-src 'none'`); use IMP_WIDGET.onUpdate()"),
        ("sendBeacon", "navigator.sendBeacon is blocked by /widget_frame CSP (`connect-src 'none'`)"),
        ("eval(", "eval() is blocked by /widget_frame CSP"),
        ("new Function", "new Function() is blocked by /widget_frame CSP"),
        ("Function(", "Function() constructor is blocked by /widget_frame CSP"),
        ("window.parent", "direct window.parent access is disallowed; use window.IMP_WIDGET"),
        ("window.top", "direct window.top access is disallowed"),
        ("parent.document", "parent.document access is disallowed"),
        ("top.document", "top.document access is disallowed"),
        ("document.cookie", "document.cookie access is disallowed in sandboxed /widget_frame"),
        ("localStorage", "localStorage is unavailable in opaque-origin /widget_frame; use IMP_WIDGET.getState()/setState()"),
        ("sessionStorage", "sessionStorage is unavailable in opaque-origin /widget_frame; use IMP_WIDGET.getState()/setState()"),
        ("http://", "external http:// URLs are blocked by /widget_frame CSP"),
        ("https://", "external https:// URLs are blocked by /widget_frame CSP"),
    ];
    for (idx, line) in clean.lines().enumerate() {
        for &(needle, msg) in FORBIDDEN {
            if contains_js_needle(line, needle) {
                errors.push(format!("{label}: script line {}: {msg}", idx + 1));
            }
        }
    }
}

fn find_tag_attr(tag_src: &str, matches_attr: impl Fn(&str) -> bool) -> Option<String> {
    let bytes = tag_src.as_bytes();
    let lower = tag_src.to_ascii_lowercase();
    let lbytes = lower.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if i > 0 && lbytes[i - 1].is_ascii_whitespace() && lbytes[i].is_ascii_alphabetic() {
            let mut j = i + 1;
            while j < lbytes.len()
                && (lbytes[j].is_ascii_alphanumeric() || lbytes[j] == b'-' || lbytes[j] == b'_')
            {
                j += 1;
            }
            let attr = &lower[i..j];
            let mut k = j;
            while k < lbytes.len() && lbytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < lbytes.len() && lbytes[k] == b'=' && matches_attr(attr) {
                return Some(attr.to_string());
            }
            i = j;
            continue;
        }
        i += 1;
    }
    None
}

fn is_inline_event_attr_name(attr: &str) -> bool {
    attr.starts_with("on")
        && attr.len() >= 3
        && attr.as_bytes()[2..].iter().all(|b| b.is_ascii_alphabetic())
}

fn check_html_tag_csp(tag_raw: &str, label: &str, errors: &mut Vec<String>) {
    let tag_lower = tag_raw.to_ascii_lowercase();
    if tag_lower.starts_with("</") || tag_lower.starts_with("<!") {
        return;
    }
    if let Some(attr) = find_tag_attr(tag_raw, is_inline_event_attr_name) {
        errors.push(format!(
            "{label}: inline event attribute `{attr}=` is blocked by /widget_frame CSP (`script-src 'nonce-...'`); use addEventListener()"
        ));
    }
    if tag_lower.contains("javascript:") {
        errors.push(format!("{label}: `javascript:` URI is blocked by /widget_frame CSP"));
    }
    if tag_lower.starts_with("<script")
        && tag_lower
            .as_bytes()
            .get("<script".len())
            .is_some_and(|b| matches!(b, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/'))
        && find_tag_attr(tag_raw, |a| a == "src").is_some()
    {
        errors.push(format!(
            "{label}: `<script src=...>` is unsupported/blocked in /widget_frame HTML widgets; inline the script or import @imp/* in a module widget"
        ));
    }
    if tag_lower.starts_with("<link")
        && (tag_lower.contains("stylesheet")
            || tag_lower.contains("http://")
            || tag_lower.contains("https://")
            || tag_lower.contains("href=\"//")
            || tag_lower.contains("href='//"))
    {
        errors.push(format!(
            "{label}: external `<link>` is blocked by /widget_frame CSP (`default-src 'none'`); inline <style> with CSS tokens instead"
        ));
    }
    for blocked_tag in ["<form", "<base", "<iframe", "<object", "<embed"] {
        if tag_lower.starts_with(blocked_tag)
            && tag_lower
                .as_bytes()
                .get(blocked_tag.len())
                .is_some_and(|b| matches!(b, b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/'))
        {
            errors.push(format!("{label}: `{blocked_tag}>` is blocked by /widget_frame CSP"));
        }
    }
    if tag_lower.contains("http://")
        || tag_lower.contains("https://")
        || tag_lower.contains("src=\"//")
        || tag_lower.contains("src='//")
    {
        errors.push(format!(
            "{label}: external remote URL in markup is blocked by /widget_frame CSP (`default-src 'none'; img-src data: blob:`)"
        ));
    }
}

fn check_html_markup_csp(markup: &str, label: &str, errors: &mut Vec<String>) {
    let mut pos = 0;
    while let Some(rel_lt) = markup[pos..].find('<') {
        let start = pos + rel_lt;
        let rest = &markup[start..];
        if rest.starts_with("<!--") {
            if let Some(end) = rest.find("-->") {
                pos = start + end + 3;
                continue;
            }
            break;
        }
        let Some(rel_gt) = rest.find('>') else { break };
        check_html_tag_csp(&rest[..=rel_gt], label, errors);
        pos = start + rel_gt + 1;
    }
}

fn check_widget_html(html: &str, label: &str, errors: &mut Vec<String>) -> (bool, bool) {
    if html.trim().is_empty() {
        errors.push(format!("{label}: widget HTML file must not be empty"));
        return (false, false);
    }
    let (without_scripts, script_bodies) = extract_tag_blocks(html, "script");
    let (markup_only, style_bodies) = extract_tag_blocks(&without_scripts, "style");

    check_html_markup_csp(&markup_only, label, errors);
    for css in &style_bodies {
        let css_lower = css.to_ascii_lowercase();
        if css_lower.contains("@import") {
            errors.push(format!("{label}: CSS `@import` is blocked by /widget_frame CSP"));
        }
        if css_lower.contains("http://") || css_lower.contains("https://") || css_lower.contains("url(//") {
            errors.push(format!("{label}: external CSS `url(...)` is blocked by /widget_frame CSP"));
        }
    }
    for js in &script_bodies {
        check_js_csp_safety(js, label, errors);
    }

    let uses_theme_vars = [
        "var(--sd-", "var(--imp-", "var(--bg", "var(--surface", "var(--soft", "var(--bd",
        "var(--fg", "var(--muted", "var(--accent", "var(--ok", "var(--warn", "var(--bad",
    ]
    .iter()
    .any(|tok| html.contains(tok));
    if !uses_theme_vars {
        errors.push(format!(
            "{label}: widget HTML must use dashboard theme CSS variables (`var(--sd-*)` / `var(--imp-*)` / `var(--fg)`)"
        ));
    }

    let uses_imp_widget =
        script_bodies.iter().any(|js| js.contains("IMP_WIDGET") || js.contains("@imp/"));
    if !uses_imp_widget {
        errors.push(format!(
            "{label}: widget HTML must integrate with `window.IMP_WIDGET` (e.g. `onTheme`, `onUpdate`) or `@imp/*` SDK"
        ));
    }

    (uses_theme_vars, uses_imp_widget)
}

pub(super) fn check_regular_file_under_limit(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("cannot stat widget entry '{}': {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("widget entry '{}' is not a regular file", path.display()));
    }
    if meta.len() > MAX_WIDGET_ASSET_BYTES {
        return Err(format!(
            "widget entry '{}' exceeds {} byte size limit",
            path.display(),
            MAX_WIDGET_ASSET_BYTES
        ));
    }
    Ok(())
}

fn check_confined_asset_file(raw_entry: &str, root_dir: &Path, allowed_exts: &[&str]) -> Result<PathBuf, String> {
    let p = Path::new(raw_entry);
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if !allowed_exts.iter().any(|a| *a == ext) {
        return Err(format!(
            "widget entry '{}' has unsupported extension '.{ext}' (expected .{})",
            p.display(),
            allowed_exts.join(", .")
        ));
    }
    let canon = canonical_root_check(p, root_dir)?;
    check_regular_file_under_limit(&canon)?;
    Ok(canon)
}

fn manifest_permits_table(caps: &ManifestCapabilities, table: &str) -> bool {
    let has = |list: &[String]| list.iter().any(|t| t == "*" || t == table);
    has(&caps.tables_allow) || has(&caps.read_tables) || has(&caps.write_tables)
}

fn validate_widget_tables(
    kind: &str,
    tables: &[String],
    declared_tables: &BTreeSet<String>,
    declared_caps: &BTreeSet<Capability>,
    manifest: &PluginManifest,
    manifest_path: &Path,
    errors: &mut Vec<String>,
) {
    for tbl in tables {
        if !is_valid_plugin_ident(tbl.trim()) {
            errors.push(format!(
                "{}: widget '{kind}' declares invalid table name '{tbl}'",
                manifest_path.display()
            ));
            continue;
        }
        if !declared_tables.contains(tbl) {
            errors.push(format!(
                "{}: widget '{kind}' references undeclared table '{tbl}' (declare in `[[tables]]`)",
                manifest_path.display()
            ));
        }
        if !declared_caps.contains(&Capability::Tables) {
            errors.push(format!(
                "{}: widget '{kind}' declares table '{tbl}' but `[capabilities].allow` lacks \"tables\"",
                manifest_path.display()
            ));
        } else if !manifest_permits_table(&manifest.capabilities, tbl)
            && (!manifest.capabilities.tables_allow.is_empty()
                || !manifest.capabilities.read_tables.is_empty()
                || !manifest.capabilities.write_tables.is_empty())
        {
            errors.push(format!(
                "{}: widget '{kind}' table '{tbl}' is not listed in `[capabilities].tables_allow`",
                manifest_path.display()
            ));
        }
    }
}

fn validate_widget_assets(
    kind: &str,
    desc: &WidgetDescriptor,
    root_dir: &Path,
    manifest_path: &Path,
    report: &mut CheckReport,
) {
    match desc.mode {
        WidgetMode::Iframe => {
            if let Some(ref u) = desc.url {
                if !is_safe_iframe_url(u) {
                    report.errors.push(format!(
                        "{}: widget '{kind}' has unsafe iframe url '{u}'",
                        manifest_path.display()
                    ));
                }
            }
            if let Some(ref entry) = desc.entry {
                match check_confined_asset_file(entry, root_dir, &["html", "htm"]) {
                    Ok(canon) => match std::fs::read_to_string(&canon) {
                        Ok(html) => {
                            let (theme_ok, sdk_ok) =
                                check_widget_html(&html, &canon.display().to_string(), &mut report.errors);
                            report.uses_theme_vars |= theme_ok;
                            report.uses_imp_widget |= sdk_ok;
                        }
                        Err(e) => report.errors.push(format!("failed to read {}: {e}", canon.display())),
                    },
                    Err(e) => report.errors.push(e),
                }
            } else if desc.url.is_none() {
                report.errors.push(format!(
                    "{}: iframe widget '{kind}' requires `entry` (.html/.htm) or `url`",
                    manifest_path.display()
                ));
            }
        }
        WidgetMode::Module => {
            let Some(ref entry) = desc.entry else {
                report.errors.push(format!(
                    "{}: module widget '{kind}' requires `entry` (.js/.mjs)",
                    manifest_path.display()
                ));
                return;
            };
            match check_confined_asset_file(entry, root_dir, &["js", "mjs"]) {
                Ok(canon) => match std::fs::read_to_string(&canon) {
                    Ok(js) => check_js_csp_safety(&js, &canon.display().to_string(), &mut report.errors),
                    Err(e) => report.errors.push(format!("failed to read {}: {e}", canon.display())),
                },
                Err(e) => report.errors.push(e),
            }
        }
        WidgetMode::Spec => {
            if let Some(ref entry) = desc.entry {
                match check_confined_asset_file(entry, root_dir, &["json", "jsonc", "toml"]) {
                    Ok(canon) => {
                        if let Err(e) = try_load_config::<Value>(&canon) {
                            report.errors.push(e);
                        }
                    }
                    Err(e) => report.errors.push(e),
                }
            } else if desc.spec.is_none() {
                report.errors.push(format!(
                    "{}: spec widget '{kind}' requires inline `spec` or `entry` (.json/.jsonc/.toml)",
                    manifest_path.display()
                ));
            }
        }
    }
}

fn check_plugin_bundle(target_path: &Path, cfg: Option<&Path>, report: &mut CheckReport) {
    let root_dir = if target_path.is_file() {
        super::v2::parent_or_dot(target_path).to_path_buf()
    } else {
        target_path.to_path_buf()
    };
    let manifest_path = root_dir.join("plugin.toml");
    if !manifest_path.is_file() {
        report.errors.push(format!("missing plugin.toml in {}", root_dir.display()));
        return;
    }
    let Ok(raw_toml) = std::fs::read_to_string(&manifest_path) else {
        return report.fail("E_NOT_FOUND", &manifest_path.display().to_string(), "cannot read plugin.toml");
    };
    if let Ok(tv) = toml::from_str::<toml::Value>(&raw_toml) {
        let check_trust = |tbl: &toml::map::Map<String, toml::Value>, rep: &mut CheckReport| {
            if let Some(tr) = tbl.get("trust") {
                if tr.as_str() != Some("sandboxed") {
                    rep.fail("E_TRUST_DENIED", &manifest_path.display().to_string(),
                        format!("trust {tr} forbidden; user/plugin widgets must be 'sandboxed'"));
                }
            }
        };
        if let Some(top) = tv.as_table() {
            check_trust(top, report);
            if let Some(ws) = top.get("widgets").and_then(toml::Value::as_array) {
                for w in ws.iter().filter_map(toml::Value::as_table) { check_trust(w, report); }
            }
        }
    }
    let manifest: PluginManifest = match try_load_config(&manifest_path) {
        Ok(m) => m,
        Err(e) => return report.errors.push(e),
    };
    let load_dir = if root_dir == Path::new(".") {
        std::fs::canonicalize(&root_dir).unwrap_or_else(|_| root_dir.clone())
    } else {
        root_dir.clone()
    };
    let spec = match validate_and_load_plugin_path(&load_dir.to_string_lossy(), cfg) {
        Ok(s) => s,
        Err(e) => return report.errors.push(e),
    };
    if spec.widgets.is_empty() {
        report.errors.push(format!("{}: no `[[widgets]]` declarations found", manifest_path.display()));
        return;
    }

    let mut declared_caps = BTreeSet::new();
    for raw_cap in &manifest.capabilities.allow {
        match Capability::parse(raw_cap) {
            Ok(cap) => {
                declared_caps.insert(cap);
            }
            Err(e) => report.errors.push(format!("{}: {e}", manifest_path.display())),
        }
    }
    if !declared_caps.contains(&Capability::Widgets) {
        report.errors.push(format!(
            "{}: `[capabilities].allow` must include \"widgets\"",
            manifest_path.display()
        ));
    }

    let declared_tables: BTreeSet<String> = spec
        .tables
        .iter()
        .map(|t| t.name.clone())
        .chain(spec.table_access.iter().map(|a| a.name.clone()))
        .collect();

    for w in &spec.widgets {
        report.widgets_checked += 1;
        let kind = w.kind.trim();
        if !is_valid_plugin_ident(kind) {
            report.errors.push(format!(
                "{}: invalid widget kind '{}' (must be alphanumeric, '-' or '_')",
                manifest_path.display(),
                w.kind
            ));
            continue;
        }
        validate_widget_tables(
            kind,
            &w.tables,
            &declared_tables,
            &declared_caps,
            &manifest,
            &manifest_path,
            &mut report.errors,
        );
        match resolve_widget_descriptor(&spec.name, &spec.root_dir, w) {
            Ok(desc) => validate_widget_assets(kind, &desc, &spec.root_dir, &manifest_path, report),
            Err(e) => report.errors.push(e),
        }
    }
}

pub(super) fn check_widget_asset_file(path: &Path, report: &mut CheckReport) {
    let ext = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => match std::fs::read_to_string(path) {
            Ok(html) => {
                let (theme_ok, sdk_ok) = check_widget_html(&html, &path.display().to_string(), &mut report.errors);
                report.uses_theme_vars |= theme_ok;
                report.uses_imp_widget |= sdk_ok;
            }
            Err(e) => report.fail("E_NOT_FOUND", &path.display().to_string(), format!("failed to read HTML: {e}")),
        },
        "js" | "mjs" => match std::fs::read_to_string(path) {
            Ok(js) => check_js_csp_safety(&js, &path.display().to_string(), &mut report.errors),
            Err(e) => report.fail("E_NOT_FOUND", &path.display().to_string(), format!("failed to read JS: {e}")),
        },
        _ => report.fail("E_INVALID_MANIFEST", &path.display().to_string(), format!("unsupported frame entry extension '.{ext}'")),
    }
}

fn is_layout_json(p: &Path) -> bool {
    p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.ends_with(".layout.json"))
}
fn is_widget_json(p: &Path) -> bool {
    p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n == "widget.json" || n.ends_with(".widget.json"))
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).ok().into_iter().flatten()
        .filter_map(|e| e.ok().map(|x| x.path())).collect();
    v.sort();
    v
}

fn check_directory(dir: &Path, cfg: Option<&Path>, strict: bool, report: &mut CheckReport) {
    let is_sym = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink());
    let has_entry = |p: &Path| std::fs::symlink_metadata(p).is_ok();
    let (pt, wj) = (dir.join("plugin.toml"), dir.join("widget.json"));
    if is_sym(&pt) {
        return report.fail("E_PATH_TRAVERSAL", &pt.display().to_string(), "refusing symlinked plugin.toml");
    }
    if pt.is_file() {
        report.kind = "plugin".into();
        check_plugin_bundle(dir, cfg, report);
        if has_entry(&wj) { super::v2::check_widget_manifest_file(&wj, false, report); }
        return;
    }
    if has_entry(&wj) {
        report.kind = "widget_manifest".into();
        super::v2::check_widget_manifest_file(&wj, true, report);
        return;
    }
    report.kind = "ui_dir".into();
    let mut found = false;
    for p in sorted_entries(dir) {
        if is_layout_json(&p) { found = true; report.layouts_checked += 1; super::v2::check_layout_file(&p, strict, report); }
        else if is_widget_json(&p) { found = true; super::v2::check_widget_manifest_file(&p, true, report); }
    }
    for sub in ["layouts", "widgets"] {
        let sd = dir.join(sub);
        if is_sym(&sd) {
            found = true;
            report.fail("E_PATH_TRAVERSAL", &sd.display().to_string(), "refusing symlinked UI subdirectory");
            continue;
        }
        if !sd.is_dir() { continue; }
        for p in sorted_entries(&sd) {
            if is_layout_json(&p) { found = true; report.layouts_checked += 1; super::v2::check_layout_file(&p, strict, report); }
            else if is_widget_json(&p) { found = true; super::v2::check_widget_manifest_file(&p, true, report); }
            else if is_sym(&p) { found = true; report.fail("E_PATH_TRAVERSAL", &p.display().to_string(), "refusing symlinked widget entry"); }
            else if p.is_dir() && (has_entry(&p.join("widget.json")) || has_entry(&p.join("plugin.toml"))) {
                found = true;
                check_directory(&p, cfg, strict, report);
                report.kind = "ui_dir".into();
            }
        }
    }
    if !found {
        report.fail("E_INVALID_MANIFEST", &dir.display().to_string(),
            "missing plugin.toml, widget.json, or *.layout.json in directory");
    }
}

pub(super) fn cmd_check(path: &Path, cfg: Option<&Path>, strict: bool, as_json: bool) -> Result<(), String> {
    let mut report = CheckReport { target: path.display().to_string(), ..Default::default() };

    if !path.exists() {
        report.kind = "missing".into();
        report.fail("E_NOT_FOUND", &path.display().to_string(), format!("target does not exist: {}", path.display()));
    } else if path.is_dir() {
        check_directory(path, cfg, strict, &mut report);
    } else if path.file_name().and_then(|s| s.to_str()) == Some("plugin.toml") {
        report.kind = "plugin".into();
        check_plugin_bundle(path, cfg, &mut report);
    } else if is_layout_json(path) {
        report.kind = "layout".into();
        report.layouts_checked = 1;
        super::v2::check_layout_file(path, strict, &mut report);
    } else if is_widget_json(path) {
        report.kind = "widget_manifest".into();
        super::v2::check_widget_manifest_file(path, true, &mut report);
    } else {
        let ext = path.extension().and_then(|e| e.to_str()).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
        match ext.as_str() {
            "html" | "htm" => {
                report.kind = "html".into();
                report.widgets_checked = 1;
                if let Err(err) = check_regular_file_under_limit(path) {
                    report.errors.push(err);
                } else {
                    let html = std::fs::read_to_string(path)
                        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                    let (theme_ok, sdk_ok) = check_widget_html(&html, &path.display().to_string(), &mut report.errors);
                    report.uses_theme_vars = theme_ok;
                    report.uses_imp_widget = sdk_ok;
                }
            }
            "js" | "mjs" => {
                report.kind = "module".into();
                report.widgets_checked = 1;
                if let Err(err) = check_regular_file_under_limit(path) {
                    report.errors.push(err);
                } else {
                    let js = std::fs::read_to_string(path)
                        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
                    check_js_csp_safety(&js, &path.display().to_string(), &mut report.errors);
                }
            }
            _ => {
                report.kind = "unknown".into();
                report.fail("E_BAD_REQUEST", &path.display().to_string(), format!(
                    "unsupported check target '{}' (expected *.layout.json, widget.json, plugin dir, plugin.toml, .html, .htm, .js, or .mjs)",
                    path.display()
                ));
            }
        }
    }

    if strict && !report.warnings.is_empty() {
        for w in report.warnings.clone() { report.fail("E_STRICT_WARNING", &report.target.clone(), w); }
    }
    report.ok = report.errors.is_empty();
    if as_json {
        crate::cli::style::print_json(&report)?;
    } else if report.ok {
        let t = crate::cli::style::Theme::stdout();
        let g = t.glyphs();
        println!(
            "{} {} ({}, {} widget(s), {} layout(s)) {} static UI check OK",
            t.ok(g.ok),
            t.bold(&report.target),
            report.kind,
            report.widgets_checked,
            report.layouts_checked,
            t.dim(g.dash)
        );
    } else {
        let te = crate::cli::style::Theme::stderr();
        eprintln!("{} {} ({})", te.err(te.glyphs().err), te.bold(&report.target), report.kind);
        for err in &report.errors {
            eprintln!("  - {err}");
        }
    }

    if report.ok { Ok(()) } else { Err("imp serve ui check failed".into()) }
}

//! Deterministic, zero-network spec, dashboard UX, trust-ring/taint, parameter, collection-record,
//! and link-cycle validator aligned 1:1 with `specs/views.md`, `specs/blocks.md`, and
//! `clients/web/skills/views/scripts/validate_view.py`.

mod containers;
mod doc;
mod spec;

pub use containers::parse_json_strict_no_dups;
pub use doc::{validate_query_read_scopes, validate_ui_document};
pub use spec::{
    find_forbidden_overlay_key, is_forbidden_canonical_target_ref, is_forbidden_overlay_tag,
    validate_overlay_display_bounds, validate_spec_for_paradigm, validate_view_spec,
    SpecValidationMeta, DECLARED_PROTOCOL_VERBS, FORBIDDEN_OVERLAY_KEYS, FORBIDDEN_OVERLAY_TAGS,
    FORBIDDEN_OVERLAY_TAG_NAMESPACES, FORBIDDEN_OVERLAY_TAG_PREFIXES,
};

use crate::views_model::{
    DataOwnershipSpec, GridPlacement, MountMode, OwnedCollectionSpec, ParamLinkBinding,
    ParamMigration, ParamMigrationOp, ParamType, PerTierLayoutDeltas, RollupAgg, RollupSourceQuery,
    SharedSourceKind, ViewCapabilityManifest, ViewDiagnostic, ViewOrigin, ViewParadigm,
    ViewParamDef, ViewPlacement, ViewSurface, ViewTriggerBudget, ViewTrustRing,
    ViewValidationReport, ERR_CAPABILITY_DENIED, ERR_SHARED_DATA_PROTECTED, ERR_TAINT_BLOCKED,
    ERR_VIEW_LINK_CYCLE, MAX_ACTION_BAR_ITEMS, MAX_BOARD_LANES, MAX_CHART_SERIES, MAX_DOC_ID_LEN,
    MAX_KPIS_PER_STRIP, MAX_NODE_ID_LEN, MAX_OWNED_COLLECTION_ROWS, MAX_PAGE_ID_LEN,
    MAX_PRIMARY_REGIONS_WARN, MAX_QUERY_LIMIT, MAX_ROLLUP_METRICS, MAX_RPC_POLL_MS,
    MAX_SECTION_COLUMNS, MAX_SECTION_NESTING_DEPTH, MAX_SLUG_LEN, MAX_SNAPSHOT_READS,
    MAX_SPLIT_RATIO, MAX_TRIGGER_RUNS_PER_DAY, MAX_TRIGGER_TOKENS_PER_RUN, MAX_VIEW_ATOMS,
    MAX_VIEW_DEPTH, MAX_VIEW_SOURCES, MAX_VIEW_SPEC_BYTES, MAX_VIEW_TABS, MAX_WIDGET_SOURCE_BYTES,
    MIN_RPC_POLL_MS, MIN_SPLIT_RATIO, MIN_TRIGGER_INTERVAL_MS,
};
use impromptu_core::pkg::sha256_hex_bytes;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const PROTO_SEGMENTS: &[&str] = &["__proto__", "prototype", "constructor"];
const DENIED_CAP_PREFIXES: &[&str] = &[
    "shell",
    "agent.spawn",
    "bash",
    "sh",
    "exec",
    "fs.write",
    "web.fetch",
];
const UI_BARE_CAPS: &[&str] = &[
    "ui.read",
    "ui.navigate",
    "ui.select",
    "ui.layout",
    "ui.clipboard",
    "state.read",
    "state.write",
    "plugin.action",
    "agent.spawn",
    "shell",
];
const FORBIDDEN_SANDBOX_CAPS: &[&str] = &["agent.spawn", "shell", "plugin.action"];
const DISALLOWED_CMD_CAPS: &[&str] = &[
    "ui.layout",
    "ui.clipboard",
    "plugin.action",
    "agent.spawn",
    "shell",
];
const SHELL_RESERVED_PAGES: &[&str] = &[
    "settings", "default", "omnibox", "feedback", "back", "thread", "empty",
];
pub(crate) const PROTECTED_DOMAIN_KINDS: &[&str] = &[
    "task",
    "message",
    "actor",
    "knowledge",
    "review",
    "feedback",
    "workbench",
    "workspace",
    "view_class",
    "view_revision",
    "view_instance",
    "view_deletion_journal",
    "ui_construction",
];
const ANTIPATTERN_CHART_TYPES: &[&str] = &[
    "pie",
    "donut",
    "doughnut",
    "radar",
    "spider",
    "gauge",
    "speedometer",
    "3d",
];
const KNOWN_IMP_TAGS: &[&str] = &[
    "imp-avatar",
    "imp-badge",
    "imp-button",
    "imp-callout",
    "imp-canvas-annotator",
    "imp-checkbox",
    "imp-chip",
    "imp-code-block",
    "imp-composer",
    "imp-confirm-gate",
    "imp-decision-card",
    "imp-dialog",
    "imp-diff-view",
    "imp-drawer",
    "imp-error-boundary",
    "imp-feed",
    "imp-field",
    "imp-filter-box",
    "imp-form",
    "imp-frame",
    "imp-grid",
    "imp-icon",
    "imp-input",
    "imp-kbd",
    "imp-kpi",
    "imp-list",
    "imp-markdown",
    "imp-menu",
    "imp-message",
    "imp-meter",
    "imp-nav-stack",
    "imp-omnibox",
    "imp-pane",
    "imp-plot",
    "imp-popover",
    "imp-progress",
    "imp-row",
    "imp-scroll",
    "imp-section",
    "imp-select",
    "imp-sheet",
    "imp-shell",
    "imp-skeleton",
    "imp-sparkline",
    "imp-spinner",
    "imp-split",
    "imp-stack",
    "imp-state-card",
    "imp-statusbar",
    "imp-switch",
    "imp-table",
    "imp-tabs",
    "imp-textarea",
    "imp-toast",
    "imp-toolbar",
    "imp-tooltip",
];
const DISALLOWED_PROP_KEYS: &[&str] = &[
    "innerhtml",
    "outerhtml",
    "srcdoc",
    "srcset",
    "style",
    "sandbox",
    "is",
    "dataset",
    "classlist",
    "attributes",
    "children",
    "childnodes",
    "part",
    "shadowroot",
    "ownerdocument",
    "parentnode",
    "parentelement",
    "data-pane-id",
    "data-tainted",
    "data-node-id",
    "data-slot",
    "data-skeleton",
    "data-safe-work-rect",
    "data-focus-layer",
];

#[derive(Default)]
pub struct Collector {
    pub errors: Vec<ViewDiagnostic>,
    pub warnings: Vec<ViewDiagnostic>,
}

impl Collector {
    pub fn err(
        &mut self,
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
        hint: Option<&str>,
    ) {
        self.errors
            .push(ViewDiagnostic::error(path, code, message, hint));
    }

    pub fn warn(
        &mut self,
        path: impl Into<String>,
        code: impl Into<String>,
        message: impl Into<String>,
        hint: Option<&str>,
    ) {
        self.warnings
            .push(ViewDiagnostic::warning(path, code, message, hint));
    }

    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub fn first_error_summary(&self) -> Option<String> {
        const MAX_SHOWN: usize = 5;
        if self.errors.is_empty() {
            return None;
        }
        let shown: Vec<String> = self
            .errors
            .iter()
            .take(MAX_SHOWN)
            .map(|d| match d.hint.as_deref() {
                Some(h) => format!("{}: {} ({}) [hint: {h}]", d.code, d.message, d.path),
                None => format!("{}: {} ({})", d.code, d.message, d.path),
            })
            .collect();
        let suffix = if self.errors.len() > MAX_SHOWN {
            format!(" (+{} more)", self.errors.len() - MAX_SHOWN)
        } else {
            String::new()
        };
        Some(format!("{}{suffix}", shown.join("; ")))
    }
}

/// Canonicalizes a JSON value with lexicographically sorted object keys and computes its lowercase
/// 64-hex SHA-256 digest (matching `validate_view.py::canonical_spec_sha256`).
pub fn canonical_json_bytes(val: &Value) -> Vec<u8> {
    fn write_canonical(val: &Value, out: &mut String) {
        match val {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => out.push_str(&n.to_string()),
            Value::String(s) => {
                let encoded = serde_json::to_string(s).expect("serialize JSON string");
                out.push_str(&encoded);
            }
            Value::Array(items) => {
                out.push('[');
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    write_canonical(item, out);
                }
                out.push(']');
            }
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                out.push('{');
                for (i, k) in keys.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    let ek = serde_json::to_string(k).expect("serialize JSON key");
                    out.push_str(&ek);
                    out.push(':');
                    write_canonical(&map[*k], out);
                }
                out.push('}');
            }
        }
    }
    let mut buf = String::new();
    write_canonical(val, &mut buf);
    buf.into_bytes()
}

pub fn canonical_spec_sha256(spec: &Value) -> String {
    sha256_hex_bytes(&canonical_json_bytes(spec))
}

pub fn is_proto_segment(raw: &str) -> bool {
    PROTO_SEGMENTS.contains(&raw)
}

pub fn is_valid_slug(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= MAX_SLUG_LEN
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !is_proto_segment(raw)
}

pub fn validate_slug(raw: &str) -> Result<&str, String> {
    if is_valid_slug(raw) {
        Ok(raw)
    } else {
        Err(format!(
            "invalid_slug: slug '{raw}' must match ^[a-z][a-z0-9_-]{{0,47}}$"
        ))
    }
}

pub fn is_valid_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 64
        && !is_proto_segment(raw)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn is_valid_plugin_ident(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && !is_proto_segment(raw)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn is_valid_page_slug(raw: &str) -> bool {
    let Some(suffix) = raw.strip_prefix("v_") else {
        return false;
    };
    suffix
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && raw.len() <= MAX_PAGE_ID_LEN
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        && !SHELL_RESERVED_PAGES.contains(&raw)
        && !SHELL_RESERVED_PAGES.contains(&suffix)
        && !is_proto_segment(suffix)
}

pub fn is_confined_rel_path(raw: &str, suffix: Option<&str>, allow_dir: bool) -> bool {
    let s = raw.trim();
    if s.is_empty()
        || s != raw
        || s.starts_with('/')
        || s.starts_with('\\')
        || s.starts_with('~')
        || s.contains('\\')
        || s.contains(':')
        || s.contains("//")
    {
        return false;
    }
    if let Some(suf) = suffix {
        if !s.ends_with(suf) {
            return false;
        }
    }
    if !allow_dir && s.ends_with('/') {
        return false;
    }
    let trimmed = s.trim_end_matches('/');
    if trimmed.is_empty() {
        return false;
    }
    trimmed.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !is_proto_segment(part)
            && part.bytes().all(|b| (0x21..0x7f).contains(&b))
    })
}

fn is_valid_cap_scope(scope: &str) -> bool {
    let bytes = scope.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 128
        && !scope.contains("..")
        && !scope.split(['.', '/', ':']).any(is_proto_segment)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'/' | b'-'))
}

pub fn is_valid_ui_capability(cap: &str) -> bool {
    if UI_BARE_CAPS.contains(&cap) {
        return true;
    }
    cap.split_once(':').is_some_and(|(base, scope)| {
        matches!(base, "state.read" | "state.write" | "plugin.action") && is_valid_cap_scope(scope)
    })
}

pub fn is_taint_safe_ui_capability(cap: &str) -> bool {
    cap == "ui.read"
        || cap == "state.read"
        || (cap.starts_with("state.read:") && !cap.ends_with(":*") && is_valid_ui_capability(cap))
}

pub fn is_read_only_view_capability(cap: &str) -> bool {
    let c = cap.trim();
    if c.ends_with(":*") {
        return false;
    }
    is_taint_safe_ui_capability(c)
        || matches!(c, "store.read" | "api.read" | "ui.select" | "ui.filter")
        || c.split_once(':').is_some_and(|(base, sc)| {
            matches!(base, "store.read" | "api.read") && is_valid_cap_scope(sc)
        })
}

pub fn is_mutating_capability(cap: &str) -> bool {
    let c = cap.trim();
    matches!(c, "state.write" | "plugin.action" | "agent.spawn" | "shell")
        || c.starts_with("state.write:")
        || c.starts_with("plugin.action:")
        || c.starts_with("store.write")
        || c.starts_with("api.write")
        || c.starts_with("tools.call")
}

/// Clamps `manifest` to strict read-only when `surface_tainted` or `manifest.tainted == Some(true)`
/// (`specs/views.md` §7.1, `packages/services/src/blocks.rs::clamp_tainted_manifest`).
pub fn clamp_tainted_manifest(
    manifest: &ViewCapabilityManifest,
    surface_tainted: bool,
) -> ViewCapabilityManifest {
    let tainted = surface_tainted || manifest.tainted == Some(true);
    if !tainted {
        return ViewCapabilityManifest {
            capabilities: manifest
                .capabilities
                .iter()
                .filter(|c| is_valid_ui_capability(c))
                .cloned()
                .collect(),
            reads: manifest.reads.clone(),
            writes: manifest.writes.clone(),
            tainted: manifest.tainted,
        };
    }
    ViewCapabilityManifest {
        capabilities: manifest
            .capabilities
            .iter()
            .filter(|c| is_taint_safe_ui_capability(c))
            .cloned()
            .collect(),
        reads: manifest.reads.clone(),
        writes: None,
        tainted: Some(true),
    }
}

fn matches_denied_prefix(raw: &str) -> bool {
    DENIED_CAP_PREFIXES.iter().any(|pref| {
        raw == *pref
            || raw.starts_with(&format!("{pref}."))
            || raw.starts_with(&format!("{pref}:"))
            || raw.starts_with(&format!("{pref}/"))
    })
}

fn is_denied_surface_capability(cap: &str) -> bool {
    let low = cap.trim().to_ascii_lowercase();
    if low.is_empty()
        || matches_denied_prefix(&low)
        || low == "plugin.action"
        || low.ends_with(":*")
    {
        return true;
    }
    low.strip_prefix("tools.call:")
        .is_some_and(matches_denied_prefix)
}

pub fn validate_capability_manifest(
    manifest: &ViewCapabilityManifest,
    path: &str,
    tainted_override: bool,
    sandboxed: bool,
    col: &mut Collector,
) -> bool {
    let tainted = tainted_override || manifest.tainted == Some(true);
    for (idx, cap) in manifest.capabilities.iter().enumerate() {
        let cp = format!("{path}.capabilities[{idx}]");
        if is_proto_segment(cap) {
            col.err(
                cp,
                "E_PROTO_KEY",
                format!("prototype capability '{cap}'"),
                None,
            );
        } else if !is_valid_ui_capability(cap) {
            col.err(
                cp,
                ERR_CAPABILITY_DENIED,
                format!("invalid UI capability '{cap}'"),
                Some("Use ui.read, ui.navigate, ui.select, state.read[:scope], state.write[:scope], or plugin.action:<method>."),
            );
        } else if sandboxed
            && (FORBIDDEN_SANDBOX_CAPS.contains(&cap.as_str()) || cap.ends_with(":*"))
        {
            col.err(
                cp,
                ERR_CAPABILITY_DENIED,
                format!("capability '{cap}' is forbidden on sandboxed (Ring 2/3) views"),
                None,
            );
        } else if tainted && !is_taint_safe_ui_capability(cap) {
            col.err(
                cp,
                ERR_TAINT_BLOCKED,
                format!("tainted / Ring 3b manifest cannot grant non-read-only capability '{cap}'"),
                Some("Only 'ui.read' and 'state.read[:<scope>]' survive taint clamping."),
            );
        }
    }
    if let Some(ref reads) = manifest.reads {
        for (idx, s) in reads.iter().enumerate() {
            if s.trim().is_empty() || is_proto_segment(s) {
                col.err(
                    format!("{path}.reads[{idx}]"),
                    "invalid_type",
                    "reads scopes must be non-empty non-prototype strings",
                    None,
                );
            }
        }
    }
    if let Some(ref writes) = manifest.writes {
        for (idx, s) in writes.iter().enumerate() {
            if s.trim().is_empty() || is_proto_segment(s) {
                col.err(
                    format!("{path}.writes[{idx}]"),
                    "invalid_type",
                    "writes scopes must be non-empty non-prototype strings",
                    None,
                );
            }
        }
        if !writes.is_empty() && tainted {
            col.err(
                format!("{path}.writes"),
                ERR_TAINT_BLOCKED,
                "tainted / Ring 3b manifest cannot declare non-empty 'writes'",
                None,
            );
        }
    }
    tainted
}

/// Validates 3-class `DataOwnershipSpec` disjointness, confined paths, and `<= 5,000`-row caps.
pub fn validate_data_ownership(
    ownership: &DataOwnershipSpec,
    path: &str,
    origin: ViewOrigin,
    tainted: bool,
    col: &mut Collector,
) -> BTreeSet<String> {
    let mut store_ids = BTreeSet::new();
    let mut shared_tags = BTreeSet::new();
    let mut shared_tables = BTreeSet::new();
    let mut shared_md = BTreeSet::new();

    for (idx, sr) in ownership.shared_reads.iter().enumerate() {
        let sp = format!("{path}.shared_reads[{idx}]");
        if let Some(ref sid) = sr.store_id {
            if !is_valid_ident(sid) {
                col.err(
                    format!("{sp}.store_id"),
                    "invalid_identifier",
                    format!("invalid store_id '{sid}'"),
                    None,
                );
            } else {
                store_ids.insert(sid.clone());
            }
        } else {
            store_ids.insert("primary".into());
        }
        match sr.kind {
            SharedSourceKind::Nodes => match sr.tags.as_ref() {
                Some(tags) if !tags.is_empty() && tags.iter().all(|t| !t.trim().is_empty()) => {
                    for t in tags {
                        shared_tags.insert(t.clone());
                    }
                }
                _ => col.err(
                    format!("{sp}.tags"),
                    "empty_field",
                    "shared_reads 'nodes' entry requires non-empty tags[]",
                    None,
                ),
            },
            SharedSourceKind::Table => match sr.table.as_deref() {
                Some(tbl) if is_valid_ident(tbl) => {
                    shared_tables.insert(tbl.to_string());
                }
                _ => col.err(
                    format!("{sp}.table"),
                    "invalid_identifier",
                    "shared_reads 'table' requires valid table name",
                    None,
                ),
            },
            SharedSourceKind::Edges => {
                if sr.edge_kind.as_deref().is_none_or(|k| k.trim().is_empty()) {
                    col.err(
                        format!("{sp}.edge_kind"),
                        "empty_field",
                        "shared_reads 'edges' requires non-empty edge_kind",
                        None,
                    );
                }
            }
            SharedSourceKind::Markdown => match sr.path.as_deref() {
                Some(mp) if is_confined_rel_path(mp, None, true) => {
                    shared_md.insert(mp.trim_end_matches('/').to_string());
                }
                _ => col.err(
                    format!("{sp}.path"),
                    "unsafe_path",
                    "shared markdown path must be a confined relative path",
                    None,
                ),
            },
            SharedSourceKind::Rpc => {
                if !sr.endpoint.as_deref().is_some_and(is_safe_api_endpoint) {
                    col.err(
                        format!("{sp}.endpoint"),
                        "invalid_endpoint",
                        "shared_reads 'rpc' requires safe '/api/...' endpoint",
                        None,
                    );
                }
            }
            SharedSourceKind::Events => {}
        }
    }

    if let Some(ref owned) = ownership.owned_data {
        let op = format!("{path}.owned_data");
        let has_writable = owned.has_any_writable();
        if tainted && has_writable {
            col.err(
                &op,
                ERR_TAINT_BLOCKED,
                "tainted / Ring 3b ViewClass cannot declare view-owned writable storage",
                None,
            );
        }
        if let Some(ref sid) = owned.store_id {
            if !is_valid_ident(sid) {
                col.err(
                    format!("{op}.store_id"),
                    "invalid_identifier",
                    format!("invalid owned_data.store_id '{sid}'"),
                    None,
                );
            } else if has_writable {
                store_ids.insert(sid.clone());
            }
        } else if has_writable {
            store_ids.insert("primary".into());
        }

        if let Some(ref colls) = owned.record_collections {
            let mut seen_colls = BTreeSet::new();
            for (ci, coll) in colls.iter().enumerate() {
                let cp = format!("{op}.record_collections[{ci}]");
                if !is_valid_slug(&coll.name) {
                    col.err(
                        format!("{cp}.name"),
                        "invalid_identifier",
                        format!(
                            "collection name '{}' must match ^[a-z][a-z0-9_-]{{0,47}}$",
                            coll.name
                        ),
                        None,
                    );
                } else if PROTECTED_DOMAIN_KINDS.contains(&coll.name.as_str()) {
                    col.err(
                        format!("{cp}.name"),
                        ERR_SHARED_DATA_PROTECTED,
                        format!(
                            "domain kind '{}' cannot be claimed as a view-owned record_collection",
                            coll.name
                        ),
                        None,
                    );
                } else if shared_tags.contains(&coll.name)
                    || shared_tags.contains(&format!("collection:{}", coll.name))
                {
                    col.err(
                        format!("{cp}.name"),
                        "ownership_overlap",
                        format!(
                            "collection '{}' cannot appear in both shared_reads and owned_data",
                            coll.name
                        ),
                        None,
                    );
                } else if !seen_colls.insert(coll.name.clone()) {
                    col.err(
                        format!("{cp}.name"),
                        "duplicate_collection",
                        format!("duplicate record_collection '{}'", coll.name),
                        None,
                    );
                }
                if coll.schema_version < 1 {
                    col.err(
                        format!("{cp}.schema_version"),
                        "invalid_version",
                        "schema_version must be >= 1",
                        None,
                    );
                }
                let mr = coll.max_rows.unwrap_or(MAX_OWNED_COLLECTION_ROWS);
                if !(1..=MAX_OWNED_COLLECTION_ROWS).contains(&mr) {
                    col.err(
                        format!("{cp}.max_rows"),
                        "limit_out_of_range",
                        format!(
                            "view_record max_rows {mr} must be in 1..={MAX_OWNED_COLLECTION_ROWS}"
                        ),
                        None,
                    );
                }
                if coll.fields.is_empty() {
                    col.err(
                        format!("{cp}.fields"),
                        "empty_field",
                        "record_collection requires non-empty fields schema",
                        None,
                    );
                } else {
                    for fname in coll.fields.keys() {
                        if !is_valid_ident(fname) {
                            col.err(
                                format!("{cp}.fields.{fname}"),
                                "invalid_field_schema",
                                format!("invalid collection field identifier '{fname}'"),
                                None,
                            );
                        }
                    }
                }
            }
        }

        if let Some(ref otables) = owned.owned_tables {
            if !otables.is_empty() && !origin.is_compiled_builtin() {
                col.err(
                    format!("{op}.owned_tables"),
                    "unowned_sql_table",
                    "owned_tables requires origin 'plugin' or 'builtin' (use record_collections for user ViewClasses)",
                    None,
                );
            }
            for (ti, tbl) in otables.iter().enumerate() {
                if !is_valid_ident(tbl) {
                    col.err(
                        format!("{op}.owned_tables[{ti}]"),
                        "invalid_identifier",
                        format!("invalid table name '{tbl}'"),
                        None,
                    );
                } else if shared_tables.contains(tbl) {
                    col.err(
                        format!("{op}.owned_tables[{ti}]"),
                        "ownership_overlap",
                        format!("table '{tbl}' overlaps shared_reads"),
                        None,
                    );
                }
            }
        }

        if let Some(ref mpaths) = owned.markdown_paths {
            let mut seen_md = BTreeSet::new();
            for (mi, item) in mpaths.iter().enumerate() {
                let mp = format!("{op}.markdown_paths[{mi}].path");
                if !is_confined_rel_path(&item.path, Some(".md"), false) {
                    col.err(
                        mp,
                        "unsafe_path",
                        format!(
                            "owned markdown path '{}' must be a confined relative '*.md' path",
                            item.path
                        ),
                        None,
                    );
                } else if shared_md.contains(&item.path)
                    || shared_md
                        .iter()
                        .any(|d| item.path.starts_with(&format!("{d}/")))
                {
                    col.err(
                        mp,
                        "ownership_overlap",
                        format!("markdown path '{}' overlaps shared_reads", item.path),
                        None,
                    );
                } else if !seen_md.insert(item.path.clone()) {
                    col.err(
                        mp,
                        "duplicate_path",
                        format!("duplicate owned markdown path '{}'", item.path),
                        None,
                    );
                }
            }
        }
    }

    if let Some(ref ephem) = ownership.ephemeral_keys {
        for (ei, k) in ephem.iter().enumerate() {
            if !is_valid_ident(k) {
                col.err(
                    format!("{path}.ephemeral_keys[{ei}]"),
                    "invalid_identifier",
                    format!("invalid ephemeral key '{k}'"),
                    None,
                );
            }
        }
    }
    store_ids
}

fn is_safe_api_endpoint(ep: &str) -> bool {
    let s = ep.trim();
    s == ep
        && s.starts_with("/api/")
        && !s.contains("..")
        && !s.contains("//")
        && !s.contains('?')
        && !s.contains('#')
        && s.bytes().all(|b| (0x21..0x7f).contains(&b))
}

fn contains_raw_css_color(s: &str) -> bool {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            if prev_ok {
                let mut hex_len = 0usize;
                while i + 1 + hex_len < bytes.len() && bytes[i + 1 + hex_len].is_ascii_hexdigit() {
                    hex_len += 1;
                }
                let next_ok = i + 1 + hex_len >= bytes.len()
                    || !(bytes[i + 1 + hex_len].is_ascii_alphanumeric()
                        || bytes[i + 1 + hex_len] == b'_');
                if next_ok && matches!(hex_len, 3 | 4 | 6 | 8) {
                    return true;
                }
            }
        }
        i += 1;
    }
    let low = s.to_ascii_lowercase();
    for fn_name in ["rgb(", "rgba(", "hsl(", "hsla(", "oklch(", "oklab("] {
        if let Some(pos) = low.find(fn_name) {
            let prev_ok = pos == 0
                || !(low.as_bytes()[pos - 1].is_ascii_alphanumeric()
                    || matches!(low.as_bytes()[pos - 1], b'_' | b'-'));
            if prev_ok {
                return true;
            }
        }
    }
    false
}

fn scan_text_safety(
    s: &str,
    path: &str,
    forbid_external_urls: bool,
    allow_colors: bool,
    col: &mut Collector,
) {
    let low = s.to_ascii_lowercase();
    for dangerous in [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "<script",
        "<iframe",
        "srcdoc=",
    ] {
        if low.contains(dangerous) {
            col.err(
                path,
                "unsafe_content",
                format!("forbidden executable/HTML token '{dangerous}'"),
                None,
            );
            return;
        }
    }
    if forbid_external_urls
        && (low.contains("https://") || low.contains("http://") || low.starts_with("//"))
    {
        col.err(
            path,
            "external_url_denied",
            "external http(s):// URLs are forbidden inside declarative ViewSpec",
            None,
        );
    }
    if !allow_colors && contains_raw_css_color(s) {
        col.err(
            path,
            "raw_color_literal",
            "raw hex/CSS color literals are forbidden; use semantic --imp-* theme tokens",
            None,
        );
    }
}

fn scan_tree(
    val: &Value,
    path: &str,
    depth: usize,
    max_depth: usize,
    forbid_external_urls: bool,
    allow_colors: bool,
    col: &mut Collector,
) {
    if depth > max_depth {
        col.err(
            path,
            "depth_exceeded",
            format!("spec nesting depth {depth} exceeds maximum {max_depth}"),
            None,
        );
        return;
    }
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let cp = format!("{path}.{k}");
                if is_proto_segment(k) {
                    col.err(
                        &cp,
                        "E_PROTO_KEY",
                        format!("prototype key '{k}' is forbidden"),
                        None,
                    );
                    continue;
                }
                scan_tree(
                    v,
                    &cp,
                    depth + 1,
                    max_depth,
                    forbid_external_urls,
                    allow_colors || k == "spec_sha256",
                    col,
                );
            }
        }
        Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                scan_tree(
                    item,
                    &format!("{path}[{i}]"),
                    depth + 1,
                    max_depth,
                    forbid_external_urls,
                    allow_colors,
                    col,
                );
            }
        }
        Value::String(s) => scan_text_safety(s, path, forbid_external_urls, allow_colors, col),
        Value::Number(n) => {
            if n.as_f64().is_none_or(|f| !f.is_finite()) {
                col.err(path, "invalid_number", "number must be finite", None);
            }
        }
        Value::Bool(_) | Value::Null => {}
    }
}

fn check_exact_keys(
    obj: &Map<String, Value>,
    allowed: &[&str],
    required: &[&str],
    path: &str,
    col: &mut Collector,
) {
    for req in required {
        if !obj.contains_key(*req) {
            col.err(
                format!("{path}.{req}"),
                "missing_field",
                format!("required field '{req}' is missing"),
                None,
            );
        }
    }
    for key in obj.keys() {
        if is_proto_segment(key) {
            col.err(
                format!("{path}.{key}"),
                "E_PROTO_KEY",
                format!("prototype key '{key}' is forbidden"),
                None,
            );
        } else if !allowed.contains(&key.as_str()) {
            col.err(
                format!("{path}.{key}"),
                "unknown_field",
                format!("unknown field '{key}'"),
                None,
            );
        }
    }
}

fn require_non_empty_str<'a>(
    obj: &'a Map<String, Value>,
    key: &str,
    path: &str,
    code: &str,
    col: &mut Collector,
) -> Option<&'a str> {
    match obj.get(key).and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => Some(s),
        _ => {
            if obj.contains_key(key) || code != "empty_field" {
                col.err(
                    format!("{path}.{key}"),
                    code,
                    format!("'{key}' must be a non-empty string"),
                    None,
                );
            }
            None
        }
    }
}

fn check_binding_path(
    raw: Option<&Value>,
    path: &str,
    params: &BTreeSet<String>,
    col: &mut Collector,
) {
    let Some(s) = raw.and_then(Value::as_str) else {
        col.err(
            path,
            "invalid_binding_path",
            "binding path must be a non-empty string",
            None,
        );
        return;
    };
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        col.err(
            path,
            "invalid_binding_path",
            format!("invalid binding path '{s}'"),
            None,
        );
        return;
    }
    if let Some(pname) = trimmed.strip_prefix("$params.") {
        if !params.contains(pname) {
            col.err(
                path,
                "unknown_param",
                format!("unknown param '{pname}' in '{s}'"),
                None,
            );
        }
        return;
    }
    let body = trimmed.strip_prefix('$').unwrap_or(trimmed);
    let ok = !body.is_empty()
        && body.split('.').all(|seg| {
            !seg.is_empty()
                && !is_proto_segment(seg)
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        });
    if !ok {
        col.err(
            path,
            "invalid_binding_path",
            format!("unsafe binding path '{s}'"),
            None,
        );
    }
}

fn check_bounded_limit(limit: Option<&Value>, path: &str, max_limit: usize, col: &mut Collector) {
    match limit {
        None | Some(Value::Null) => col.err(
            path,
            "unbounded_query",
            format!("query must declare an explicit integer limit (1..={max_limit})"),
            Some("Add '\"limit\": 100' instead of unbounded scans."),
        ),
        Some(Value::Number(n)) => match n.as_u64() {
            Some(v) if (1..=max_limit as u64).contains(&v) => {}
            _ => col.err(
                path,
                "limit_out_of_range",
                format!("query limit {n} must be an integer between 1 and {max_limit}"),
                None,
            ),
        },
        Some(_) => col.err(
            path,
            "limit_out_of_range",
            format!("query limit must be an integer between 1 and {max_limit}"),
            None,
        ),
    }
}

fn validate_store_read(read: &Value, path: &str, in_snapshot: bool, col: &mut Collector) {
    if let Some(unit) = read.as_str() {
        if !matches!(unit, "HeadSeq" | "AfterCursor" | "SyncMeta") {
            col.err(
                path,
                "invalid_store_read",
                format!("unknown unit StoreRead variant '{unit}'"),
                None,
            );
        }
        return;
    }
    let Some(map) = read.as_object() else {
        col.err(
            path,
            "invalid_store_read",
            "StoreRead must be a single-variant object",
            None,
        );
        return;
    };
    if map.len() != 1 {
        col.err(
            path,
            "invalid_store_read",
            "StoreRead must be a single-variant object",
            None,
        );
        return;
    }
    let Some((variant, body_val)) = map.iter().next() else {
        return;
    };
    let vp = format!("{path}.{variant}");
    let Some(body) = body_val.as_object() else {
        col.err(
            &vp,
            "invalid_store_read",
            format!("StoreRead::{variant} payload must be an object"),
            None,
        );
        return;
    };
    match variant.as_str() {
        "Node" => {
            check_exact_keys(body, &["id"], &["id"], &vp, col);
            require_non_empty_str(body, "id", &vp, "empty_field", col);
        }
        "Nodes" => {
            check_exact_keys(
                body,
                &["owner", "tags", "any_tags", "exclude_tags", "limit"],
                &[],
                &vp,
                col,
            );
            for tkey in ["tags", "any_tags", "exclude_tags"] {
                if let Some(v) = body.get(tkey) {
                    let ok = v.as_array().is_some_and(|arr| {
                        arr.iter()
                            .all(|x| x.as_str().is_some_and(|s| !s.trim().is_empty()))
                    });
                    if !ok {
                        col.err(
                            format!("{vp}.{tkey}"),
                            "invalid_type",
                            format!("'{tkey}' must be an array of non-empty strings"),
                            None,
                        );
                    }
                }
            }
            if let Some(owner) = body.get("owner").filter(|v| !v.is_null()) {
                if owner.as_str().is_none_or(|s| s.trim().is_empty()) {
                    col.err(
                        format!("{vp}.owner"),
                        "invalid_type",
                        "'owner' must be a non-empty string or null",
                        None,
                    );
                }
            }
            check_bounded_limit(
                body.get("limit"),
                &format!("{vp}.limit"),
                MAX_QUERY_LIMIT,
                col,
            );
        }
        "NodeTagEntries" => {
            check_exact_keys(
                body,
                &["id", "tag", "before_ts", "before_id", "limit"],
                &[],
                &vp,
                col,
            );
            check_bounded_limit(
                body.get("limit"),
                &format!("{vp}.limit"),
                MAX_QUERY_LIMIT,
                col,
            );
        }
        "EventsSince" => {
            check_exact_keys(body, &["since_seq", "limit"], &["since_seq"], &vp, col);
            if body.get("since_seq").is_some_and(|v| v.as_u64().is_none()) {
                col.err(
                    format!("{vp}.since_seq"),
                    "invalid_type",
                    "'since_seq' must be a non-negative integer",
                    None,
                );
            }
            check_bounded_limit(
                body.get("limit"),
                &format!("{vp}.limit"),
                MAX_QUERY_LIMIT,
                col,
            );
        }
        "TagCounts" => {
            check_exact_keys(body, &["prefix"], &[], &vp, col);
            if let Some(pref) = body.get("prefix").filter(|v| !v.is_null()) {
                if !pref.is_string() {
                    col.err(
                        format!("{vp}.prefix"),
                        "invalid_type",
                        "'prefix' must be a string or null",
                        None,
                    );
                }
            }
        }
        "Edges" => {
            check_exact_keys(body, &["src", "dst", "kind"], &[], &vp, col);
            let constrained = ["src", "dst", "kind"].iter().any(|k| {
                body.get(*k)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
            });
            if !constrained {
                col.err(
                    &vp,
                    "unbounded_query",
                    "StoreRead::Edges must constrain at least one of 'src', 'dst', or 'kind'",
                    None,
                );
            }
        }
        "TableGet" => {
            check_exact_keys(body, &["table", "pk"], &["table", "pk"], &vp, col);
            if !body
                .get("table")
                .and_then(Value::as_str)
                .is_some_and(is_valid_ident)
            {
                col.err(
                    format!("{vp}.table"),
                    "invalid_identifier",
                    "invalid table identifier",
                    None,
                );
            }
        }
        "TableQuery" => {
            check_exact_keys(body, &["table", "query"], &["table", "query"], &vp, col);
            if !body
                .get("table")
                .and_then(Value::as_str)
                .is_some_and(is_valid_ident)
            {
                col.err(
                    format!("{vp}.table"),
                    "invalid_identifier",
                    "invalid table identifier",
                    None,
                );
            }
            match body.get("query").and_then(Value::as_object) {
                Some(q) => {
                    check_exact_keys(
                        q,
                        &["filters", "order_by", "limit"],
                        &[],
                        &format!("{vp}.query"),
                        col,
                    );
                    check_bounded_limit(
                        q.get("limit"),
                        &format!("{vp}.query.limit"),
                        MAX_QUERY_LIMIT,
                        col,
                    );
                }
                None => col.err(
                    format!("{vp}.query"),
                    "invalid_type",
                    "TableQuery.query must be an object",
                    None,
                ),
            }
        }
        "Snapshot" => {
            if in_snapshot {
                col.err(
                    &vp,
                    "nested_snapshot",
                    "nested StoreRead::Snapshot is forbidden",
                    None,
                );
                return;
            }
            check_exact_keys(body, &["reads"], &["reads"], &vp, col);
            match body.get("reads").and_then(Value::as_array) {
                Some(reads) if reads.is_empty() => {
                    col.err(
                        format!("{vp}.reads"),
                        "empty_field",
                        "Snapshot.reads must be non-empty",
                        None,
                    );
                }
                Some(reads) if reads.len() > MAX_SNAPSHOT_READS => {
                    col.err(
                        format!("{vp}.reads"),
                        "limit_out_of_range",
                        format!(
                            "Snapshot.reads count {} exceeds {MAX_SNAPSHOT_READS}",
                            reads.len()
                        ),
                        None,
                    );
                }
                Some(reads) => {
                    for (ri, sub) in reads.iter().enumerate() {
                        validate_store_read(sub, &format!("{vp}.reads[{ri}]"), true, col);
                    }
                }
                None => {
                    col.err(
                        format!("{vp}.reads"),
                        "invalid_type",
                        "Snapshot.reads must be an array",
                        None,
                    );
                }
            }
        }
        _ => col.err(
            &vp,
            "invalid_store_read",
            format!("unknown StoreRead variant '{variant}'"),
            None,
        ),
    }
}

fn validate_rpc_source(
    rpc: &Value,
    path: &str,
    tainted: bool,
    require_limit: bool,
    col: &mut Collector,
) {
    let Some(map) = rpc.as_object() else {
        col.err(path, "invalid_type", "rpc source must be an object", None);
        return;
    };
    check_exact_keys(
        map,
        &[
            "endpoint",
            "query",
            "plugin",
            "kind",
            "action",
            "payload",
            "rows_path",
            "limit",
            "poll_ms",
        ],
        &[],
        path,
        col,
    );
    let has_ep = map
        .get("endpoint")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_pl = ["plugin", "kind", "action"].iter().any(|k| {
        map.get(*k)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    });
    if has_ep && has_pl {
        col.err(
            path,
            "ambiguous_rpc_source",
            "rpc source must declare either 'endpoint' or 'plugin'+'kind'+'action', not both",
            None,
        );
    } else if !has_ep && !has_pl {
        col.err(
            path,
            "missing_rpc_target",
            "rpc source requires 'endpoint' ('/api/...') or 'plugin'+'kind'+'action'",
            None,
        );
    } else if has_ep {
        if !map
            .get("endpoint")
            .and_then(Value::as_str)
            .is_some_and(is_safe_api_endpoint)
        {
            col.err(
                format!("{path}.endpoint"),
                "invalid_endpoint",
                "rpc endpoint must be a clean same-origin '/api/...' path",
                None,
            );
        }
    } else {
        if tainted {
            col.err(
                path,
                ERR_TAINT_BLOCKED,
                "plugin action rpc source is forbidden on tainted / Ring 3b views",
                None,
            );
        }
        if !map
            .get("plugin")
            .and_then(Value::as_str)
            .is_some_and(is_valid_plugin_ident)
        {
            col.err(
                format!("{path}.plugin"),
                "invalid_identifier",
                "invalid rpc.plugin",
                None,
            );
        }
        if !map
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(is_valid_plugin_ident)
        {
            col.err(
                format!("{path}.kind"),
                "invalid_identifier",
                "invalid rpc.kind",
                None,
            );
        }
        require_non_empty_str(map, "action", path, "empty_field", col);
    }
    let lim_opt = map.get("limit").filter(|v| !v.is_null());
    if require_limit || lim_opt.is_some() {
        check_bounded_limit(lim_opt, &format!("{path}.limit"), MAX_QUERY_LIMIT, col);
    }
    if let Some(poll) = map.get("poll_ms").filter(|v| !v.is_null()) {
        match poll.as_u64() {
            Some(ms) if (MIN_RPC_POLL_MS..=MAX_RPC_POLL_MS).contains(&ms) => {}
            _ => col.err(
                format!("{path}.poll_ms"),
                "poll_out_of_range",
                format!("rpc poll_ms must be in {MIN_RPC_POLL_MS}..={MAX_RPC_POLL_MS}"),
                None,
            ),
        }
    }
}

pub fn parse_param_type(raw: &str) -> Option<ParamType> {
    match raw {
        "string" => Some(ParamType::String),
        "number" => Some(ParamType::Number),
        "boolean" => Some(ParamType::Boolean),
        "string_list" => Some(ParamType::StringList),
        _ => None,
    }
}

pub fn param_value_matches(pt: ParamType, val: &Value) -> bool {
    match pt {
        ParamType::String => val.is_string(),
        ParamType::Number => val.as_f64().is_some_and(f64::is_finite),
        ParamType::Boolean => val.is_boolean(),
        ParamType::StringList => val
            .as_array()
            .is_some_and(|arr| arr.iter().all(Value::is_string)),
    }
}

pub fn validate_params_schema(
    schema: &BTreeMap<String, ViewParamDef>,
    path: &str,
    col: &mut Collector,
) {
    for (name, def) in schema {
        let pp = format!("{path}.{name}");
        if !is_valid_ident(name) {
            col.err(
                &pp,
                "invalid_identifier",
                format!("invalid param name '{name}'"),
                None,
            );
        }
        if let Some(ref dv) = def.default {
            if !dv.is_null() && !param_value_matches(def.param_type, dv) {
                col.err(
                    format!("{pp}.default"),
                    "invalid_param_default",
                    format!("default does not match type '{}'", def.param_type.as_str()),
                    None,
                );
            }
        }
        if let Some(ref evs) = def.enum_values {
            if evs.is_empty() {
                col.err(
                    format!("{pp}.enum"),
                    "empty_field",
                    "param enum must be non-empty",
                    None,
                );
            }
            for ev in evs {
                if !param_value_matches(def.param_type, ev) {
                    col.err(
                        format!("{pp}.enum"),
                        "invalid_param_enum",
                        format!(
                            "enum entry does not match type '{}'",
                            def.param_type.as_str()
                        ),
                        None,
                    );
                }
            }
        }
        if let (Some(lo), Some(hi)) = (def.min, def.max) {
            if !lo.is_finite() || !hi.is_finite() || lo > hi {
                col.err(
                    format!("{pp}.min"),
                    "out_of_range",
                    "param min must be <= max",
                    None,
                );
            }
        }
    }
}

/// Validates and fills defaults for an instance's `param_values` against `params_schema`.
pub fn validate_and_resolve_param_values(
    schema: &BTreeMap<String, ViewParamDef>,
    raw: &Map<String, Value>,
) -> Result<Map<String, Value>, String> {
    let mut resolved = raw.clone();
    for (name, def) in schema {
        if !resolved.contains_key(name) {
            if let Some(ref dv) = def.default {
                if !dv.is_null() {
                    resolved.insert(name.clone(), dv.clone());
                    continue;
                }
            }
            if def.required == Some(true) {
                return Err(format!("missing_param: missing required param '{name}'"));
            }
        }
    }
    for (name, val) in &resolved {
        let Some(def) = schema.get(name) else {
            return Err(format!("unknown_param: unknown instance param '{name}'"));
        };
        if !param_value_matches(def.param_type, val) {
            return Err(format!(
                "invalid_param_value: param '{name}' expects '{}'",
                def.param_type.as_str()
            ));
        }
        if let Some(ref evs) = def.enum_values {
            if !evs.contains(val) {
                return Err(format!(
                    "invalid_param_value: param '{name}' not in declared enum"
                ));
            }
        }
        if def.param_type == ParamType::Number {
            if let Some(n) = val.as_f64() {
                if let Some(lo) = def.min {
                    if n < lo {
                        return Err(format!("out_of_range: param '{name}' ({n}) < min ({lo})"));
                    }
                }
                if let Some(hi) = def.max {
                    if n > hi {
                        return Err(format!("out_of_range: param '{name}' ({n}) > max ({hi})"));
                    }
                }
            }
        }
    }
    Ok(resolved)
}

/// Validates declarative `ParamMigration` entries on `view_class_save`.
pub fn validate_param_migrations(migrations: &[ParamMigration], path: &str, col: &mut Collector) {
    for (idx, m) in migrations.iter().enumerate() {
        let mp = format!("{path}[{idx}]");
        if m.from_version < 1 || m.to_version <= m.from_version {
            col.err(
                &mp,
                "invalid_migration_version",
                format!(
                    "param_migration requires 1 <= from_version ({}) < to_version ({})",
                    m.from_version, m.to_version
                ),
                None,
            );
        }
        if !is_valid_ident(&m.param) {
            col.err(
                format!("{mp}.param"),
                "invalid_identifier",
                format!("param_migration param '{}' is invalid", m.param),
                None,
            );
        }
        match m.op {
            ParamMigrationOp::Rename => match m.to_param.as_deref() {
                Some(dest) if is_valid_ident(dest) && dest != m.param => {}
                Some(dest) => col.err(
                    format!("{mp}.to_param"),
                    "invalid_identifier",
                    format!(
                        "rename migration to_param '{dest}' must be a distinct valid identifier"
                    ),
                    None,
                ),
                None => col.err(
                    format!("{mp}.to_param"),
                    "missing_field",
                    "rename migration requires 'to_param'",
                    None,
                ),
            },
            ParamMigrationOp::SetDefault => match m.default_value.as_ref() {
                Some(dv) if !dv.is_null() => {
                    scan_tree(dv, &format!("{mp}.default_value"), 0, 6, false, true, col);
                }
                _ => col.err(
                    format!("{mp}.default_value"),
                    "missing_field",
                    "set_default migration requires non-null 'default_value'",
                    None,
                ),
            },
            ParamMigrationOp::Drop => {}
            ParamMigrationOp::MapValue => match m.value_map.as_ref() {
                Some(vmap) if !vmap.is_empty() => {
                    for (k, v) in vmap {
                        if is_proto_segment(k) {
                            col.err(
                                format!("{mp}.value_map"),
                                "prototype_key",
                                format!("forbidden key '{k}'"),
                                None,
                            );
                        }
                        scan_tree(v, &format!("{mp}.value_map.{k}"), 0, 6, false, true, col);
                    }
                }
                _ => col.err(
                    format!("{mp}.value_map"),
                    "missing_field",
                    "map_value migration requires a non-empty 'value_map'",
                    None,
                ),
            },
        }
    }
}

fn scalar_map_key(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn apply_single_migration(out: &mut Map<String, Value>, m: &ParamMigration) {
    match m.op {
        ParamMigrationOp::Rename => {
            if let Some(ref dest) = m.to_param {
                if let Some(v) = out.remove(&m.param) {
                    out.entry(dest.clone()).or_insert(v);
                }
            }
        }
        ParamMigrationOp::SetDefault => {
            if !out.contains_key(&m.param) {
                if let Some(ref dv) = m.default_value {
                    out.insert(m.param.clone(), dv.clone());
                }
            }
        }
        ParamMigrationOp::Drop => {
            out.remove(&m.param);
        }
        ParamMigrationOp::MapValue => {
            if let (Some(cur_key), Some(ref vmap)) =
                (out.get(&m.param).and_then(scalar_map_key), &m.value_map)
            {
                if let Some(mapped) = vmap.get(&cur_key) {
                    out.insert(m.param.clone(), mapped.clone());
                }
            }
        }
    }
}

/// Applies declarative `ParamMigration`s from `from_ver` -> `to_ver` (supporting both direct
/// `from_ver -> to_ver` rules and sequential multi-step `v1 -> v2 -> ... -> vK` chains while
/// preserving declaration order within each version step).
pub fn apply_param_migrations(
    current: &Map<String, Value>,
    migrations: &[ParamMigration],
    from_ver: u32,
    to_ver: u32,
) -> Map<String, Value> {
    let mut out = current.clone();
    if from_ver >= to_ver || migrations.is_empty() {
        return out;
    }
    let mut cur_ver = from_ver;
    while cur_ver < to_ver {
        // Prefer the longest valid jump starting at `cur_ver` and landing `<= to_ver` so an
        // explicit `v1 -> v3` migration takes precedence, otherwise step `v1 -> v2 -> v3`.
        let next_ver = migrations
            .iter()
            .filter(|m| {
                m.from_version == cur_ver && m.to_version > cur_ver && m.to_version <= to_ver
            })
            .map(|m| m.to_version)
            .max();
        let Some(target) = next_ver else {
            break;
        };
        for m in migrations {
            if m.from_version == cur_ver && m.to_version == target {
                apply_single_migration(&mut out, m);
            }
        }
        cur_ver = target;
    }
    out
}

pub fn validate_grid(grid: &GridPlacement, path: &str) -> Result<(), String> {
    if grid.col_span < 1 || grid.col_span > 24 || grid.row_span < 1 || grid.row_span > 24 {
        return Err(format!(
            "invalid_grid: {path} requires col_span and row_span in 1..=24"
        ));
    }
    Ok(())
}

pub fn validate_split_ratio(ratio: f64, path: &str) -> Result<(), String> {
    if !ratio.is_finite() || !(MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO).contains(&ratio) {
        return Err(format!(
            "out_of_range: {path} ({ratio}) must be within {MIN_SPLIT_RATIO:.2}..={MAX_SPLIT_RATIO:.2}"
        ));
    }
    Ok(())
}

pub fn validate_tier_deltas(deltas: &PerTierLayoutDeltas) -> Result<(), String> {
    for (tier, delta) in deltas.iter() {
        let tp = format!("placement.tier_deltas.{tier:?}");
        if let Some(ref g) = delta.grid {
            validate_grid(g, &format!("{tp}.grid"))?;
        }
        if let Some(r) = delta.split_ratio {
            validate_split_ratio(r, &format!("{tp}.split_ratio"))?;
        }
        if let Some(ref splits) = delta.split_sizes {
            for (sid, tracks) in splits {
                if !is_valid_ident(sid) {
                    return Err(format!("invalid_identifier: {tp}.splitSizes key '{sid}'"));
                }
                if tracks.is_empty() {
                    return Err(format!(
                        "empty_field: {tp}.splitSizes.{sid} must be non-empty"
                    ));
                }
                for t in tracks {
                    let ok = t.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
                        || t.as_str().is_some_and(|s| !s.trim().is_empty());
                    if !ok {
                        return Err(format!(
                            "invalid_type: {tp}.splitSizes.{sid} has invalid track"
                        ));
                    }
                }
            }
        }
        if let Some(ref muts) = delta.mutations {
            for (mi, m) in muts.iter().enumerate() {
                if let Some(r) = m.ratio {
                    validate_split_ratio(r, &format!("{tp}.mutations[{mi}].ratio"))?;
                }
            }
        }
    }
    Ok(())
}

pub fn validate_placement(surface: ViewSurface, placement: &ViewPlacement) -> Result<(), String> {
    if !is_valid_ident(&placement.workbench_id) {
        return Err(format!(
            "invalid_identifier: workbench_id '{}' must match [A-Za-z0-9_-]{{1,64}}",
            placement.workbench_id
        ));
    }
    if let Some(ref cid) = placement.container_id {
        if !is_valid_ident(cid) {
            return Err(format!(
                "invalid_identifier: container_id '{cid}' is invalid"
            ));
        }
    }
    if let Some(ref grid) = placement.grid {
        validate_grid(grid, "placement.grid")?;
    }
    if let Some(ratio) = placement.split_ratio {
        validate_split_ratio(ratio, "placement.split_ratio")?;
    }
    if surface != ViewSurface::Page && placement.page_nav.is_some() {
        return Err(
            "invalid_page_nav: placement.page_nav is only valid when surface is 'page'".into(),
        );
    }
    if surface != ViewSurface::Page && placement.page_slug.is_some() {
        return Err(
            "invalid_page_slug: placement.page_slug is only valid when surface is 'page'".into(),
        );
    }
    if surface == ViewSurface::Page {
        if placement.page_nav == Some(crate::views_model::PageNavMode::Actions) {
            return Err(
                "invalid_page_nav: placement.page_nav 'actions' is reserved for built-in pages (use 'primary' or 'none')".into(),
            );
        }
        let Some(ref pslug) = placement.page_slug else {
            return Err(
                "invalid_page_slug: surface 'page' requires placement.page_slug ('v_<slug>')"
                    .into(),
            );
        };
        if !is_valid_page_slug(pslug) {
            return Err(format!(
                "invalid_page_slug: page_slug '{pslug}' must match 'v_<key>' (<= {MAX_PAGE_ID_LEN} chars, lowercase, non-reserved)"
            ));
        }
    }
    if let Some(ref td) = placement.tier_deltas {
        validate_tier_deltas(td)?;
    }
    Ok(())
}

/// Rejects self-loops and multi-hop cycles in `link_bindings` with `E_VIEW_LINK_CYCLE`.
pub fn check_param_link_cycles(
    instance_bindings: &BTreeMap<String, Vec<ParamLinkBinding>>,
) -> Result<(), String> {
    check_view_link_cycles(instance_bindings, &BTreeMap::new())
}

/// Rejects self-loops and multi-hop cycles across the combined inter-view reactive graph:
/// - `link_bindings` (`from_instance -> target_instance` parameter flow), and
/// - `follows_selection` (`follower -> {sources}` edges, representing `source -> follower`
///   selection flow)
///
/// Returns deterministic `E_VIEW_LINK_CYCLE` on any cycle (`specs/views.md` 4.3.2).
pub fn check_view_link_cycles(
    instance_bindings: &BTreeMap<String, Vec<ParamLinkBinding>>,
    follows_selection: &BTreeMap<String, BTreeSet<String>>,
) -> Result<(), String> {
    let mut adj: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (owner_id, bindings) in instance_bindings {
        for b in bindings {
            if !is_valid_ident(&b.source_key) || !is_valid_ident(&b.target_param) {
                return Err(
                    "invalid_identifier: link_binding keys must be valid identifiers".into(),
                );
            }
            let src = b.from_instance.as_deref().unwrap_or(owner_id.as_str());
            let dst = b.target_instance.as_deref().unwrap_or(owner_id.as_str());
            if src == dst {
                return Err(format!(
                    "{ERR_VIEW_LINK_CYCLE}: self-referential link_binding on '{src}'"
                ));
            }
            adj.entry(src.to_string())
                .or_default()
                .insert(dst.to_string());
        }
    }
    for (follower, sources) in follows_selection {
        for src in sources {
            if src == follower {
                return Err(format!(
                    "{ERR_VIEW_LINK_CYCLE}: view_instance '{follower}' cannot follow its own selection"
                ));
            }
            adj.entry(src.clone()).or_default().insert(follower.clone());
        }
    }
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    fn dfs(
        node: &str,
        adj: &BTreeMap<String, BTreeSet<String>>,
        state: &mut BTreeMap<String, u8>,
    ) -> bool {
        state.insert(node.to_string(), 1);
        if let Some(nexts) = adj.get(node) {
            for nxt in nexts {
                match state.get(nxt).copied().unwrap_or(0) {
                    1 => return true,
                    0 if dfs(nxt, adj, state) => return true,
                    _ => {}
                }
            }
        }
        state.insert(node.to_string(), 2);
        false
    }
    let nodes: Vec<String> = adj.keys().cloned().collect();
    for n in nodes {
        if state.get(&n).copied().unwrap_or(0) == 0 && dfs(&n, &adj, &mut state) {
            return Err(format!(
                "{ERR_VIEW_LINK_CYCLE}: cyclic inter-view selection/parameter link detected"
            ));
        }
    }
    Ok(())
}

/// Validates a free-form JSON object used in `view_saved_filter` or `view_rollup` rows against
/// prototype pollution, control chars, NaN/Inf, and excessive nesting.
pub fn validate_safe_json_map(map: &Map<String, Value>, path: &str) -> Result<(), String> {
    let mut col = Collector::default();
    let val = Value::Object(map.clone());
    scan_tree(&val, path, 0, 8, false, true, &mut col);
    if let Some(err) = col.first_error_summary() {
        return Err(err);
    }
    Ok(())
}

/// Validates a bounded `RollupSourceQuery` (`1..=MAX_QUERY_LIMIT`, non-empty normalized tags,
/// valid metric IDs/paths, positive optional `bucket_ms`).
pub fn validate_rollup_source_query(q: &RollupSourceQuery) -> Result<(), String> {
    if q.tags.is_empty() {
        return Err("empty_field: source_query.tags must declare at least 1 tag".into());
    }
    for (label, list) in [
        ("tags", Some(&q.tags)),
        ("any_tags", q.any_tags.as_ref()),
        ("exclude_tags", q.exclude_tags.as_ref()),
    ] {
        if let Some(items) = list {
            for raw in items {
                let t = raw.trim();
                if t.is_empty() || is_proto_segment(t) || t.chars().any(char::is_control) {
                    return Err(format!(
                        "invalid_tag: source_query.{label} entry '{raw}' is invalid"
                    ));
                }
            }
        }
    }
    if q.limit < 1 || q.limit > MAX_QUERY_LIMIT {
        return Err(format!(
            "limit_out_of_range: source_query.limit ({}) must be in 1..={MAX_QUERY_LIMIT}",
            q.limit
        ));
    }
    if let Some(ref gb) = q.group_by {
        if !is_valid_dotted_field_path(gb) {
            return Err(format!(
                "invalid_path: source_query.group_by '{gb}' must be a clean dotted field path"
            ));
        }
    }
    if let Some(bms) = q.bucket_ms {
        if bms < 1_000 {
            return Err("out_of_range: source_query.bucket_ms must be >= 1000".into());
        }
        if q.group_by.is_none() {
            return Err(
                "missing_field: source_query.bucket_ms requires source_query.group_by".into(),
            );
        }
    }
    if q.metrics.len() > MAX_ROLLUP_METRICS {
        return Err(format!(
            "limit_out_of_range: source_query.metrics count ({}) exceeds {MAX_ROLLUP_METRICS}",
            q.metrics.len()
        ));
    }
    let mut seen = BTreeSet::new();
    for m in &q.metrics {
        if !is_valid_ident(&m.id) {
            return Err(format!(
                "invalid_identifier: rollup metric id '{}' is invalid",
                m.id
            ));
        }
        if !seen.insert(m.id.as_str()) {
            return Err(format!(
                "duplicate_id: duplicate rollup metric id '{}'",
                m.id
            ));
        }
        match m.agg {
            RollupAgg::Count => {
                if let Some(ref p) = m.path {
                    if !is_valid_dotted_field_path(p) {
                        return Err(format!(
                            "invalid_path: rollup metric '{}' path '{p}' is invalid",
                            m.id
                        ));
                    }
                }
            }
            RollupAgg::Sum | RollupAgg::Avg | RollupAgg::Min | RollupAgg::Max => {
                let Some(ref p) = m.path else {
                    return Err(format!(
                        "missing_field: rollup metric '{}' ({:?}) requires 'path'",
                        m.id, m.agg
                    ));
                };
                if !is_valid_dotted_field_path(p) {
                    return Err(format!(
                        "invalid_path: rollup metric '{}' path '{p}' is invalid",
                        m.id
                    ));
                }
            }
            RollupAgg::Pct => {
                let Some(ref p) = m.path else {
                    return Err(format!(
                        "missing_field: rollup metric '{}' (pct) requires 'path'",
                        m.id
                    ));
                };
                if !is_valid_dotted_field_path(p) {
                    return Err(format!(
                        "invalid_path: rollup metric '{}' path '{p}' is invalid",
                        m.id
                    ));
                }
                if m.match_value.is_none() {
                    return Err(format!(
                        "missing_field: rollup metric '{}' (pct) requires 'match_value'",
                        m.id
                    ));
                }
            }
        }
    }
    Ok(())
}

fn is_valid_dotted_field_path(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.len() > 6 {
        return false;
    }
    parts.iter().all(|seg| {
        !seg.is_empty()
            && !is_proto_segment(seg)
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    })
}

/// Validates mandatory `owns_trigger` budget fields (`specs/views.md` 4.3.3).
pub fn validate_trigger_budget(budget: &ViewTriggerBudget) -> Result<(), String> {
    if budget.min_interval_ms < MIN_TRIGGER_INTERVAL_MS {
        return Err(format!(
            "out_of_range: budget.min_interval_ms ({}) must be >= {MIN_TRIGGER_INTERVAL_MS}",
            budget.min_interval_ms
        ));
    }
    if budget.max_runs_per_day < 1 || budget.max_runs_per_day > MAX_TRIGGER_RUNS_PER_DAY {
        return Err(format!(
            "out_of_range: budget.max_runs_per_day ({}) must be in 1..={MAX_TRIGGER_RUNS_PER_DAY}",
            budget.max_runs_per_day
        ));
    }
    if budget.max_tokens_per_run > MAX_TRIGGER_TOKENS_PER_RUN {
        return Err(format!(
            "out_of_range: budget.max_tokens_per_run ({}) exceeds {MAX_TRIGGER_TOKENS_PER_RUN}",
            budget.max_tokens_per_run
        ));
    }
    Ok(())
}

/// Validates a `view_record` payload against its declared `OwnedCollectionSpec`.
pub fn validate_record_data(
    coll: &OwnedCollectionSpec,
    data: &Map<String, Value>,
) -> Result<(), String> {
    let mut col = Collector::default();
    let val = Value::Object(data.clone());
    scan_tree(&val, "$.data", 0, 8, false, true, &mut col);
    if let Some(err) = col.first_error_summary() {
        return Err(err);
    }
    for (fname, fspec) in &coll.fields {
        if fspec.required == Some(true) && data.get(fname).filter(|v| !v.is_null()).is_none() {
            return Err(format!(
                "missing_field: collection '{}' requires field '{fname}'",
                coll.name
            ));
        }
    }
    for (fname, fval) in data {
        let Some(fspec) = coll.fields.get(fname) else {
            return Err(format!(
                "unknown_field: field '{fname}' is not declared in collection '{}'",
                coll.name
            ));
        };
        if !fval.is_null() && !param_value_matches(fspec.field_type, fval) {
            return Err(format!(
                "invalid_type: field '{fname}' in collection '{}' expects '{}'",
                coll.name,
                fspec.field_type.as_str()
            ));
        }
    }
    Ok(())
}

/// Produces a pure, read-only `ViewValidationReport` (no Store or filesystem mutation).
pub fn validate_standalone_payload(
    payload: &Value,
    paradigm: Option<ViewParadigm>,
    mode: MountMode,
    tainted: bool,
) -> ViewValidationReport {
    let inferred = paradigm.unwrap_or_else(|| {
        if let Some(obj) = payload.as_object() {
            if obj.contains_key("schemaVersion") && obj.contains_key("root") {
                return ViewParadigm::ImpDocV1;
            }
            if obj.contains_key("entry") || obj.contains_key("module_ts") {
                return ViewParadigm::ImpFrameV1;
            }
            if (obj.contains_key("content") || obj.contains_key("path"))
                && !obj.contains_key("atoms")
            {
                return ViewParadigm::ImpMarkdownV1;
            }
        }
        ViewParadigm::ImpViewV1
    });
    let ring = if tainted {
        ViewTrustRing::Ring3b
    } else {
        ViewTrustRing::Ring3a
    };
    let mut col = Collector::default();
    let _ = validate_spec_for_paradigm(inferred, payload, "$", ring, mode, tainted, &mut col);
    let sha = payload.is_object().then(|| canonical_spec_sha256(payload));
    ViewValidationReport {
        ok: col.is_ok(),
        kind: inferred.as_str().to_string(),
        spec_sha256: sha,
        diagnostics: col.errors,
        warnings: col.warnings,
    }
}

/// Strips all mutating actions/commands from a spec to build a read-only `DetachedSnapshot`
/// document (`specs/views.md` §6.4.2 `detach_snapshot`).
pub fn freeze_read_only_snapshot(paradigm: ViewParadigm, spec: &Value) -> Value {
    let mut frozen = spec.clone();
    if let Some(obj) = frozen.as_object_mut() {
        if let Some(actions) = obj.get_mut("actions").and_then(Value::as_object_mut) {
            let keep: BTreeSet<String> = actions
                .iter()
                .filter(|(_, v)| v.get("door").and_then(Value::as_str) == Some("read"))
                .map(|(k, _)| k.clone())
                .collect();
            actions.retain(|k, _| keep.contains(k));
            if let Some(atoms) = obj.get_mut("atoms").and_then(Value::as_array_mut) {
                atoms.retain(|atom| {
                    let kind = atom.get("kind").and_then(Value::as_str).unwrap_or("");
                    if kind == "confirm_gate" {
                        return false;
                    }
                    if kind == "button" {
                        return atom
                            .get("action_id")
                            .and_then(Value::as_str)
                            .is_some_and(|id| keep.contains(id));
                    }
                    true
                });
                for atom in atoms.iter_mut() {
                    if let Some(am) = atom.as_object_mut() {
                        am.remove("move_action");
                        if let Some(ras) = am.get_mut("row_actions").and_then(Value::as_array_mut) {
                            ras.retain(|r| r.as_str().is_some_and(|id| keep.contains(id)));
                        }
                    }
                }
            }
        }
        let kept_cmds: Option<BTreeSet<String>> = match obj.get_mut("commands") {
            Some(Value::Array(arr)) => {
                arr.retain(is_read_only_snapshot_command);
                Some(
                    arr.iter()
                        .filter_map(|c| c.get("id").and_then(Value::as_str).map(str::to_string))
                        .collect(),
                )
            }
            Some(other) => {
                *other = Value::Array(Vec::new());
                Some(BTreeSet::new())
            }
            None => None,
        };
        if let Some(ref keep) = kept_cmds {
            if let Some(root) = obj.get_mut("root") {
                strip_doc_node_commands(root, keep, 0);
            }
            if let Some(nodes) = obj.get_mut("nodes").and_then(Value::as_array_mut) {
                for node in nodes.iter_mut() {
                    strip_doc_node_commands(node, keep, 0);
                }
            }
        }
        if let Some(caps) = obj.get_mut("capabilities") {
            match caps {
                Value::Array(arr) => {
                    arr.retain(|c| c.as_str().is_some_and(is_read_only_view_capability));
                }
                Value::Object(_) => {
                    if let Ok(mf) = serde_json::from_value::<ViewCapabilityManifest>(caps.clone()) {
                        let clamped = clamp_tainted_manifest(&mf, true);
                        if let Ok(v) = serde_json::to_value(clamped) {
                            *caps = v;
                        }
                    }
                }
                _ => {}
            }
        }
        if paradigm == ViewParadigm::ImpFrameV1 {
            obj.remove("module_ts");
            obj.remove("entry");
            obj.insert(
                "frozen_paradigm".into(),
                Value::String("imp.frame@1".into()),
            );
        }
        obj.insert("read_only_snapshot".into(), Value::Bool(true));
    }
    frozen
}

fn is_read_only_snapshot_command(cmd: &Value) -> bool {
    if cmd.get("door").and_then(Value::as_str) != Some("read") {
        return false;
    }
    if cmd
        .get("op")
        .and_then(Value::as_object)
        .is_some_and(|op| op.contains_key("call"))
    {
        return false;
    }
    cmd.get("capabilities")
        .and_then(Value::as_array)
        .is_none_or(|caps| {
            caps.iter()
                .all(|c| c.as_str().is_some_and(is_taint_safe_ui_capability))
        })
}

fn strip_doc_node_commands(node: &mut Value, keep: &BTreeSet<String>, depth: usize) {
    if depth > 64 {
        return;
    }
    let Some(obj) = node.as_object_mut() else {
        return;
    };
    if let Some(on_map) = obj.get_mut("on").and_then(Value::as_object_mut) {
        on_map.retain(|_, binding| match binding.get("command") {
            Some(cid) => cid.as_str().is_some_and(|s| keep.contains(s)),
            None => true,
        });
    }
    if let Some(children) = obj.get_mut("children").and_then(Value::as_array_mut) {
        for child in children.iter_mut() {
            strip_doc_node_commands(child, keep, depth + 1);
        }
    }
    if let Some(tmpl) = obj.get_mut("each").and_then(|e| e.get_mut("template")) {
        strip_doc_node_commands(tmpl, keep, depth + 1);
    }
}

use super::*;

const INTERNAL_VIEWS_SUB_BLOCKS: &[&str] =
    &["views.catalog", "views.host", "views.dashboard", "views.page"];
const MAX_PLUGIN_VIEW_FILES: usize = 64;

pub(super) struct PluginPrebuiltInput<'a> {
    pub(super) name: &'a str,
    pub(super) dir: &'a Path,
    pub(super) ring: ViewTrustRing,
    pub(super) origin: ViewOrigin,
    pub(super) widgets_granted: bool,
    pub(super) embedded: bool,
    pub(super) ui: Option<&'a RawUiSection>,
    pub(super) widgets: &'a [impromptu_core::plugin::WidgetDecl],
    pub(super) paired_blocks: Option<&'a BTreeSet<String>>,
    pub(super) ui_validator: Option<&'a dyn UiManifestValidator>,
}

fn read_confined_regular_file(
    root: &Path,
    rel: &str,
    max_bytes: usize,
    watched: &mut Vec<PathBuf>,
) -> Result<String, String> {
    if root.as_os_str().is_empty() || !is_confined_rel_path(rel, None, false) {
        return Err(format!("unconfined path '{rel}'"));
    }
    if !is_real_dir(root) {
        return Err(format!("root '{}' is not a regular directory", root.display()));
    }
    let canon_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let mut cur = root.to_path_buf();
    let segs: Vec<&str> = rel.split('/').collect();
    for (idx, seg) in segs.iter().enumerate() {
        cur.push(seg);
        let meta = match std::fs::symlink_metadata(&cur) {
            Ok(m) => m,
            Err(e) => {
                watched.push(cur);
                return Err(e.to_string());
            }
        };
        if meta.file_type().is_symlink() {
            watched.push(cur);
            return Err(format!("symlinked path '{rel}' rejected"));
        }
        let last = idx + 1 == segs.len();
        if last {
            watched.push(cur.clone());
            if !meta.is_file() {
                return Err(format!("'{rel}' is not a regular file"));
            }
            if meta.len() > max_bytes as u64 {
                return Err(format!("'{rel}' ({} B) exceeds {max_bytes} B limit", meta.len()));
            }
        } else if !meta.is_dir() {
            return Err(format!("parent segment of '{rel}' is not a directory"));
        }
    }
    let canon_file = std::fs::canonicalize(&cur).map_err(|e| e.to_string())?;
    if !canon_file.starts_with(&canon_root) {
        return Err(format!("'{rel}' escapes root"));
    }
    use std::io::Read as _;
    let mut bytes = Vec::new();
    std::fs::File::open(&canon_file)
        .map_err(|e| e.to_string())?
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > max_bytes {
        return Err(format!("'{rel}' exceeds {max_bytes} B limit"));
    }
    String::from_utf8(bytes).map_err(|_| format!("'{rel}' is not valid UTF-8"))
}

fn sanitize_prebuilt_slug(raw: &str) -> Option<String> {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if out.len() >= MAX_SLUG_LEN {
            break;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '_' | '-') && !out.is_empty() {
            out.push(ch);
        } else if matches!(ch, '.' | ' ' | '/') && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with(['-', '_']) {
        out.pop();
    }
    if out.is_empty() {
        return None;
    }
    if !out.as_bytes()[0].is_ascii_lowercase() {
        out.insert_str(0, "v-");
        out.truncate(MAX_SLUG_LEN);
    }
    is_valid_slug(&out).then_some(out)
}

fn claim_plugin_slug(
    plugin: &str,
    candidates: &[Option<String>],
    claimed_ids: &mut BTreeSet<String>,
) -> Option<(String, String)> {
    for slug in candidates.iter().flatten() {
        if !is_valid_slug(slug) {
            continue;
        }
        let cid = format!("{plugin}.{slug}");
        if claimed_ids.insert(cid.clone()) {
            return Some((cid, slug.clone()));
        }
    }
    if let Some(base) = candidates.iter().flatten().find(|s| is_valid_slug(s)) {
        let mut trimmed = base.clone();
        trimmed.truncate(MAX_SLUG_LEN.saturating_sub(5));
        let fallback = format!("{trimmed}-view");
        if is_valid_slug(&fallback) {
            let cid = format!("{plugin}.{fallback}");
            if claimed_ids.insert(cid.clone()) {
                return Some((cid, fallback));
            }
        }
    }
    None
}

fn view_file_stem(rel: &str) -> Option<String> {
    let fname = rel.rsplit('/').next()?;
    let stem = fname
        .strip_suffix(".view.json")
        .or_else(|| fname.strip_suffix(".doc.json"))
        .or_else(|| fname.strip_suffix(".json"))
        .or_else(|| fname.strip_suffix(".md"))?;
    sanitize_prebuilt_slug(stem)
}

fn is_chrome_only_modes(modes: &[String]) -> bool {
    let has_chrome = modes.iter().any(|m| m.trim() == "chrome");
    has_chrome
        && modes
            .iter()
            .all(|m| matches!(m.trim(), "chrome" | "glance" | ""))
}

fn surfaces_from_display_modes(modes: &[String], declarative: bool) -> Vec<ViewSurface> {
    if declarative && modes.is_empty() {
        return ViewSurface::default_supported().to_vec();
    }
    let mut out = Vec::new();
    let push = |v: &mut Vec<ViewSurface>, s: ViewSurface| {
        if !v.contains(&s) { v.push(s); }
    };
    for m in modes {
        match m.trim() {
            "inline" => push(&mut out, ViewSurface::Inline),
            "pane" | "drawer" | "float" | "fullscreen" | "pip" => push(&mut out, ViewSurface::Pane),
            "glance" => push(&mut out, ViewSurface::Glance),
            _ => {}
        }
    }
    if declarative {
        for s in [ViewSurface::Grid, ViewSurface::Pane, ViewSurface::Inline, ViewSurface::Split, ViewSurface::Page] {
            push(&mut out, s);
        }
    } else if !modes.iter().any(|m| m.trim() == "chrome") {
        if out.is_empty() { push(&mut out, ViewSurface::Pane); }
        push(&mut out, ViewSurface::Grid);
    }
    out
}

fn size_slot_from_list(slots: &[String], default: SizeSlot) -> SizeSlot {
    for s in slots {
        match s.trim() {
            "sm" => return SizeSlot::Sm,
            "md" => return SizeSlot::Md,
            "lg" => return SizeSlot::Lg,
            _ => {}
        }
    }
    default
}

fn derive_view_spec_metadata(
    spec: &Value,
    ring: ViewTrustRing,
    tainted_override: bool,
    extra_caps: Option<&RawCapabilities>,
) -> (
    BTreeMap<String, ViewParamDef>,
    ViewCapabilityManifest,
    DataOwnershipSpec,
    bool,
) {
    let spec_tainted = tainted_override
        || ring == ViewTrustRing::Ring3b
        || ["tainted", "surfaceTainted", "surface_tainted"]
            .iter()
            .any(|k| spec.get(*k).and_then(Value::as_bool) == Some(true));
    let mut params_schema = BTreeMap::new();
    if let Some(pmap) = spec.get("params").and_then(Value::as_object) {
        for (name, pdef) in pmap {
            let Some(pt) = pdef
                .get("type")
                .and_then(Value::as_str)
                .and_then(parse_param_type)
            else {
                continue;
            };
            params_schema.insert(
                name.clone(),
                ViewParamDef {
                    param_type: pt,
                    default: pdef.get("default").filter(|v| !v.is_null()).cloned(),
                    required: None,
                    enum_values: None,
                    min: None,
                    max: None,
                    url: pdef.get("url").and_then(Value::as_bool),
                    label: Some(name.replace('_', " ")),
                    description: None,
                },
            );
        }
    }
    let sandboxed = !ring.is_first_party();
    let mut caps: Vec<String> = Vec::new();
    let mut push_cap = |raw: &str| {
        let c = raw.trim();
        if c.is_empty() || !is_valid_ui_capability(c) {
            return;
        }
        if sandboxed
            && (matches!(c, "agent.spawn" | "shell" | "plugin.action") || c.ends_with(":*"))
        {
            return;
        }
        if spec_tainted && !is_taint_safe_ui_capability(c) {
            return;
        }
        if !caps.iter().any(|x| x == c) {
            caps.push(c.to_string());
        }
    };
    if let Some(arr) = spec.get("capabilities").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            let mapped = match v.trim() {
                "store.read" | "store.read:nodes" | "store.read:tables" | "store.read:events" => {
                    "state.read"
                }
                other => other,
            };
            push_cap(mapped);
        }
    } else if let Some(arr) = spec
        .pointer("/capabilities/capabilities")
        .and_then(Value::as_array)
    {
        for v in arr.iter().filter_map(Value::as_str) {
            push_cap(v);
        }
    }
    if let Some(ec) = extra_caps {
        for c in &ec.capabilities {
            if !crate::validate::is_mutating_capability(c) {
                push_cap(c);
            }
        }
    }
    let mut shared_reads = Vec::new();
    let mut reads = Vec::new();
    if let Some(sources) = spec.get("sources").and_then(Value::as_object) {
        for src in sources.values() {
            if let Some(tags) = src
                .pointer("/read/Nodes/tags")
                .or_else(|| src.pointer("/read/NodeTagEntries/tags"))
                .and_then(Value::as_array)
            {
                let ts: Vec<String> = tags
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .collect();
                if !ts.is_empty() {
                    for t in &ts {
                        if !reads.contains(t) {
                            reads.push(t.clone());
                        }
                    }
                    shared_reads.push(SharedSourceRef {
                        kind: SharedSourceKind::Nodes,
                        tags: Some(ts),
                        table: None,
                        edge_kind: None,
                        path: None,
                        endpoint: None,
                        store_id: None,
                        description: None,
                    });
                    push_cap("state.read");
                }
            } else if let Some(tbl) = src
                .pointer("/read/TableQuery/table")
                .or_else(|| src.pointer("/read/TableGet/table"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_ident(s))
            {
                if !reads.iter().any(|r| r == tbl) {
                    reads.push(tbl.to_string());
                }
                shared_reads.push(SharedSourceRef {
                    kind: SharedSourceKind::Table,
                    tags: None,
                    table: Some(tbl.to_string()),
                    edge_kind: None,
                    path: None,
                    endpoint: None,
                    store_id: None,
                    description: None,
                });
                push_cap("state.read");
            } else if src.pointer("/read/EventsSince").is_some() {
                shared_reads.push(SharedSourceRef {
                    kind: SharedSourceKind::Events,
                    tags: None,
                    table: None,
                    edge_kind: None,
                    path: None,
                    endpoint: None,
                    store_id: None,
                    description: None,
                });
                push_cap("state.read");
            } else if let Some(ep) = src
                .pointer("/rpc/endpoint")
                .or_else(|| src.pointer("/rpc/method"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !shared_reads.iter().any(|sr| sr.kind == SharedSourceKind::Rpc && sr.endpoint.as_deref() == Some(ep)) {
                    shared_reads.push(SharedSourceRef {
                        kind: SharedSourceKind::Rpc,
                        tags: None,
                        table: None,
                        edge_kind: None,
                        path: None,
                        endpoint: Some(ep.to_string()),
                        store_id: None,
                        description: None,
                    });
                }
            }
        }
    }
    let add_shared_from_caps = shared_reads.is_empty();
    for c in &caps {
        if let Some(sc) = c.strip_prefix("state.read:") {
            let sc = sc.trim().trim_end_matches(":*");
            if !sc.is_empty() && sc != "*" && !reads.iter().any(|r| r == sc) {
                reads.push(sc.to_string());
                if add_shared_from_caps {
                    shared_reads.push(SharedSourceRef {
                        kind: SharedSourceKind::Nodes,
                        tags: Some(vec![sc.to_string()]),
                        table: None,
                        edge_kind: None,
                        path: None,
                        endpoint: None,
                        store_id: None,
                        description: Some(format!("Declared state.read scope '{sc}'")),
                    });
                }
            }
        }
    }
    if !caps.iter().any(|c| c == "ui.read") {
        caps.insert(0, "ui.read".into());
    }
    let mut manifest = ViewCapabilityManifest {
        capabilities: caps,
        reads: (!reads.is_empty()).then_some(reads),
        writes: None,
        tainted: spec_tainted.then_some(true),
    };
    if spec_tainted {
        manifest = clamp_tainted_manifest(&manifest, true);
        if manifest.capabilities.is_empty() {
            manifest.capabilities.push("ui.read".into());
        }
    }
    let ownership = DataOwnershipSpec {
        shared_reads,
        owned_data: None,
        ephemeral_keys: None,
    };
    (params_schema, manifest, ownership, spec_tainted)
}

fn clamp_raw_view_spec_for_taint(spec: &mut Value) {
    let Some(obj) = spec.as_object_mut() else {
        return;
    };
    obj.insert("tainted".into(), json!(true));
    if let Some(caps) = obj.get_mut("capabilities").and_then(Value::as_array_mut) {
        caps.retain(|v| v.as_str().is_some_and(is_taint_safe_ui_capability));
    }
    if let Some(acts) = obj.get_mut("actions").and_then(Value::as_object_mut) {
        acts.retain(|_, a| {
            a.get("door").and_then(Value::as_str) == Some("read")
                && a.get("kind").and_then(Value::as_str).is_none_or(|k| {
                    matches!(k, "navigate" | "open_url" | "filter" | "select")
                })
                && a.get("capability")
                    .and_then(Value::as_str)
                    .is_none_or(is_taint_safe_ui_capability)
        });
    }
    let kept: BTreeSet<String> = obj
        .get("actions")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(atoms) = obj.get_mut("atoms").and_then(Value::as_array_mut) {
        clamp_atoms_for_taint(atoms, &kept);
        if atoms.is_empty() {
            atoms.push(json!({
                "kind": "text",
                "id": "read-only-notice",
                "variant": "muted",
                "template": "Read-only view: mutating actions were removed."
            }));
        }
    }
}

fn clamp_atoms_for_taint(atoms: &mut Vec<Value>, kept: &BTreeSet<String>) {
    atoms.retain_mut(|a| {
        let Some(ao) = a.as_object_mut() else { return true };
        match ao.get("kind").and_then(Value::as_str) {
            Some("button" | "confirm_gate") => {
                return ao.get("action_id").and_then(Value::as_str).is_some_and(|id| kept.contains(id));
            }
            Some("action_bar") => {
                let Some(items) = ao.get_mut("items").and_then(Value::as_array_mut) else { return false };
                items.retain(|it| it.get("action_id").and_then(Value::as_str).is_some_and(|id| kept.contains(id)));
                return !items.is_empty();
            }
            Some("section") => {
                let Some(kids) = ao.get_mut("atoms").and_then(Value::as_array_mut) else { return false };
                clamp_atoms_for_taint(kids, kept);
                return !kids.is_empty();
            }
            Some("tabs") => {
                let Some(tabs) = ao.get_mut("tabs").and_then(Value::as_array_mut) else { return false };
                tabs.retain_mut(|t| {
                    let Some(kids) = t.get_mut("atoms").and_then(Value::as_array_mut) else { return false };
                    clamp_atoms_for_taint(kids, kept);
                    !kids.is_empty()
                });
                if tabs.is_empty() { return false; }
                let first = tabs[0].get("id").and_then(Value::as_str).map(str::to_string);
                let ids: BTreeSet<String> = tabs.iter().filter_map(|t| t.get("id").and_then(Value::as_str).map(str::to_string)).collect();
                if ao.get("default_tab").and_then(Value::as_str).is_some_and(|d| !ids.contains(d)) {
                    if let Some(f) = first { ao.insert("default_tab".into(), json!(f)); }
                }
                return true;
            }
            _ => {}
        }
        if let Some(ra) = ao.get_mut("row_actions").and_then(Value::as_array_mut) {
            ra.retain(|v| v.as_str().is_some_and(|id| kept.contains(id)));
        }
        if ao.get("move_action").and_then(Value::as_str).is_some_and(|id| !kept.contains(id)) {
            ao.remove("move_action");
        }
        true
    });
}

fn verify_and_build_declarative_class(
    inp: DeclarativeClassInput<'_>,
) -> Result<ViewClassRecord, String> {
    let mut spec = inp.spec;
    let base_tainted = inp.ring == ViewTrustRing::Ring3b
        || ["tainted", "surfaceTainted", "surface_tainted"]
            .iter()
            .any(|k| spec.get(*k).and_then(Value::as_bool) == Some(true));
    if base_tainted && inp.paradigm == ViewParadigm::ImpViewV1 {
        clamp_raw_view_spec_for_taint(&mut spec);
    }
    let mut col = Collector::default();
    let meta = validate_spec_for_paradigm_with_validator(
        &SpecValidationInput {
            paradigm: inp.paradigm,
            spec: &spec,
            path: "$.spec",
            ring: inp.ring,
            mode: MountMode::Widget,
            tainted: base_tainted,
        },
        inp.ui_validator,
        &mut col,
    );
    if !col.errors.is_empty() {
        let summary = col
            .errors
            .iter()
            .take(2)
            .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(summary);
    }
    let eff_tainted = base_tainted || meta.tainted;
    let eff_ring = if eff_tainted && inp.origin == ViewOrigin::User {
        ViewTrustRing::Ring3b
    } else {
        inp.ring
    };
    let (params_schema, capabilities, data_ownership, _) =
        derive_view_spec_metadata(&spec, eff_ring, eff_tainted, inp.extra_caps);
    let title = inp
        .title_override
        .filter(|s| !s.trim().is_empty())
        .or_else(|| spec.get("title").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(inp.slug)
        .to_string();
    let description = inp
        .description
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| title.clone());
    let icon = inp
        .icon
        .map(str::trim)
        .filter(|s| is_valid_ident(s))
        .unwrap_or("eye")
        .to_string();
    validate_projected_page_class(ProjectedPageValidationInput {
        origin: inp.origin,
        ring: eff_ring,
        paradigm: inp.paradigm,
        widgets_granted: inp.widgets_granted,
        tainted: eff_tainted,
        allow_tainted: true,
        allow_user_origin: inp.origin == ViewOrigin::User,
        title: &title,
        frame_entry: None,
        spec: &spec,
        capabilities: &capabilities,
        data_ownership: &data_ownership,
        params_schema: &params_schema,
        ui_validator: inp.ui_validator,
    })
    .map_err(|e| e.to_string())?;
    let spec_sha256 = canonical_spec_sha256(&spec);
    let class = ViewClassBody {
        id: inp.class_id.to_string(),
        slug: inp.slug.to_string(),
        title,
        description,
        icon,
        origin: inp.origin,
        plugin: inp.plugin.map(str::to_string),
        paradigm: inp.paradigm,
        class_version: 1,
        lkg_version: 1,
        prev_version: None,
        staged_version: None,
        spec,
        spec_sha256,
        disk_mirror_path: inp.disk_mirror_path.map(str::to_string),
        params_schema,
        param_migrations: None,
        capabilities: capabilities.clone(),
        granted_manifest: capabilities,
        data_ownership,
        federated_store_badge: None,
        page: None,
        supported_surfaces: inp.supported_surfaces,
        default_size_slot: inp.default_size_slot,
        ring: eff_ring,
        trust: eff_ring.required_browser_trust(),
        tainted: eff_tainted,
        lifecycle: ViewClassLifecycle::Active,
        trash_expires_ms: None,
        deletion_journal_id: None,
        promoted_from: None,
    };
    Ok(ViewClassRecord {
        node_version: 1,
        owner: inp.owner.to_string(),
        updated_at_ms: 0,
        class,
    })
}

struct DeclarativeClassInput<'a> {
    class_id: &'a str,
    slug: &'a str,
    plugin: Option<&'a str>,
    owner: &'a str,
    origin: ViewOrigin,
    ring: ViewTrustRing,
    widgets_granted: bool,
    paradigm: ViewParadigm,
    spec: Value,
    title_override: Option<&'a str>,
    description: Option<&'a str>,
    icon: Option<&'a str>,
    extra_caps: Option<&'a RawCapabilities>,
    disk_mirror_path: Option<&'a str>,
    supported_surfaces: Vec<ViewSurface>,
    default_size_slot: SizeSlot,
    ui_validator: Option<&'a dyn UiManifestValidator>,
}

fn parse_declarative_file(
    root: &Path,
    rel: &str,
    paradigm: ViewParadigm,
    watched: &mut Vec<PathBuf>,
) -> Result<Value, String> {
    let max_bytes = match paradigm {
        ViewParadigm::ImpViewV1 => MAX_VIEW_SPEC_BYTES,
        ViewParadigm::ImpDocV1 => 98_304,
        ViewParadigm::ImpMarkdownV1 => MAX_WIDGET_SOURCE_BYTES,
        _ => return Err("unsupported declarative paradigm".into()),
    };
    let raw = read_confined_regular_file(root, rel, max_bytes, watched)?;
    if paradigm == ViewParadigm::ImpMarkdownV1 && rel.ends_with(".md") {
        let title = view_file_stem(rel).unwrap_or_else(|| "notes".into());
        return Ok(json!({ "v": 1, "title": title, "content": raw }));
    }
    if !rel.ends_with(".json") {
        return Err(format!("declarative spec '{rel}' must be a .json file"));
    }
    crate::validate::parse_json_strict_no_dups(&raw)
        .map_err(|e| format!("malformed JSON in '{rel}': {e}"))
}

fn collect_confined_view_json_files(
    plugin_dir: &Path,
    rel_dir: &str,
    watched: &mut Vec<PathBuf>,
) -> Vec<String> {
    if plugin_dir.as_os_str().is_empty() || !is_real_dir(plugin_dir) {
        return Vec::new();
    }
    let mut dir = plugin_dir.to_path_buf();
    for seg in rel_dir.split('/') {
        dir.push(seg);
        match std::fs::symlink_metadata(&dir) {
            Ok(m) if !m.file_type().is_symlink() && m.is_dir() => {}
            _ => {
                watched.push(dir);
                return Vec::new();
            }
        }
    }
    watched.push(dir.clone());
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let name_os = ent.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".view.json") {
            continue;
        }
        out.push(format!("{rel_dir}/{name}"));
    }
    out.sort();
    out.truncate(MAX_PLUGIN_VIEW_FILES);
    out
}

fn is_safe_plugin_frame_asset(plugin_dir: &Path, rel: &str) -> bool {
    if plugin_dir.as_os_str().is_empty()
        || !is_confined_rel_path(rel, None, false)
        || !(rel.ends_with(".js") || rel.ends_with(".mjs"))
    {
        return false;
    }
    let candidate = if rel.starts_with("ui/") || rel.starts_with("assets/") {
        rel.to_string()
    } else {
        format!("assets/{rel}")
    };
    let mut cur = plugin_dir.to_path_buf();
    for seg in candidate.split('/') {
        cur.push(seg);
        let Ok(m) = std::fs::symlink_metadata(&cur) else {
            return false;
        };
        if m.file_type().is_symlink() {
            return false;
        }
    }
    cur.is_file()
}

pub(super) fn project_plugin_prebuilt_views(
    inp: &PluginPrebuiltInput<'_>,
    claimed_block_kinds: &mut BTreeSet<String>,
    claimed_ids: &mut BTreeSet<String>,
    classes: &mut Vec<ViewClassRecord>,
    watched: &mut Vec<PathBuf>,
) {
    if !inp.ring.is_first_party() && !inp.widgets_granted {
        return;
    }
    let owner = format!("plugin:{}", inp.name);
    let prefix = format!("{}.", inp.name);
    let norm_prefix = format!("{}.", inp.name.trim().to_ascii_lowercase().replace('-', "_"));
    let has_dir = !inp.dir.as_os_str().is_empty();
    let mut consumed_specs = BTreeSet::new();

    // 0. Manifest-declared `[[ui.views]]` (`origin = "plugin"`, `imp.view@1` or `imp.doc@1`).
    if let Some(ui) = inp.ui {
        for (idx, raw_decl) in ui.views.iter().take(MAX_PLUGIN_VIEW_FILES).enumerate() {
            let decl = match serde_json::from_value::<RawUiViewDecl>(raw_decl.clone()) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("[impromptu-views] warning: skipping invalid [[ui.views]][{idx}] in '{}': {e}", inp.name);
                    continue;
                }
            };
            let slug = decl.id.trim();
            let sref = decl.spec_ref.trim();
            let pdm = match decl.paradigm.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("imp.view@1") {
                "imp.view@1" => ViewParadigm::ImpViewV1,
                "imp.doc@1" => ViewParadigm::ImpDocV1,
                other => {
                    eprintln!("[impromptu-views] warning: skipping [[ui.views]] '{slug}' in '{}': unsupported paradigm '{other}'", inp.name);
                    continue;
                }
            };
            if !is_valid_slug(slug) || sref.is_empty() || !sref.ends_with(".json") {
                eprintln!("[impromptu-views] warning: skipping invalid [[ui.views]] '{slug}' ('{sref}') in '{}'", inp.name);
                continue;
            }
            let norm_sref = if sref.starts_with("ui/") || sref.starts_with("assets/") || sref.starts_with("widgets/") {
                sref.to_string()
            } else {
                format!("assets/{sref}")
            };
            consumed_specs.insert(sref.to_string());
            consumed_specs.insert(norm_sref.clone());
            if !has_dir {
                continue;
            }
            let page_target = decl.page.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if page_target == Some(PLUGIN_NAME) && inp.name == PLUGIN_NAME {
                continue;
            }
            let spec = match parse_declarative_file(inp.dir, &norm_sref, pdm, watched) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("[impromptu-views] warning: skipping invalid [[ui.views]] '{sref}' in '{}': {e}", inp.name);
                    continue;
                }
            };
            let mut surfs = Vec::new();
            for s in &decl.surfaces {
                let parsed = match s.trim() {
                    "inline" => Some(ViewSurface::Inline),
                    "split" => Some(ViewSurface::Split),
                    "pane" => Some(ViewSurface::Pane),
                    "grid" => Some(ViewSurface::Grid),
                    "page" => Some(ViewSurface::Page),
                    "glance" => Some(ViewSurface::Glance),
                    _ => None,
                };
                if let Some(vs) = parsed {
                    if !surfs.contains(&vs) { surfs.push(vs); }
                }
            }
            if surfs.is_empty() {
                surfs = ViewSurface::default_supported().to_vec();
            }
            let slot = match decl.default_size_slot.as_deref().map(str::trim) {
                Some("sm") => SizeSlot::Sm,
                Some("md") => SizeSlot::Md,
                Some("lg") => SizeSlot::Lg,
                _ if page_target.is_some() => SizeSlot::Lg,
                _ => SizeSlot::Md,
            };
            let (cid, eff_slug, page_idx) = if let Some(pid) = page_target {
                let target_cid = format!("{}.{pid}", inp.name);
                let Some(i) = classes.iter().position(|r| r.class.id == target_cid && r.class.page.is_some()) else {
                    eprintln!("[impromptu-views] warning: skipping [[ui.views]] '{slug}' in '{}': unknown page '{pid}'", inp.name);
                    continue;
                };
                (target_cid, pid.to_string(), Some(i))
            } else {
                let mut tmp_ids = claimed_ids.clone();
                let Some((c, s)) = claim_plugin_slug(inp.name, &[Some(slug.to_string())], &mut tmp_ids) else {
                    continue;
                };
                (c, s, None)
            };
            let title_ov = spec
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| decl.title.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_string));
            match verify_and_build_declarative_class(DeclarativeClassInput {
                class_id: &cid,
                slug: &eff_slug,
                plugin: Some(inp.name),
                owner: &owner,
                origin: ViewOrigin::Plugin,
                ring: inp.ring,
                widgets_granted: inp.widgets_granted,
                paradigm: pdm,
                spec,
                title_override: title_ov.as_deref(),
                description: decl.description.as_deref(),
                icon: decl.icon.as_deref(),
                extra_caps: None,
                disk_mirror_path: None,
                supported_surfaces: surfs,
                default_size_slot: slot,
                ui_validator: inp.ui_validator,
            }) {
                Ok(mut rec) => {
                    if let Some(i) = page_idx {
                        if let Some(mut pg) = classes[i].class.page.clone() {
                            let ps = pdm.as_str().to_string();
                            if !pg.representations.contains(&ps) {
                                pg.representations.push(ps);
                            }
                            rec.class.page = Some(pg);
                        }
                        for (k, v) in classes[i].class.params_schema.clone() {
                            rec.class.params_schema.entry(k).or_insert(v);
                        }
                        classes[i] = rec;
                    } else {
                        claimed_ids.insert(cid);
                        classes.push(rec);
                    }
                }
                Err(e) => eprintln!("[impromptu-views] warning: skipping invalid [[ui.views]] '{sref}' in '{}': {e}", inp.name),
            }
        }
    }

    // 1. Declarative `spec_ref` representations and standalone non-chrome `[[ui.blocks]]`.
    if let Some(ui) = inp.ui {
        for blk in &ui.blocks {
            let kind = blk.kind.trim();
            let Some(local) = kind
                .strip_prefix(&prefix)
                .or_else(|| kind.strip_prefix(&norm_prefix))
            else {
                continue;
            };
            if local.is_empty()
                || !claimed_block_kinds.insert(kind.to_string())
                || (inp.name == PLUGIN_NAME && INTERNAL_VIEWS_SUB_BLOCKS.contains(&kind))
            {
                continue;
            }
            let is_paired = inp.paired_blocks.is_some_and(|s| s.contains(kind));
            let mut surfaced_block_id = false;
            for rep in &blk.representations {
                let decl_pdm = match rep.paradigm.trim() {
                    "imp.view@1" => Some(ViewParadigm::ImpViewV1),
                    "imp.doc@1" => Some(ViewParadigm::ImpDocV1),
                    "imp.markdown@1" => Some(ViewParadigm::ImpMarkdownV1),
                    _ => None,
                };
                let Some(pdm) = decl_pdm else {
                    continue;
                };
                let Some(sref) = rep.spec_ref.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let norm_sref = if sref.starts_with("ui/")
                    || sref.starts_with("assets/")
                    || sref.starts_with("widgets/")
                {
                    sref.to_string()
                } else {
                    format!("assets/{sref}")
                };
                consumed_specs.insert(sref.to_string());
                consumed_specs.insert(norm_sref.clone());
                if !has_dir {
                    continue;
                }
                let spec = match parse_declarative_file(inp.dir, &norm_sref, pdm, watched) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!(
                            "[impromptu-views] warning: skipping invalid prebuilt view '{sref}' in plugin '{}': {e}",
                            inp.name
                        );
                        continue;
                    }
                };
                let stem_slug = view_file_stem(sref);
                let local_slug = sanitize_prebuilt_slug(local);
                let spec_id_slug = spec
                    .get("id")
                    .and_then(Value::as_str)
                    .and_then(sanitize_prebuilt_slug);
                let cands = if is_paired {
                    [stem_slug, spec_id_slug, local_slug]
                } else {
                    [local_slug, stem_slug, spec_id_slug]
                };
                let mut tmp_ids = claimed_ids.clone();
                let Some((cid, slug)) = claim_plugin_slug(inp.name, &cands, &mut tmp_ids) else {
                    continue;
                };
                let title_ov = spec
                    .get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string)
                    .or_else(|| (!blk.title.trim().is_empty()).then(|| blk.title.trim().to_string()));
                let surfaces = surfaces_from_display_modes(&rep.display_modes, true);
                let slot = size_slot_from_list(&rep.size_slots, SizeSlot::Md);
                match verify_and_build_declarative_class(DeclarativeClassInput {
                    class_id: &cid,
                    slug: &slug,
                    plugin: Some(inp.name),
                    owner: &owner,
                    origin: inp.origin,
                    ring: inp.ring,
                    widgets_granted: inp.widgets_granted,
                    paradigm: pdm,
                    spec,
                    title_override: title_ov.as_deref(),
                    description: blk.description.as_deref(),
                    icon: blk.icon.as_deref(),
                    extra_caps: blk.capabilities.as_ref(),
                    disk_mirror_path: None,
                    supported_surfaces: surfaces,
                    default_size_slot: slot,
                    ui_validator: inp.ui_validator,
                }) {
                    Ok(rec) => {
                        claimed_ids.insert(cid.clone());
                        if cid == kind {
                            surfaced_block_id = true;
                        }
                        classes.push(rec);
                    }
                    Err(e) => eprintln!(
                        "[impromptu-views] warning: skipping invalid prebuilt spec '{sref}' in plugin '{}': {e}",
                        inp.name
                    ),
                }
            }

            if is_paired || surfaced_block_id || blk.representations.is_empty() {
                continue;
            }
            // Standalone non-chrome `imp.module@1` (strictly Ring 1) or `imp.frame@1` (`widgets`).
            if let Some(rec) = project_standalone_block(inp, blk, local, &owner, claimed_ids) {
                classes.push(rec);
            }
        }
    }

    // 2. Legacy `[[widgets]]` (`mode = "spec"` inline/file + `Capability::Widgets`-gated `imp.frame@1`).
    if inp.widgets_granted && !inp.widgets.is_empty() {
        let eff_ring = if inp.ring.is_first_party() {
            ViewTrustRing::Ring2
        } else {
            inp.ring
        };
        let wctx = LegacyWidgetCtx {
            inp,
            eff_ring,
            owner: &owner,
        };
        for w in inp.widgets {
            project_legacy_widget(
                &wctx,
                w,
                &mut consumed_specs,
                claimed_block_kinds,
                claimed_ids,
                classes,
                watched,
            );
        }
    }

    // 3. Confined `ui/views/*.view.json` & `widgets/*.view.json` inside plugin directories.
    if has_dir {
        for sub in ["ui/views", "widgets"] {
            for rel in collect_confined_view_json_files(inp.dir, sub, watched) {
                if consumed_specs.contains(&rel) {
                    continue;
                }
                let fname = rel.rsplit('/').next().unwrap_or("");
                let raw_stem = fname.strip_suffix(".view.json").unwrap_or("");
                if !is_valid_slug(raw_stem) {
                    eprintln!(
                        "[impromptu-views] warning: skipping prebuilt view '{rel}' in plugin '{}': invalid slug '{raw_stem}'",
                        inp.name
                    );
                    continue;
                }
                let spec = match parse_declarative_file(inp.dir, &rel, ViewParadigm::ImpViewV1, watched) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!(
                            "[impromptu-views] warning: skipping prebuilt view '{rel}' in plugin '{}': {e}",
                            inp.name
                        );
                        continue;
                    }
                };
                let mut tmp_ids = claimed_ids.clone();
                let Some((cid, slug)) =
                    claim_plugin_slug(inp.name, &[Some(raw_stem.to_string())], &mut tmp_ids)
                else {
                    continue;
                };
                match verify_and_build_declarative_class(DeclarativeClassInput {
                    class_id: &cid,
                    slug: &slug,
                    plugin: Some(inp.name),
                    owner: &owner,
                    origin: inp.origin,
                    ring: inp.ring,
                    widgets_granted: inp.widgets_granted,
                    paradigm: ViewParadigm::ImpViewV1,
                    spec,
                    title_override: None,
                    description: None,
                    icon: None,
                    extra_caps: None,
                    disk_mirror_path: None,
                    supported_surfaces: ViewSurface::default_supported().to_vec(),
                    default_size_slot: SizeSlot::Md,
                    ui_validator: inp.ui_validator,
                }) {
                    Ok(rec) => {
                        claimed_ids.insert(cid);
                        classes.push(rec);
                    }
                    Err(e) => eprintln!(
                        "[impromptu-views] warning: skipping invalid prebuilt view '{rel}' in plugin '{}': {e}",
                        inp.name
                    ),
                }
            }
        }
    }
}

fn project_standalone_block(
    inp: &PluginPrebuiltInput<'_>,
    blk: &RawBlockDecl,
    local: &str,
    owner: &str,
    claimed_ids: &mut BTreeSet<String>,
) -> Option<ViewClassRecord> {
    let mut chosen: Option<(ViewParadigm, &RawBlockRepr, String)> = None;
    for rep in &blk.representations {
        if is_chrome_only_modes(&rep.display_modes) {
            continue;
        }
        match rep.paradigm.trim() {
            "imp.module@1" if inp.ring.is_first_party() => {
                let entry = rep
                    .entry
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("ui/dist/index.js");
                let ok = if inp.embedded {
                    entry.starts_with("ui/dist/")
                        && (entry.ends_with(".js") || entry.ends_with(".mjs"))
                        && is_confined_rel_path(entry, None, false)
                } else {
                    is_safe_dist_entry(inp.dir, entry)
                };
                if ok {
                    chosen = Some((ViewParadigm::ImpModuleV1, rep, entry.to_string()));
                    break;
                }
            }
            "imp.frame@1"
                if inp.ring != ViewTrustRing::Ring3b
                    && (inp.ring.is_first_party() || inp.widgets_granted) =>
            {
                let Some(entry) = rep.entry.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if is_safe_plugin_frame_asset(inp.dir, entry) {
                    let norm = if entry.starts_with("ui/") || entry.starts_with("assets/") {
                        entry.to_string()
                    } else {
                        format!("assets/{entry}")
                    };
                    chosen = Some((ViewParadigm::ImpFrameV1, rep, norm));
                    break;
                }
            }
            _ => {}
        }
    }
    let (paradigm, rep, entry) = chosen?;
    let slug = sanitize_prebuilt_slug(local)?;
    let mut tmp_ids = claimed_ids.clone();
    let (class_id, slug) = claim_plugin_slug(inp.name, &[Some(slug)], &mut tmp_ids)?;
    let title = if blk.title.trim().is_empty() {
        slug.clone()
    } else {
        blk.title.trim().to_string()
    };
    let description = blk
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(title.as_str())
        .to_string();
    let icon = blk
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| is_valid_ident(s))
        .unwrap_or("eye")
        .to_string();
    let capabilities = merge_page_capabilities(
        inp.ring,
        Some(blk),
        None,
        inp.ui.and_then(|u| u.capabilities.as_ref()),
    );
    let data_ownership = build_page_data_ownership(&capabilities, None, &[], None);
    let spec = match paradigm {
        ViewParadigm::ImpFrameV1 => json!({
            "entry": entry,
            "title": title,
            "protocol": "imp",
        }),
        ViewParadigm::ImpModuleV1 => json!({
            "v": 1,
            "paradigm": "imp.module@1",
            "plugin": inp.name,
            "block_kind": blk.kind.trim(),
            "entry": entry,
        }),
        _ => return None,
    };
    let params_schema = BTreeMap::new();
    validate_projected_page_class(ProjectedPageValidationInput {
        origin: inp.origin,
        ring: inp.ring,
        paradigm,
        widgets_granted: inp.widgets_granted,
        tainted: false,
        allow_tainted: false,
        allow_user_origin: false,
        title: &title,
        frame_entry: (paradigm == ViewParadigm::ImpFrameV1).then_some(entry.as_str()),
        spec: &spec,
        capabilities: &capabilities,
        data_ownership: &data_ownership,
        params_schema: &params_schema,
        ui_validator: inp.ui_validator,
    })
    .ok()?;
    claimed_ids.insert(class_id.clone());
    let mut surfaces = surfaces_from_display_modes(&rep.display_modes, false);
    if paradigm == ViewParadigm::ImpModuleV1 {
        surfaces.retain(|s| *s != ViewSurface::Grid);
        if surfaces.is_empty() {
            surfaces.push(ViewSurface::Pane);
        }
    }
    let spec_sha256 = canonical_spec_sha256(&spec);
    Some(ViewClassRecord {
        node_version: 1,
        owner: owner.to_string(),
        updated_at_ms: 0,
        class: ViewClassBody {
            id: class_id,
            slug,
            title,
            description,
            icon,
            origin: inp.origin,
            plugin: Some(inp.name.to_string()),
            paradigm,
            class_version: 1,
            lkg_version: 1,
            prev_version: None,
            staged_version: None,
            spec,
            spec_sha256,
            disk_mirror_path: None,
            params_schema,
            param_migrations: None,
            capabilities: capabilities.clone(),
            granted_manifest: capabilities,
            data_ownership,
            federated_store_badge: None,
            page: None,
            supported_surfaces: surfaces,
            default_size_slot: size_slot_from_list(&rep.size_slots, SizeSlot::Md),
            ring: inp.ring,
            trust: inp.ring.required_browser_trust(),
            tainted: false,
            lifecycle: ViewClassLifecycle::Active,
            trash_expires_ms: None,
            deletion_journal_id: None,
            promoted_from: None,
        },
    })
}

struct LegacyWidgetCtx<'a> {
    inp: &'a PluginPrebuiltInput<'a>,
    eff_ring: ViewTrustRing,
    owner: &'a str,
}

fn project_legacy_widget(
    ctx: &LegacyWidgetCtx<'_>,
    w: &impromptu_core::plugin::WidgetDecl,
    consumed_specs: &mut BTreeSet<String>,
    claimed_block_kinds: &mut BTreeSet<String>,
    claimed_ids: &mut BTreeSet<String>,
    classes: &mut Vec<ViewClassRecord>,
    watched: &mut Vec<PathBuf>,
) {
    let (inp, eff_ring, owner) = (ctx.inp, ctx.eff_ring, ctx.owner);
    let raw_kind = w.kind.trim();
    if raw_kind.is_empty() {
        return;
    }
    let prefix = format!("{}.", inp.name);
    let norm_prefix = format!("{}.", inp.name.trim().to_ascii_lowercase().replace('-', "_"));
    let (full_kind, local) = match raw_kind
        .strip_prefix(&prefix)
        .or_else(|| raw_kind.strip_prefix(&norm_prefix))
    {
        Some(l) if !l.is_empty() && !l.contains('.') => (raw_kind.to_string(), l.to_string()),
        _ if !raw_kind.contains('.') => (
            format!("{norm_prefix}{}", raw_kind.to_ascii_lowercase()),
            raw_kind.to_string(),
        ),
        _ => return,
    };
    if !claimed_block_kinds.insert(full_kind) {
        return;
    }
    let Some(local_slug) = sanitize_prebuilt_slug(&local) else {
        return;
    };
    let mut raw_caps = RawCapabilities {
        capabilities: vec!["ui.read".into()],
        reads: None,
        writes: None,
    };
    let mut reads = Vec::new();
    for tbl in &w.tables {
        let t = tbl.trim();
        if is_valid_ident(t) && !reads.iter().any(|x| x == t) {
            raw_caps.capabilities.push(format!("state.read:{t}"));
            reads.push(t.to_string());
        }
    }
    if !reads.is_empty() {
        raw_caps.reads = Some(reads);
    }
    let entry = w
        .entry
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match w.infer_mode() {
        impromptu_core::plugin::WidgetMode::Spec => {
            let spec = if let Some(rel) = entry {
                let norm = if rel.starts_with("ui/")
                    || rel.starts_with("assets/")
                    || rel.starts_with("widgets/")
                {
                    rel.to_string()
                } else {
                    format!("assets/{rel}")
                };
                consumed_specs.insert(norm.clone());
                if inp.dir.as_os_str().is_empty() {
                    return;
                }
                match parse_declarative_file(inp.dir, &norm, ViewParadigm::ImpViewV1, watched) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!(
                            "[impromptu-views] warning: skipping invalid spec widget '{raw_kind}' in '{}': {e}",
                            inp.name
                        );
                        return;
                    }
                }
            } else if let Some(ref inline) = w.spec {
                inline.clone()
            } else {
                return;
            };
            let mut tmp_ids = claimed_ids.clone();
            let Some((cid, slug)) = claim_plugin_slug(inp.name, &[Some(local_slug)], &mut tmp_ids)
            else {
                return;
            };
            let title_ov = spec
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .or_else(|| (!w.title.trim().is_empty()).then(|| w.title.trim().to_string()));
            let supported_surfaces = if entry.is_some() {
                surfaces_from_display_modes(
                    &["pane".into(), "inline".into(), "drawer".into()],
                    true,
                )
            } else {
                ViewSurface::default_supported().to_vec()
            };
            if let Ok(rec) = verify_and_build_declarative_class(DeclarativeClassInput {
                class_id: &cid,
                slug: &slug,
                plugin: Some(inp.name),
                owner,
                origin: ViewOrigin::Plugin,
                ring: eff_ring,
                widgets_granted: true,
                paradigm: ViewParadigm::ImpViewV1,
                spec,
                title_override: title_ov.as_deref(),
                description: None,
                icon: None,
                extra_caps: Some(&raw_caps),
                disk_mirror_path: None,
                supported_surfaces,
                default_size_slot: SizeSlot::Md,
                ui_validator: inp.ui_validator,
            }) {
                claimed_ids.insert(cid);
                classes.push(rec);
            }
        }
        impromptu_core::plugin::WidgetMode::Iframe | impromptu_core::plugin::WidgetMode::Module => {
            if eff_ring == ViewTrustRing::Ring3b || inp.dir.as_os_str().is_empty() {
                return;
            }
            let Some(rel) = entry else {
                return;
            };
            let blk = RawBlockDecl {
                kind: format!("{prefix}{local}"),
                title: w.title.clone(),
                description: None,
                icon: None,
                capabilities: Some(raw_caps),
                representations: vec![RawBlockRepr {
                    paradigm: "imp.frame@1".into(),
                    display_modes: vec!["pane".into()],
                    size_slots: Vec::new(),
                    offline: Some("online_only".into()),
                    entry: Some(rel.to_string()),
                    spec_ref: None,
                }],
            };
            let sub_inp = PluginPrebuiltInput {
                origin: ViewOrigin::Plugin,
                ring: eff_ring,
                ..*inp
            };
            if let Some(rec) = project_standalone_block(&sub_inp, &blk, &local, owner, claimed_ids)
            {
                classes.push(rec);
            }
        }
    }
}

pub(super) fn project_unmirrored_user_widget_views(
    ui_dir: &Path,
    ui_validator: Option<&dyn UiManifestValidator>,
    claimed_ids: &mut BTreeSet<String>,
    classes: &mut Vec<ViewClassRecord>,
    watched: &mut Vec<PathBuf>,
) {
    watched.push(ui_dir.to_path_buf());
    if !is_real_dir(ui_dir) {
        return;
    }
    let rels = collect_confined_view_json_files(ui_dir, "widgets", watched);
    for rel in rels {
        let fname = rel.rsplit('/').next().unwrap_or("");
        let slug = fname.strip_suffix(".view.json").unwrap_or("");
        if !is_valid_slug(slug) {
            eprintln!("[impromptu-views] warning: skipping '{rel}': invalid slug '{slug}'");
            continue;
        }
        let spec = match parse_declarative_file(ui_dir, &rel, ViewParadigm::ImpViewV1, watched) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[impromptu-views] warning: skipping invalid '{rel}': {e}");
                continue;
            }
        };
        let spec_tainted = ["tainted", "surfaceTainted", "surface_tainted"]
            .iter()
            .any(|k| spec.get(*k).and_then(Value::as_bool) == Some(true));
        let ring = if spec_tainted {
            ViewTrustRing::Ring3b
        } else {
            ViewTrustRing::Ring3a
        };
        let cid = format!("vc_{slug}");
        if claimed_ids.contains(&cid) {
            continue;
        }
        match verify_and_build_declarative_class(DeclarativeClassInput {
            class_id: &cid,
            slug,
            plugin: None,
            owner: "local:widgets",
            origin: ViewOrigin::User,
            ring,
            widgets_granted: false,
            paradigm: ViewParadigm::ImpViewV1,
            spec,
            title_override: None,
            description: None,
            icon: None,
            extra_caps: None,
            disk_mirror_path: Some(&rel),
            supported_surfaces: ViewSurface::default_supported().to_vec(),
            default_size_slot: SizeSlot::Md,
            ui_validator,
        }) {
            Ok(rec) => {
                claimed_ids.insert(cid);
                classes.push(rec);
            }
            Err(e) => {
                eprintln!("[impromptu-views] warning: skipping invalid '{rel}': {e}");
            }
        }
    }
}

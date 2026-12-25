//! Dynamic, zero-hardcode projection of cached `[[ui.pages]]` + `[[ui.blocks]]` bundles into
//! `/api/views/{classes,classes/{id},instances}` with zero `impromptu_views` dependency
//! (`specs/views.md` §§5.1, 6; `specs/blocks.md` §2.6 `G1`, §6.1, `OD-5(A)`).

use crate::asset_pack::{
    discover_enabled_plugin_bundles_for_views, load_cached_user_widget_view_specs,
    DiscoveredPluginViewsSource, UiAssetOverlay,
};
use crate::mvp_pages::is_valid_promoted_view_page_id;
use crate::services::UiReadCache;
use crate::surface_verify::{
    is_taint_safe_capability, is_valid_ui_capability, verify_view_spec_json, MAX_VIEW_SPEC_BYTES,
};
use crate::view_compiler::{validate_ui_document, MountMode, UiDocument};
use crate::ServerConfig;
use impromptu_services::blocks::{
    is_proto_segment, plugin_block_prefix, BlockKindDecl, BrowserTrust, CapabilityManifest,
    DisplayMode, RepresentationOffer, SizeSlot, TrustRing,
};
use impromptu_services::contracts::arch_pages::{
    MvpPageLayout, MvpPageMode, MvpPageNav, MvpPageOfflineDecl, MvpPluginPageDecl,
};
use impromptu_store::{sha256_hex_json, Store};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

const VIEWS_SELF_PLUGIN: &str = "views";
const INTERNAL_VIEWS_SUB_BLOCKS: &[&str] =
    &["views.catalog", "views.host", "views.dashboard", "views.page"];
const MAX_SLUG_LEN: usize = 48;
const MAX_DOC_SPEC_BYTES: usize = 98_304;
const MAX_MD_SPEC_BYTES: usize = 65_536;
const DEFAULT_WORKBENCH_ID: &str = "default";
const DEFAULT_LIST_LIMIT: usize = 100;
const MAX_LIST_LIMIT: usize = 500;
const MIN_SPLIT_RATIO: f64 = 0.20;
const MAX_SPLIT_RATIO: f64 = 0.80;

#[derive(Clone, Default)]
pub(super) struct ProjectedViewsSnapshot {
    pub classes: Vec<Value>,
    pub instances: Vec<Value>,
    pub digest: String,
}

impl ProjectedViewsSnapshot {
    pub fn find_class(&self, id: &str) -> Option<&Value> {
        let key = id.trim();
        self.classes
            .iter()
            .find(|r| r.pointer("/class/id").and_then(Value::as_str) == Some(key))
    }

    pub fn find_instance(&self, id: &str) -> Option<&Value> {
        let key = id.trim();
        self.instances
            .iter()
            .find(|r| r.pointer("/instance/id").and_then(Value::as_str) == Some(key))
    }
}

pub(super) fn project_enabled_page_views(
    store: &Store,
    store_path: &Path,
    read_cache: &UiReadCache,
    cfg: &ServerConfig,
    overlay: &UiAssetOverlay,
    ui_dir: Option<&Path>,
) -> ProjectedViewsSnapshot {
    let Ok(sources) =
        discover_enabled_plugin_bundles_for_views(store, store_path, read_cache, cfg, overlay)
    else {
        return ProjectedViewsSnapshot::default();
    };
    project_sources_to_views(store, &sources, &cfg.base_path, ui_dir)
}

/// Reads a confined `.js`/`.mjs` frame module for a host-projected plugin `imp.frame@1` class.
pub(super) fn read_projected_plugin_frame_asset(
    store: &Store,
    store_path: &Path,
    read_cache: &UiReadCache,
    cfg: &ServerConfig,
    overlay: &UiAssetOverlay,
    plugin: &str,
    entry: &str,
) -> Option<String> {
    if !(entry.ends_with(".js") || entry.ends_with(".mjs")) {
        return None;
    }
    let sources =
        discover_enabled_plugin_bundles_for_views(store, store_path, read_cache, cfg, overlay)
            .ok()?;
    let src = sources.iter().find(|s| s.bundle.name == plugin)?;
    if src.bundle.is_tainted()
        || src.bundle.trust_ring() == TrustRing::Ring3b
        || (!src.bundle.is_first_party() && !src.bundle.widgets_granted())
    {
        return None;
    }
    let max_b = usize::try_from(super::MAX_VIEW_ASSET_BYTES).unwrap_or(MAX_MD_SPEC_BYTES);
    src.bundle.read_tree_asset_utf8(entry, max_b).or_else(|| {
        entry
            .strip_prefix("assets/")
            .and_then(|s| src.bundle.read_tree_asset_utf8(s, max_b))
    })
}

fn is_store_live_view_class(store: &Store, id: &str) -> bool {
    store.node_get(id).ok().flatten().is_some_and(|n| {
        !n.deleted
            && n.tags.iter().any(|t| t == "view_class")
            && n.body.get("lifecycle").and_then(Value::as_str) != Some("deleted")
    })
}

fn project_sources_to_views(
    store: &Store,
    sources: &[DiscoveredPluginViewsSource],
    base_path: &str,
    ui_dir: Option<&Path>,
) -> ProjectedViewsSnapshot {
    let mut classes = Vec::new();
    let mut instances = Vec::new();
    let mut sig_items = Vec::new();
    let mut claimed_ids = BTreeSet::new();

    for src in sources {
        let bundle = &src.bundle;
        let ring = bundle.trust_ring();
        let trust = bundle.browser_trust();
        let tainted_bundle = bundle.is_tainted() || ring == TrustRing::Ring3b;
        let first_party = bundle.is_first_party() && !tainted_bundle;
        let widgets_granted = bundle.widgets_granted();
        let Some((ring_str, origin_str)) = ring_and_origin(ring) else {
            continue;
        };
        let trust_str = match trust {
            BrowserTrust::FirstParty => "first-party",
            BrowserTrust::Sandboxed => "sandboxed",
        };
        if first_party != (trust_str == "first-party") {
            continue;
        }
        let mut paired_blocks = BTreeSet::new();
        for page in &bundle.pages {
            if is_valid_promoted_view_page_id(&page.id)
                || (page.id == VIEWS_SELF_PLUGIN && bundle.name != VIEWS_SELF_PLUGIN)
            {
                continue;
            }
            let paradigm = match page.mode {
                // Strict G1 / OD-5(A): `imp.module@1` only for compiled Ring 1 (`ring1a|ring1b`, first-party).
                MvpPageMode::Module if first_party && bundle.entry_url.is_some() => "imp.module@1",
                MvpPageMode::Module => continue,
                MvpPageMode::Frame
                    if !tainted_bundle
                        && (first_party || widgets_granted)
                        && page.frame_url.is_some() =>
                {
                    "imp.frame@1"
                }
                MvpPageMode::Frame => continue,
            };
            for w in [&page.widget, &page.detail_widget, &page.nav_widget]
                .into_iter()
                .flatten()
            {
                paired_blocks.insert(w.clone());
            }
            for aux in &page.aux_views {
                if let Some(ref bk) = aux.block {
                    paired_blocks.insert(bk.clone());
                }
            }
            let wired = page.for_wire(base_path);
            let (cls, inst) = build_projected_pair(
                &BundleMeta {
                    plugin: &bundle.name,
                    tree_sha16: &bundle.tree_sha16,
                    origin: origin_str,
                    ring: ring_str,
                    trust: trust_str,
                    first_party,
                    paradigm,
                    blocks: &bundle.blocks,
                },
                &wired,
            );
            if let Some(cid) = cls.pointer("/class/id").and_then(Value::as_str) {
                claimed_ids.insert(cid.to_string());
            }
            sig_items.push(json!([
                &bundle.name,
                &bundle.tree_sha16,
                &wired.id,
                cls.pointer("/class/spec_sha256"),
            ]));
            classes.push(cls);
            instances.push(inst);
        }

        // Discover declarative `spec_ref` views, standalone non-chrome blocks/widgets, and
        // confined `ui/views/*.view.json` + `widgets/*.view.json` inside the plugin.
        project_bundle_prebuilt_views(
            src,
            &PrebuiltPluginMeta {
                origin: origin_str,
                ring: ring_str,
                trust: trust_str,
                first_party,
                tainted_bundle,
                widgets_granted,
            },
            &paired_blocks,
            &mut claimed_ids,
            &mut classes,
            &mut sig_items,
        );
    }

    // Discover unmirrored `<ui_dir>/widgets/*.view.json` (deduplicated against Store `vc_<slug>`
    // in `merge_projected_classes` and `handle_get_class`; ignores `.trash/` & `exports/`).
    if let Some(udir) = ui_dir {
        let (u_sha, files) = load_cached_user_widget_view_specs(udir);
        for (rel, raw) in files {
            let fname = rel.rsplit('/').next().unwrap_or("");
            let slug = fname.strip_suffix(".view.json").unwrap_or("");
            if !is_valid_view_slug(slug) {
                eprintln!("[impromptu-ui] warning: skipping '{rel}': invalid slug '{slug}'");
                continue;
            }
            let cid = format!("vc_{slug}");
            if claimed_ids.contains(&cid) || is_store_live_view_class(store, &cid) {
                continue;
            }
            match build_verified_declarative_class(&DeclBuildInput {
                class_id: &cid,
                slug,
                plugin: None,
                owner: "local:widgets",
                origin: "user",
                ring: "ring3a",
                trust: "sandboxed",
                first_party: false,
                tainted_override: false,
                paradigm: "imp.view@1",
                raw_text: Some(&raw),
                raw_val: None,
                rel_path: &rel,
                title_override: None,
                description: None,
                icon: None,
                block_caps: None,
                disk_mirror_path: Some(&rel),
                surfaces: json!(["inline", "split", "pane", "grid", "page"]),
                size_slot: "md",
            }) {
                Ok(cls) => {
                    sig_items.push(json!(["local:widgets", &u_sha, &cid, cls.pointer("/class/spec_sha256")]));
                    claimed_ids.insert(cid);
                    classes.push(cls);
                }
                Err(e) => eprintln!("[impromptu-ui] warning: skipping invalid '{rel}': {e}"),
            }
        }
    }

    classes.sort_by(|a, b| {
        let sa = a.pointer("/class/slug").and_then(Value::as_str).unwrap_or("");
        let sb = b.pointer("/class/slug").and_then(Value::as_str).unwrap_or("");
        let ia = a.pointer("/class/id").and_then(Value::as_str).unwrap_or("");
        let ib = b.pointer("/class/id").and_then(Value::as_str).unwrap_or("");
        sa.cmp(sb).then_with(|| ia.cmp(ib))
    });
    instances.sort_by(|a, b| {
        let oa = a.pointer("/instance/placement/order").and_then(Value::as_u64).unwrap_or(0);
        let ob = b.pointer("/instance/placement/order").and_then(Value::as_u64).unwrap_or(0);
        let ia = a.pointer("/instance/id").and_then(Value::as_str).unwrap_or("");
        let ib = b.pointer("/instance/id").and_then(Value::as_str).unwrap_or("");
        oa.cmp(&ob).then_with(|| ia.cmp(ib))
    });
    let digest = if sig_items.is_empty() {
        "0".to_string()
    } else {
        sha256_hex_json(&Value::Array(sig_items))[..16].to_string()
    };
    ProjectedViewsSnapshot {
        classes,
        instances,
        digest,
    }
}

const fn ring_and_origin(ring: TrustRing) -> Option<(&'static str, &'static str)> {
    match ring {
        TrustRing::Ring1a => Some(("ring1a", "builtin")),
        TrustRing::Ring1b => Some(("ring1b", "plugin")),
        TrustRing::Ring2 => Some(("ring2", "plugin")),
        TrustRing::Ring3a => Some(("ring3a", "plugin")),
        TrustRing::Ring3b => Some(("ring3b", "plugin")),
        TrustRing::Ring0 => None,
    }
}

const fn nav_str(nav: MvpPageNav) -> &'static str {
    match nav {
        MvpPageNav::Primary => "primary",
        MvpPageNav::Actions => "actions",
        MvpPageNav::None => "none",
    }
}

const fn layout_str(layout: MvpPageLayout) -> &'static str {
    match layout {
        MvpPageLayout::Pane => "pane",
        MvpPageLayout::Split => "split",
    }
}

struct BundleMeta<'a> {
    plugin: &'a str,
    tree_sha16: &'a str,
    origin: &'a str,
    ring: &'a str,
    trust: &'a str,
    first_party: bool,
    paradigm: &'a str,
    blocks: &'a [BlockKindDecl],
}

fn build_projected_pair(meta: &BundleMeta<'_>, page: &MvpPluginPageDecl) -> (Value, Value) {
    let primary_block = page
        .widget
        .as_deref()
        .and_then(|w| meta.blocks.iter().find(|b| b.kind == w));
    let detail_block = page
        .detail_widget
        .as_deref()
        .and_then(|w| meta.blocks.iter().find(|b| b.kind == w));

    let description = primary_block
        .and_then(|b| b.description.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| page.description.trim());
    let description = if description.is_empty() {
        page.title.as_str()
    } else {
        description
    };
    let icon = if !page.icon.trim().is_empty() {
        page.icon.trim()
    } else {
        primary_block
            .and_then(|b| b.icon.as_deref())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("eye")
    };

    let (caps_val, reads_list) = merge_block_capabilities(meta.first_party, primary_block, detail_block);
    let mut representations: Vec<String> = Vec::new();
    let mut block_offline: Option<String> = None;
    if let Some(pb) = primary_block {
        if let Ok(pb_json) = serde_json::to_value(pb) {
            if let Some(reps) = pb_json.get("representations").and_then(Value::as_array) {
                for rep in reps {
                    if let Some(p) = rep.get("paradigm").and_then(Value::as_str) {
                        if !representations.iter().any(|x| x == p) {
                            representations.push(p.to_string());
                        }
                        if block_offline.is_none() && p == meta.paradigm {
                            block_offline = rep
                                .get("offline")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                    }
                }
            }
        }
    }
    if representations.is_empty() {
        representations.push(meta.paradigm.to_string());
    }

    let nav = nav_str(page.nav);
    let nav_order = u32::try_from(page.nav_order.max(0)).unwrap_or(0);
    let layout = layout_str(page.layout);

    let mut page_obj = Map::new();
    page_obj.insert("page_id".into(), json!(page.id));
    page_obj.insert("nav".into(), json!(nav));
    page_obj.insert("nav_order".into(), json!(nav_order));
    if let Some(ref nw) = page.nav_widget {
        page_obj.insert("nav_widget".into(), json!(nw));
    }
    page_obj.insert("default_priority".into(), json!(page.default_priority));
    page_obj.insert("layout".into(), json!(layout));
    if let Some(ref w) = page.widget {
        page_obj.insert("widget".into(), json!(w));
    }
    if let Some(ref dw) = page.detail_widget {
        page_obj.insert("detail_widget".into(), json!(dw));
    }
    if let Some(ref dt) = page.detail_title {
        page_obj.insert("detail_title".into(), json!(dt));
    }
    if let Some(ref dp) = page.detail_param {
        page_obj.insert("detail_param".into(), json!(dp));
    }
    if let Some(ref fu) = page.frame_url {
        page_obj.insert("frame_url".into(), json!(fu));
    }
    if let Some(ref dfu) = page.detail_frame_url {
        page_obj.insert("detail_frame_url".into(), json!(dfu));
    }
    if let Some(ref sp) = page.split {
        page_obj.insert(
            "split".into(),
            json!({
                "ratios": sp.ratios,
                "min_sizes_px": sp.min_sizes_px,
                "persist_key": sp.persist_key,
                "allow_swap_float": sp.allow_swap_float,
                "drawer_below_px": sp.drawer_below_px,
                "stack_below_px": sp.stack_below_px,
            }),
        );
    }
    if !page.params.is_empty() {
        page_obj.insert("params".into(), json!(page.params));
    }
    if !page.param_defaults.is_empty() {
        page_obj.insert("param_defaults".into(), json!(page.param_defaults));
    }
    if let Some(ref sc) = page.scope_param {
        page_obj.insert("scope_param".into(), json!(sc));
    }
    if !page.filter_params.is_empty() {
        page_obj.insert("filter_params".into(), json!(page.filter_params));
    }
    page_obj.insert("keep_inactive_filters".into(), json!(page.keep_inactive_filters));
    if !page.unwind_params.is_empty() {
        page_obj.insert("unwind_params".into(), json!(page.unwind_params));
    }
    if let Some(ref sl) = page.slash {
        page_obj.insert("slash".into(), json!(sl));
    }
    if let Some(ref sap) = page.slash_arg_param {
        page_obj.insert("slash_arg_param".into(), json!(sap));
    }
    page_obj.insert("omnibox".into(), json!(page.omnibox));
    page_obj.insert("focus".into(), json!(page.focus));
    if page.search.enabled && !page.search.placeholder.is_empty() {
        page_obj.insert("search_placeholder".into(), json!(page.search.placeholder));
    }
    if let Some(ref bo) = block_offline {
        page_obj.insert("block_offline".into(), json!(bo));
    }
    page_obj.insert("representations".into(), json!(representations));
    if let Some(ref off) = page.offline {
        let mut oo = Map::new();
        if !off.node_tag_tiers.is_empty() {
            oo.insert("node_tag_tiers".into(), json!(off.node_tag_tiers));
        }
        if !off.row_table_tiers.is_empty() {
            oo.insert("row_table_tiers".into(), json!(off.row_table_tiers));
        }
        oo.insert("row_budget_pct".into(), json!(off.row_budget_pct));
        oo.insert("edge_budget_pct".into(), json!(off.edge_budget_pct));
        page_obj.insert("offline".into(), Value::Object(oo));
    }
    if !page.aliases.is_empty() {
        let als: Vec<Value> = page
            .aliases
            .iter()
            .map(|a| {
                let mut ao = Map::new();
                ao.insert("id".into(), json!(a.id));
                if !a.params.is_empty() {
                    ao.insert("params".into(), json!(a.params));
                }
                if let Some(ref t) = a.title {
                    ao.insert("title".into(), json!(t));
                }
                if let Some(ref sl) = a.slash {
                    ao.insert("slash".into(), json!(sl));
                }
                Value::Object(ao)
            })
            .collect();
        page_obj.insert("aliases".into(), Value::Array(als));
    }
    if !page.aux_views.is_empty() {
        let aux_list: Vec<Value> = page
            .aux_views
            .iter()
            .filter(|a| {
                meta.first_party
                    || a.paradigm
                        != impromptu_services::contracts::arch_pages::MvpPageAuxParadigm::ImpModuleV1
            })
            .map(|a| {
                let mut ao = Map::new();
                ao.insert("id".into(), json!(a.id));
                if let Some(ref t) = a.title {
                    ao.insert("title".into(), json!(t));
                }
                if let Some(ref d) = a.description {
                    ao.insert("description".into(), json!(d));
                }
                let ctxs: Vec<&str> = a.contexts.iter().map(|c| c.as_str()).collect();
                ao.insert("contexts".into(), json!(ctxs));
                ao.insert("paradigm".into(), json!(a.paradigm.as_str()));
                if let Some(ref bk) = a.block {
                    ao.insert("block".into(), json!(bk));
                }
                if let Some(ref sr) = a.spec_ref {
                    ao.insert("spec_ref".into(), json!(sr));
                }
                if let Some(ref su) = a.spec_url {
                    ao.insert("spec_url".into(), json!(su));
                }
                ao.insert("size_slot".into(), json!(a.size_slot.as_str()));
                ao.insert("max_rows".into(), json!(a.max_rows));
                if !a.capabilities.is_empty() {
                    ao.insert("capabilities".into(), json!(a.capabilities));
                }
                if a.tainted {
                    ao.insert("tainted".into(), json!(true));
                }
                Value::Object(ao)
            })
            .collect();
        if !aux_list.is_empty() {
            page_obj.insert("aux_views".into(), Value::Array(aux_list));
        }
    }

    let mut spec_obj = Map::new();
    spec_obj.insert("v".into(), json!(1));
    spec_obj.insert("paradigm".into(), json!(meta.paradigm));
    spec_obj.insert("plugin".into(), json!(meta.plugin));
    spec_obj.insert("page_id".into(), json!(page.id));
    spec_obj.insert("route".into(), json!(format!("/?view={}", page.id)));
    spec_obj.insert("nav".into(), json!(nav));
    spec_obj.insert("nav_order".into(), json!(nav_order));
    spec_obj.insert("layout".into(), json!(layout));
    if !meta.tree_sha16.is_empty() {
        spec_obj.insert("tree_sha16".into(), json!(meta.tree_sha16));
    }
    if let Some(ref w) = page.widget {
        spec_obj.insert("widget".into(), json!(w));
    }
    if let Some(ref dw) = page.detail_widget {
        spec_obj.insert("detail_widget".into(), json!(dw));
    }
    if let Some(ref dp) = page.detail_param {
        spec_obj.insert("detail_param".into(), json!(dp));
    }
    if let Some(ref fu) = page.frame_url {
        spec_obj.insert("entry".into(), json!(fu));
    }
    if let Some(ref dfu) = page.detail_frame_url {
        spec_obj.insert("detail_entry".into(), json!(dfu));
    }
    if !page.params.is_empty() {
        spec_obj.insert("params".into(), json!(page.params));
    }
    if !page.filter_params.is_empty() {
        spec_obj.insert("filter_params".into(), json!(page.filter_params));
    }
    if !page.param_defaults.is_empty() {
        spec_obj.insert("param_defaults".into(), json!(page.param_defaults));
    }
    let spec_val = Value::Object(spec_obj);
    let spec_sha256 = sha256_hex_json(&spec_val);

    let params_schema = build_params_schema(page);
    let data_ownership = build_data_ownership(
        &reads_list,
        page.offline.as_ref(),
        &page.filter_params,
        page.split.as_ref().map(|s| s.persist_key.as_str()),
    );
    let supported_surfaces = match page.layout {
        MvpPageLayout::Split => json!(["page", "split"]),
        MvpPageLayout::Pane => json!(["page", "pane"]),
    };
    let class_id = format!("{}.{}", meta.plugin, page.id);
    let owner = format!("plugin:{}", meta.plugin);

    let cls_rec = json!({
        "node_version": 1,
        "owner": owner,
        "updated_at_ms": 0,
        "class": {
            "id": class_id,
            "slug": page.id,
            "title": page.title,
            "description": description,
            "icon": icon,
            "origin": meta.origin,
            "plugin": meta.plugin,
            "paradigm": meta.paradigm,
            "class_version": 1,
            "lkg_version": 1,
            "spec": spec_val,
            "spec_sha256": spec_sha256,
            "params_schema": params_schema,
            "capabilities": caps_val,
            "granted_manifest": caps_val,
            "data_ownership": data_ownership,
            "page": Value::Object(page_obj),
            "supported_surfaces": supported_surfaces,
            "default_size_slot": "lg",
            "ring": meta.ring,
            "trust": meta.trust,
            "tainted": false,
            "lifecycle": "active",
        }
    });

    let filter_set: BTreeSet<&str> = page.filter_params.iter().map(String::as_str).collect();
    let mut param_values = Map::new();
    let mut filter_state = Map::new();
    for (k, v) in &page.param_defaults {
        param_values.insert(k.clone(), json!(v));
        if filter_set.contains(k.as_str()) {
            filter_state.insert(k.clone(), json!(v));
        }
    }
    let mut placement = Map::new();
    placement.insert("workbench_id".into(), json!(DEFAULT_WORKBENCH_ID));
    placement.insert("workbench_scope".into(), json!("shared"));
    placement.insert("page_slug".into(), json!(page.id));
    placement.insert("page_nav".into(), json!(nav));
    placement.insert("order".into(), json!(nav_order));
    if let Some(ref sp) = page.split {
        placement.insert(
            "split_ratio".into(),
            json!(sp.ratios[0].clamp(MIN_SPLIT_RATIO, MAX_SPLIT_RATIO)),
        );
    }
    placement.insert("size_slot".into(), json!("lg"));
    placement.insert(
        "pinned".into(),
        json!(matches!(page.nav, MvpPageNav::Primary | MvpPageNav::Actions)),
    );
    let mut inst_obj = Map::new();
    inst_obj.insert("id".into(), json!(format!("vp_{}_{}", meta.plugin, page.id)));
    inst_obj.insert("class_id".into(), json!(class_id));
    if let Some(ref w) = page.widget {
        inst_obj.insert("block_id".into(), json!(w));
    }
    inst_obj.insert("upgrade_policy".into(), json!("follow_latest"));
    inst_obj.insert("surface".into(), json!("page"));
    inst_obj.insert("placement".into(), Value::Object(placement));
    inst_obj.insert("param_values".into(), Value::Object(param_values));
    inst_obj.insert("filter_state".into(), Value::Object(filter_state));
    inst_obj.insert("lifecycle".into(), json!("active"));

    let inst_rec = json!({
        "node_version": 1,
        "owner": format!("plugin:{}", meta.plugin),
        "updated_at_ms": 0,
        "instance": Value::Object(inst_obj),
    });
    (cls_rec, inst_rec)
}

fn merge_block_capabilities(
    first_party: bool,
    primary: Option<&BlockKindDecl>,
    detail: Option<&BlockKindDecl>,
) -> (Value, Vec<String>) {
    let mut caps: Vec<String> = Vec::new();
    let mut reads: Vec<String> = Vec::new();
    let mut writes: Vec<String> = Vec::new();
    for blk in [primary, detail].into_iter().flatten() {
        for c in &blk.capabilities.capabilities {
            let ct = c.trim();
            if ct.is_empty() {
                continue;
            }
            if !first_party
                && (matches!(ct, "agent.spawn" | "shell" | "plugin.action")
                    || ct.starts_with("plugin.action:")
                    || ct.ends_with(":*"))
            {
                continue;
            }
            if !caps.iter().any(|x| x == ct) {
                caps.push(ct.to_string());
            }
        }
        for r in blk.capabilities.reads.as_deref().unwrap_or(&[]) {
            let rt = r.trim();
            if !rt.is_empty() && !reads.iter().any(|x| x == rt) {
                reads.push(rt.to_string());
            }
        }
        for w in blk.capabilities.writes.as_deref().unwrap_or(&[]) {
            let wt = w.trim();
            if !wt.is_empty() && !writes.iter().any(|x| x == wt) {
                writes.push(wt.to_string());
            }
        }
    }
    if caps.is_empty() {
        caps.push("ui.read".to_string());
    }
    let mut obj = Map::new();
    obj.insert("capabilities".into(), json!(caps));
    if !reads.is_empty() {
        obj.insert("reads".into(), json!(reads));
    }
    if !writes.is_empty() {
        obj.insert("writes".into(), json!(writes));
    }
    (Value::Object(obj), reads)
}

fn build_params_schema(page: &MvpPluginPageDecl) -> Value {
    let filter_set: BTreeSet<&str> = page.filter_params.iter().map(String::as_str).collect();
    let mut out = Map::new();
    for name in &page.params {
        let role = if page.detail_param.as_deref() == Some(name.as_str()) {
            "Split detail selection parameter"
        } else if page.scope_param.as_deref() == Some(name.as_str()) {
            "Scope URL parameter"
        } else if filter_set.contains(name.as_str()) {
            "Filter URL parameter"
        } else {
            "Route URL parameter"
        };
        let mut def = Map::new();
        def.insert("type".into(), json!("string"));
        if let Some(dv) = page.param_defaults.get(name) {
            def.insert("default".into(), json!(dv));
        }
        def.insert("url".into(), json!(true));
        def.insert("label".into(), json!(name.replace('_', " ")));
        def.insert("description".into(), json!(role));
        out.insert(name.clone(), Value::Object(def));
    }
    Value::Object(out)
}

fn build_data_ownership(
    reads: &[String],
    offline: Option<&MvpPageOfflineDecl>,
    filter_params: &[String],
    split_persist_key: Option<&str>,
) -> Value {
    let mut shared = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(off) = offline {
        let mut tags = Vec::new();
        for tier in &off.node_tag_tiers {
            for t in tier {
                if !t.is_empty() && !tags.iter().any(|x| x == t) {
                    tags.push(t.clone());
                }
            }
        }
        if !tags.is_empty() {
            shared.push(json!({
                "kind": "nodes",
                "tags": tags,
                "description": "Offline-tiered shared Store graph nodes",
            }));
        }
        for tier in &off.row_table_tiers {
            for tbl in tier {
                if !tbl.is_empty() && seen.insert(tbl.clone()) {
                    shared.push(json!({ "kind": "table", "table": tbl }));
                }
            }
        }
    }
    if shared.is_empty() {
        for r in reads {
            let scope = r.trim().trim_end_matches(":*");
            if scope.is_empty() {
                continue;
            }
            if scope == "*" {
                shared.push(json!({
                    "kind": "events",
                    "description": "Shared Store read scope (*)",
                }));
            } else if seen.insert(scope.to_string()) {
                shared.push(json!({
                    "kind": "nodes",
                    "tags": [scope],
                    "description": format!("Declared state.read scope '{r}'"),
                }));
            }
        }
    }
    let sanitize_key = |prefix: &str, raw: &str| -> String {
        let mut s = String::from(prefix);
        for ch in raw.trim().chars() {
            if s.len() >= 64 {
                break;
            }
            s.push(if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') { ch } else { '_' });
        }
        s
    };
    let mut eph: Vec<String> = filter_params
        .iter()
        .filter(|f| !f.trim().is_empty())
        .map(|f| sanitize_key("url_", f))
        .collect();
    if let Some(pk) = split_persist_key.filter(|s| !s.trim().is_empty()) {
        eph.push(sanitize_key("split_", pk));
    }
    let mut obj = Map::new();
    obj.insert("shared_reads".into(), Value::Array(shared));
    if !eph.is_empty() {
        obj.insert("ephemeral_keys".into(), json!(eph));
    }
    Value::Object(obj)
}

pub(super) fn merge_projected_classes(
    base: Option<Value>,
    projected: &ProjectedViewsSnapshot,
    params: &Map<String, Value>,
) -> Value {
    let lc = params.get("lifecycle").and_then(Value::as_str);
    let orig = params.get("origin").and_then(Value::as_str);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    let mut by_id: HashMap<String, Value> = HashMap::new();
    for rec in &projected.classes {
        if lc.is_some_and(|want| want != "active") {
            continue;
        }
        if let Some(want) = orig {
            if rec.pointer("/class/origin").and_then(Value::as_str) != Some(want) {
                continue;
            }
        }
        if let Some(id) = rec.pointer("/class/id").and_then(Value::as_str) {
            by_id.insert(id.to_string(), rec.clone());
        }
    }
    let base_trunc = base
        .as_ref()
        .and_then(|v| v.get("truncated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(arr) = base.and_then(|mut v| v.get_mut("classes").and_then(Value::as_array_mut).map(std::mem::take)) {
        for rec in arr {
            let Some(id) = rec.pointer("/class/id").and_then(Value::as_str) else {
                continue;
            };
            // Host discovery is authoritative for projected plugin & local:widgets classes, while
            // real Store `vc_<slug>` user/repo classes always supersede unmirrored `widgets/<slug>.view.json`.
            if rec.pointer("/class/page").is_some()
                || rec.get("owner").and_then(Value::as_str) == Some("local:widgets")
                || matches!(
                    rec.pointer("/class/origin").and_then(Value::as_str),
                    Some("builtin" | "plugin")
                )
            {
                continue;
            }
            if id.starts_with("vc_") {
                by_id.insert(id.to_string(), rec);
            } else {
                by_id.entry(id.to_string()).or_insert(rec);
            }
        }
    }
    let mut merged: Vec<Value> = by_id.into_values().collect();
    merged.sort_by(|a, b| {
        let sa = a.pointer("/class/slug").and_then(Value::as_str).unwrap_or("");
        let sb = b.pointer("/class/slug").and_then(Value::as_str).unwrap_or("");
        let ia = a.pointer("/class/id").and_then(Value::as_str).unwrap_or("");
        let ib = b.pointer("/class/id").and_then(Value::as_str).unwrap_or("");
        sa.cmp(sb).then_with(|| ia.cmp(ib))
    });
    let truncated = base_trunc || merged.len() > limit;
    if merged.len() > limit {
        merged.truncate(limit);
    }
    json!({ "classes": merged, "truncated": truncated })
}

pub(super) fn merge_projected_instances(
    base: Option<Value>,
    projected: &ProjectedViewsSnapshot,
    params: &Map<String, Value>,
) -> Value {
    let cid = params.get("class_id").and_then(Value::as_str);
    let ws = params.get("workbench_id").and_then(Value::as_str);
    let surf = params.get("surface").and_then(Value::as_str);
    let lc = params.get("lifecycle").and_then(Value::as_str);
    let limit = params
        .get("limit")
        .and_then(Value::as_u64)
        .and_then(|v| usize::try_from(v).ok())
        .unwrap_or(DEFAULT_LIST_LIMIT)
        .clamp(1, MAX_LIST_LIMIT);
    let mut by_id: HashMap<String, Value> = HashMap::new();
    for rec in &projected.instances {
        if lc.is_some_and(|want| want != "active") {
            continue;
        }
        if surf.is_some_and(|want| want != "page") {
            continue;
        }
        if ws.is_some_and(|want| want != DEFAULT_WORKBENCH_ID) {
            continue;
        }
        if let Some(want_cid) = cid {
            if rec.pointer("/instance/class_id").and_then(Value::as_str) != Some(want_cid) {
                continue;
            }
        }
        if let Some(id) = rec.pointer("/instance/id").and_then(Value::as_str) {
            by_id.insert(id.to_string(), rec.clone());
        }
    }
    let base_trunc = base
        .as_ref()
        .and_then(|v| v.get("truncated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if let Some(arr) = base.and_then(|mut v| v.get_mut("instances").and_then(Value::as_array_mut).map(std::mem::take)) {
        for rec in arr {
            let Some(id) = rec.pointer("/instance/id").and_then(Value::as_str) else {
                continue;
            };
            if rec
                .get("owner")
                .and_then(Value::as_str)
                .is_some_and(|o| o.starts_with("plugin:"))
            {
                continue;
            }
            by_id.entry(id.to_string()).or_insert(rec);
        }
    }
    let mut merged: Vec<Value> = by_id.into_values().collect();
    merged.sort_by(|a, b| {
        let oa = a.pointer("/instance/placement/order").and_then(Value::as_u64).unwrap_or(0);
        let ob = b.pointer("/instance/placement/order").and_then(Value::as_u64).unwrap_or(0);
        let ia = a.pointer("/instance/id").and_then(Value::as_str).unwrap_or("");
        let ib = b.pointer("/instance/id").and_then(Value::as_str).unwrap_or("");
        oa.cmp(&ob).then_with(|| ia.cmp(ib))
    });
    let truncated = base_trunc || merged.len() > limit;
    if merged.len() > limit {
        merged.truncate(limit);
    }
    json!({ "instances": merged, "truncated": truncated })
}

pub(super) fn projected_class_get_response(
    rec: &Value,
    q: &HashMap<String, String>,
) -> Result<Value, crate::server::ApiErr> {
    if let Some(raw_v) = impromptu_core::config::opt_trimmed(q.get("version").map(String::as_str)) {
        let v: u64 = raw_v
            .parse()
            .map_err(|_| crate::server::ApiErr::bad("query 'version' must be an integer"))?;
        if v != 1 {
            let cid = rec.pointer("/class/id").and_then(Value::as_str).unwrap_or("");
            return Err(crate::server::ApiErr::not_found(format!(
                "view_class '{cid}' revision v{v} not found"
            )));
        }
    }
    if let Some(raw_b) = impromptu_core::config::opt_trimmed(q.get("include_revisions").map(String::as_str)) {
        if !matches!(raw_b.as_str(), "true" | "1" | "false" | "0") {
            return Err(crate::server::ApiErr::bad(
                "query 'include_revisions' must be true or false",
            ));
        }
    }
    let mirror_state = if rec.pointer("/class/disk_mirror_path").is_some_and(Value::is_string) {
        "in_sync"
    } else {
        "disabled"
    };
    Ok(json!({
        "record": rec,
        "active_spec": rec.pointer("/class/spec").cloned().unwrap_or_else(|| json!({})),
        "active_spec_sha256": rec.pointer("/class/spec_sha256").cloned().unwrap_or_else(|| json!("")),
        "active_version": 1,
        "mirror_state": mirror_state,
        "revisions": [],
    }))
}

struct PrebuiltPluginMeta<'a> {
    origin: &'a str,
    ring: &'a str,
    trust: &'a str,
    first_party: bool,
    tainted_bundle: bool,
    widgets_granted: bool,
}

struct DeclBuildInput<'a> {
    class_id: &'a str,
    slug: &'a str,
    plugin: Option<&'a str>,
    owner: &'a str,
    origin: &'a str,
    ring: &'a str,
    trust: &'a str,
    first_party: bool,
    tainted_override: bool,
    paradigm: &'a str,
    raw_text: Option<&'a str>,
    raw_val: Option<Value>,
    rel_path: &'a str,
    title_override: Option<&'a str>,
    description: Option<&'a str>,
    icon: Option<&'a str>,
    block_caps: Option<&'a impromptu_services::blocks::CapabilityManifest>,
    disk_mirror_path: Option<&'a str>,
    surfaces: Value,
    size_slot: &'a str,
}

fn is_valid_view_slug(raw: &str) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= MAX_SLUG_LEN
        && b[0].is_ascii_lowercase()
        && b[1..]
            .iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        && !is_proto_segment(raw)
}

fn is_valid_icon_ident(raw: &str) -> bool {
    let b = raw.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        && !is_proto_segment(raw)
}

fn sanitize_slug(raw: &str) -> Option<String> {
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
    is_valid_view_slug(&out).then_some(out)
}

fn claim_plugin_slug(
    plugin: &str,
    candidates: &[Option<String>],
    claimed_ids: &BTreeSet<String>,
) -> Option<(String, String)> {
    for s in candidates.iter().flatten() {
        if is_valid_view_slug(s) {
            let cid = format!("{plugin}.{s}");
            if !claimed_ids.contains(&cid) {
                return Some((cid, s.clone()));
            }
        }
    }
    let base = candidates.iter().flatten().find(|s| is_valid_view_slug(s))?;
    let mut t = base.clone();
    t.truncate(MAX_SLUG_LEN.saturating_sub(5));
    let fb = format!("{t}-view");
    let cid = format!("{plugin}.{fb}");
    (is_valid_view_slug(&fb) && !claimed_ids.contains(&cid)).then_some((cid, fb))
}

fn file_stem_slug(rel: &str) -> Option<String> {
    let f = rel.rsplit('/').next()?;
    let s = f
        .strip_suffix(".view.json")
        .or_else(|| f.strip_suffix(".doc.json"))
        .or_else(|| f.strip_suffix(".json"))
        .or_else(|| f.strip_suffix(".md"))?;
    sanitize_slug(s)
}

fn is_chrome_only(modes: &[DisplayMode]) -> bool {
    modes.contains(&DisplayMode::Chrome)
        && modes
            .iter()
            .all(|m| matches!(m, DisplayMode::Chrome | DisplayMode::Glance))
}

fn surfaces_for_rep(modes: &[DisplayMode], declarative: bool, allow_grid: bool) -> Value {
    if declarative && modes.is_empty() {
        return json!(["inline", "split", "pane", "grid", "page"]);
    }
    let mut out: Vec<&'static str> = Vec::new();
    let push = |v: &mut Vec<&'static str>, s: &'static str| {
        if !v.contains(&s) { v.push(s); }
    };
    for m in modes {
        match m {
            DisplayMode::Inline => push(&mut out, "inline"),
            DisplayMode::Pane
            | DisplayMode::Drawer
            | DisplayMode::Float
            | DisplayMode::Fullscreen
            | DisplayMode::Pip => push(&mut out, "pane"),
            DisplayMode::Glance => push(&mut out, "glance"),
            DisplayMode::Chrome => {}
        }
    }
    if declarative {
        for s in ["grid", "pane", "inline", "split", "page"] { push(&mut out, s); }
    } else if !modes.contains(&DisplayMode::Chrome) {
        if out.is_empty() { push(&mut out, "pane"); }
        if allow_grid { push(&mut out, "grid"); }
    } else if out.is_empty() {
        push(&mut out, "pane");
    }
    json!(out)
}

fn slot_for_rep(slots: &[SizeSlot]) -> &'static str {
    match slots.first() {
        Some(SizeSlot::Sm) => "sm",
        Some(SizeSlot::Lg) => "lg",
        _ => "md",
    }
}

fn read_plugin_spec_text(
    src: &DiscoveredPluginViewsSource,
    rel: &str,
    max_bytes: usize,
) -> Option<String> {
    if let Some(s) = src.bundle.read_tree_asset_utf8(rel, max_bytes) {
        return Some(s);
    }
    if let Some(stripped) = rel.strip_prefix("assets/") {
        if let Some(s) = src.bundle.read_tree_asset_utf8(stripped, max_bytes) {
            return Some(s);
        }
    } else if !rel.starts_with("ui/") && !rel.starts_with("widgets/") {
        if let Some(s) = src.bundle.read_tree_asset_utf8(&format!("assets/{rel}"), max_bytes) {
            return Some(s);
        }
    }
    src.extra_view_files
        .iter()
        .find(|(k, v)| k == rel && v.len() <= max_bytes)
        .map(|(_, v)| v.clone())
}

pub(crate) fn clamp_raw_view_spec_for_taint(spec: &mut Value) {
    let Some(obj) = spec.as_object_mut() else {
        return;
    };
    obj.insert("tainted".into(), json!(true));
    let taint_safe = |c: &str| is_taint_safe_capability(c) && !c.ends_with(":*");
    if let Some(caps) = obj.get_mut("capabilities").and_then(Value::as_array_mut) {
        caps.retain(|v| v.as_str().is_some_and(taint_safe));
    }
    if let Some(acts) = obj.get_mut("actions").and_then(Value::as_object_mut) {
        acts.retain(|_, a| {
            a.get("door").and_then(Value::as_str) == Some("read")
                && a.get("kind").and_then(Value::as_str).is_none_or(|k| {
                    matches!(k, "navigate" | "open_url" | "filter" | "select")
                })
                && a.get("capability")
                    .and_then(Value::as_str)
                    .is_none_or(taint_safe)
        });
    }
    let kept: BTreeSet<String> = obj
        .get("actions")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    if let Some(atoms) = obj.get_mut("atoms").and_then(Value::as_array_mut) {
        crate::ui_construct::clamp_atoms_read_only(atoms, &kept);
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

fn build_verified_declarative_class(inp: &DeclBuildInput<'_>) -> Result<Value, String> {
    let (spec_val, eff_tainted) = match inp.paradigm {
        "imp.view@1" => {
            let mut val: Value = match (&inp.raw_val, inp.raw_text) {
                (Some(v), _) => v.clone(),
                (None, Some(t)) => {
                    if t.len() > MAX_VIEW_SPEC_BYTES {
                        return Err(format!("exceeds {} B limit", MAX_VIEW_SPEC_BYTES));
                    }
                    crate::surface_verify::parse_json_no_duplicate_keys(t).map_err(|ds| {
                        ds.iter()
                            .take(2)
                            .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
                            .collect::<Vec<_>>()
                            .join("; ")
                    })?
                }
                (None, None) => return Err("empty spec".into()),
            };
            let t_flag = inp.tainted_override
                || ["tainted", "surfaceTainted", "surface_tainted"]
                    .iter()
                    .any(|k| val.get(*k).and_then(Value::as_bool) == Some(true));
            if t_flag {
                clamp_raw_view_spec_for_taint(&mut val);
            }
            let encoded = serde_json::to_string(&val).map_err(|e| e.to_string())?;
            if encoded.len() > MAX_VIEW_SPEC_BYTES {
                return Err(format!("exceeds {} B limit", MAX_VIEW_SPEC_BYTES));
            }
            let verified = verify_view_spec_json(&encoded, t_flag).map_err(|ds| {
                ds.iter()
                    .take(2)
                    .map(|d| format!("{} [{}]: {}", d.path, d.code, d.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            })?;
            (val, t_flag || verified.tainted)
        }
        "imp.doc@1" => {
            let txt = inp.raw_text.ok_or_else(|| "missing doc text".to_string())?;
            if txt.len() > MAX_DOC_SPEC_BYTES {
                return Err("UiDocument exceeds size limit".into());
            }
            let mut doc: UiDocument =
                serde_json::from_str(txt).map_err(|e| format!("invalid UiDocument: {e}"))?;
            let t_flag = inp.tainted_override
                || doc.capabilities.as_ref().and_then(|c| c.tainted) == Some(true);
            if t_flag {
                super::clamp_doc_read_only(&mut doc);
            }
            validate_ui_document(&doc, MountMode::Widget).map_err(|e| e.to_string())?;
            (serde_json::to_value(&doc).map_err(|e| e.to_string())?, t_flag)
        }
        "imp.markdown@1" => {
            let txt = inp.raw_text.ok_or_else(|| "missing markdown".to_string())?;
            if txt.len() > MAX_MD_SPEC_BYTES {
                return Err("markdown spec exceeds 64 KiB".into());
            }
            let val = if inp.rel_path.ends_with(".md") {
                if txt.trim().is_empty() {
                    return Err("empty markdown".into());
                }
                json!({ "v": 1, "title": inp.slug, "content": txt })
            } else {
                let v: Value = serde_json::from_str(txt).map_err(|e| e.to_string())?;
                if v.get("content")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty())
                {
                    return Err("markdown spec requires non-empty content".into());
                }
                v
            };
            (val, inp.tainted_override)
        }
        other => return Err(format!("unsupported paradigm '{other}'")),
    };

    let eff_ring = if eff_tainted && inp.origin == "user" {
        "ring3b"
    } else {
        inp.ring
    };
    let (params_schema, caps_val, ownership) =
        derive_decl_meta(&spec_val, inp.first_party, eff_tainted, inp.block_caps);
    let title = spec_val
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .or_else(|| inp.title_override.filter(|s| !s.trim().is_empty()))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(inp.slug);
    let description = inp
        .description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let icon = inp
        .icon
        .map(str::trim)
        .filter(|s| is_valid_icon_ident(s))
        .unwrap_or("eye");
    let spec_sha256 = sha256_hex_json(&spec_val);
    let mut cls = Map::new();
    cls.insert("id".into(), json!(inp.class_id));
    cls.insert("slug".into(), json!(inp.slug));
    cls.insert("title".into(), json!(title));
    cls.insert("description".into(), json!(description));
    cls.insert("icon".into(), json!(icon));
    cls.insert("origin".into(), json!(inp.origin));
    if let Some(p) = inp.plugin {
        cls.insert("plugin".into(), json!(p));
    }
    cls.insert("paradigm".into(), json!(inp.paradigm));
    cls.insert("class_version".into(), json!(1));
    cls.insert("lkg_version".into(), json!(1));
    cls.insert("spec".into(), spec_val);
    cls.insert("spec_sha256".into(), json!(spec_sha256));
    if let Some(mp) = inp.disk_mirror_path {
        cls.insert("disk_mirror_path".into(), json!(mp));
    }
    cls.insert("params_schema".into(), params_schema);
    cls.insert("capabilities".into(), caps_val.clone());
    cls.insert("granted_manifest".into(), caps_val);
    cls.insert("data_ownership".into(), ownership);
    cls.insert("supported_surfaces".into(), inp.surfaces.clone());
    cls.insert("default_size_slot".into(), json!(inp.size_slot));
    cls.insert("ring".into(), json!(eff_ring));
    cls.insert("trust".into(), json!(inp.trust));
    cls.insert("tainted".into(), json!(eff_tainted));
    cls.insert("lifecycle".into(), json!("active"));
    Ok(json!({
        "node_version": 1,
        "owner": inp.owner,
        "updated_at_ms": 0,
        "class": Value::Object(cls),
    }))
}

fn derive_decl_meta(
    spec: &Value,
    first_party: bool,
    tainted: bool,
    block_caps: Option<&impromptu_services::blocks::CapabilityManifest>,
) -> (Value, Value, Value) {
    let mut params = Map::new();
    if let Some(pm) = spec.get("params").and_then(Value::as_object) {
        for (name, pdef) in pm {
            let Some(pt) = pdef.get("type").and_then(Value::as_str) else {
                continue;
            };
            if !matches!(pt, "string" | "number" | "boolean" | "string_list") {
                continue;
            }
            let mut d = Map::new();
            d.insert("type".into(), json!(pt));
            if let Some(dv) = pdef.get("default").filter(|v| !v.is_null()) {
                d.insert("default".into(), dv.clone());
            }
            if let Some(uv) = pdef.get("url").and_then(Value::as_bool) {
                d.insert("url".into(), json!(uv));
            }
            d.insert("label".into(), json!(name.replace('_', " ")));
            params.insert(name.clone(), Value::Object(d));
        }
    }
    let mut caps: Vec<String> = Vec::new();
    let mut push_cap = |raw: &str| {
        let c = raw.trim();
        if c.is_empty() || !is_valid_ui_capability(c) {
            return;
        }
        if !first_party
            && (matches!(c, "agent.spawn" | "shell" | "plugin.action") || c.ends_with(":*"))
        {
            return;
        }
        if tainted && (!is_taint_safe_capability(c) || c.ends_with(":*")) {
            return;
        }
        if !caps.iter().any(|x| x == c) {
            caps.push(c.to_string());
        }
    };
    if let Some(arr) = spec.get("capabilities").and_then(Value::as_array) {
        for v in arr.iter().filter_map(Value::as_str) {
            let m = match v.trim() {
                "store.read" | "store.read:nodes" | "store.read:tables" | "store.read:events" => {
                    "state.read"
                }
                other => other,
            };
            push_cap(m);
        }
    } else if let Some(arr) = spec
        .pointer("/capabilities/capabilities")
        .and_then(Value::as_array)
    {
        for v in arr.iter().filter_map(Value::as_str) {
            push_cap(v);
        }
    }
    if let Some(bc) = block_caps {
        for c in &bc.capabilities {
            let ct = c.trim();
            let mutating = matches!(ct, "state.write" | "plugin.action" | "agent.spawn" | "shell")
                || ct.starts_with("state.write:")
                || ct.starts_with("plugin.action:")
                || ct.starts_with("store.write")
                || ct.starts_with("api.write")
                || ct.starts_with("tools.call");
            if !mutating {
                push_cap(ct);
            }
        }
    }
    let mut shared = Vec::new();
    let mut reads: Vec<String> = Vec::new();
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
                    shared.push(json!({ "kind": "nodes", "tags": ts }));
                    push_cap("state.read");
                }
            } else if let Some(tbl) = src
                .pointer("/read/TableQuery/table")
                .or_else(|| src.pointer("/read/TableGet/table"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| is_valid_icon_ident(s))
            {
                if !reads.iter().any(|r| r == tbl) {
                    reads.push(tbl.to_string());
                }
                shared.push(json!({ "kind": "table", "table": tbl }));
                push_cap("state.read");
            } else if src.pointer("/read/EventsSince").is_some() {
                shared.push(json!({ "kind": "events" }));
                push_cap("state.read");
            } else if let Some(ep) = src
                .pointer("/rpc/endpoint")
                .or_else(|| src.pointer("/rpc/method"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !shared.iter().any(|sr| sr.get("kind").and_then(Value::as_str) == Some("rpc") && sr.get("endpoint").and_then(Value::as_str) == Some(ep)) {
                    shared.push(json!({ "kind": "rpc", "endpoint": ep }));
                }
            }
        }
    }
    let add_shared_from_caps = shared.is_empty();
    for c in &caps {
        if let Some(sc) = c.strip_prefix("state.read:") {
            let sc = sc.trim().trim_end_matches(":*");
            if !sc.is_empty() && sc != "*" && !reads.iter().any(|r| r == sc) {
                reads.push(sc.to_string());
                if add_shared_from_caps {
                    shared.push(json!({
                        "kind": "nodes",
                        "tags": [sc],
                        "description": format!("Declared state.read scope '{sc}'"),
                    }));
                }
            }
        }
    }
    if !caps.iter().any(|c| c == "ui.read") {
        caps.insert(0, "ui.read".into());
    }
    let mut cm = Map::new();
    cm.insert("capabilities".into(), json!(caps));
    if !reads.is_empty() {
        cm.insert("reads".into(), json!(reads));
    }
    if tainted {
        cm.insert("tainted".into(), json!(true));
    }
    (
        Value::Object(params),
        Value::Object(cm),
        json!({ "shared_reads": shared }),
    )
}

fn project_bundle_prebuilt_views(
    src: &DiscoveredPluginViewsSource,
    meta: &PrebuiltPluginMeta<'_>,
    paired_blocks: &BTreeSet<String>,
    claimed_ids: &mut BTreeSet<String>,
    classes: &mut Vec<Value>,
    sig_items: &mut Vec<Value>,
) {
    let bundle = &src.bundle;
    if !meta.first_party && !meta.widgets_granted {
        return;
    }
    let owner = format!("plugin:{}", bundle.name);
    let prefix = format!("{}.", bundle.name);
    let norm_prefix = format!("{}.", plugin_block_prefix(&bundle.name));
    let mut consumed = BTreeSet::new();

    // 0. Manifest-declared `[[ui.views]]` (`origin = "plugin"`, `imp.view@1` or `imp.doc@1`).
    for decl in &src.declared_views {
        let slug = decl.id.trim();
        let sref = decl.spec_ref.trim();
        let pdm = decl.paradigm.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("imp.view@1");
        let max_b = match pdm {
            "imp.view@1" => MAX_VIEW_SPEC_BYTES,
            "imp.doc@1" => MAX_DOC_SPEC_BYTES,
            other => {
                eprintln!("[impromptu-ui] warning: skipping [[ui.views]] '{slug}' in '{}': unsupported paradigm '{other}'", bundle.name);
                continue;
            }
        };
        if !is_valid_view_slug(slug) || sref.is_empty() || !sref.ends_with(".json") {
            eprintln!("[impromptu-ui] warning: skipping invalid [[ui.views]] '{slug}' ('{sref}') in '{}'", bundle.name);
            continue;
        }
        consumed.insert(sref.to_string());
        if !sref.starts_with("ui/") && !sref.starts_with("assets/") && !sref.starts_with("widgets/") {
            consumed.insert(format!("assets/{sref}"));
        }
        let Some(raw) = read_plugin_spec_text(src, sref, max_b) else {
            eprintln!("[impromptu-ui] warning: skipping unreadable/oversized [[ui.views]] '{sref}' in '{}'", bundle.name);
            continue;
        };
        let page_target = decl.page.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if page_target == Some(VIEWS_SELF_PLUGIN) && bundle.name == VIEWS_SELF_PLUGIN {
            continue;
        }
        let mut surfs: Vec<&str> = Vec::new();
        for s in &decl.surfaces {
            let st = s.trim();
            if matches!(st, "inline" | "split" | "pane" | "grid" | "page" | "glance") && !surfs.contains(&st) {
                surfs.push(st);
            }
        }
        let surfaces = if surfs.is_empty() { json!(["inline", "split", "pane", "grid", "page"]) } else { json!(surfs) };
        let size_slot = match decl.default_size_slot.as_deref().map(str::trim) {
            Some("sm") => "sm",
            Some("md") => "md",
            Some("lg") => "lg",
            _ if page_target.is_some() => "lg",
            _ => "md",
        };
        let (cid, eff_slug, page_idx) = if let Some(pid) = page_target {
            let target_cid = format!("{}.{pid}", bundle.name);
            let Some(idx) = classes.iter().position(|c| c.pointer("/class/id").and_then(Value::as_str) == Some(target_cid.as_str()) && c.pointer("/class/page").is_some()) else {
                eprintln!("[impromptu-ui] warning: skipping [[ui.views]] '{slug}' in '{}': unknown page '{pid}'", bundle.name);
                continue;
            };
            (target_cid, pid.to_string(), Some(idx))
        } else {
            let Some((c, s)) = claim_plugin_slug(&bundle.name, &[Some(slug.to_string())], claimed_ids) else {
                continue;
            };
            (c, s, None)
        };
        match build_verified_declarative_class(&DeclBuildInput {
            class_id: &cid,
            slug: &eff_slug,
            plugin: Some(&bundle.name),
            owner: &owner,
            origin: "plugin",
            ring: meta.ring,
            trust: meta.trust,
            first_party: meta.first_party,
            tainted_override: meta.tainted_bundle,
            paradigm: pdm,
            raw_text: Some(&raw),
            raw_val: None,
            rel_path: sref,
            title_override: decl.title.as_deref(),
            description: decl.description.as_deref(),
            icon: decl.icon.as_deref(),
            block_caps: None,
            disk_mirror_path: None,
            surfaces,
            size_slot,
        }) {
            Ok(mut cls) => {
                if let Some(idx) = page_idx {
                    let prev_page = classes[idx].pointer("/class/page").cloned();
                    let prev_params = classes[idx].pointer("/class/params_schema").and_then(Value::as_object).cloned();
                    if let Some(co) = cls.get_mut("class").and_then(Value::as_object_mut) {
                        if let Some(mut pg) = prev_page {
                            if let Some(reps) = pg.get_mut("representations").and_then(Value::as_array_mut) {
                                if !reps.iter().any(|r| r.as_str() == Some(pdm)) {
                                    reps.push(json!(pdm));
                                }
                            }
                            co.insert("page".into(), pg);
                        }
                        if let (Some(pp), Some(ps)) = (prev_params, co.get_mut("params_schema").and_then(Value::as_object_mut)) {
                            for (k, v) in pp {
                                ps.entry(k).or_insert(v);
                            }
                        }
                    }
                    sig_items.push(json!([&bundle.name, &bundle.tree_sha16, &cid, "ui.view", cls.pointer("/class/spec_sha256")]));
                    classes[idx] = cls;
                } else {
                    sig_items.push(json!([&bundle.name, &bundle.tree_sha16, &cid, cls.pointer("/class/spec_sha256")]));
                    claimed_ids.insert(cid);
                    classes.push(cls);
                }
            }
            Err(e) => eprintln!("[impromptu-ui] warning: skipping invalid [[ui.views]] '{sref}' in '{}': {e}", bundle.name),
        }
    }

    for blk in &bundle.blocks {
        let Some(local) = blk
            .kind
            .strip_prefix(&prefix)
            .or_else(|| blk.kind.strip_prefix(&norm_prefix))
        else {
            continue;
        };
        if local.is_empty()
            || (bundle.name == VIEWS_SELF_PLUGIN
                && INTERNAL_VIEWS_SUB_BLOCKS.contains(&blk.kind.as_str()))
        {
            continue;
        }
        let is_legacy = src.legacy_widget_kinds.contains(&blk.kind);
        let blk_meta = if is_legacy {
            PrebuiltPluginMeta {
                origin: "plugin",
                ring: if meta.first_party { "ring2" } else { meta.ring },
                trust: "sandboxed",
                first_party: false,
                tainted_bundle: meta.tainted_bundle,
                widgets_granted: meta.widgets_granted,
            }
        } else {
            PrebuiltPluginMeta { ..*meta }
        };
        let is_paired = paired_blocks.contains(&blk.kind);
        let mut surfaced_block_id = false;
        for rep in &blk.representations {
            let max_b = match rep.paradigm.as_str() {
                "imp.view@1" => MAX_VIEW_SPEC_BYTES,
                "imp.doc@1" => MAX_DOC_SPEC_BYTES,
                "imp.markdown@1" => MAX_MD_SPEC_BYTES,
                _ => continue,
            };
            let Some(sref) = rep.spec_ref.as_deref().map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            consumed.insert(sref.to_string());
            if !sref.starts_with("ui/") && !sref.starts_with("assets/") && !sref.starts_with("widgets/") {
                consumed.insert(format!("assets/{sref}"));
            }
            let Some(raw) = read_plugin_spec_text(src, sref, max_b) else {
                eprintln!(
                    "[impromptu-ui] warning: skipping unreadable/oversized spec_ref '{sref}' in plugin '{}'",
                    bundle.name
                );
                continue;
            };
            let stem = file_stem_slug(sref);
            let loc = sanitize_slug(local);
            let sid = serde_json::from_str::<Value>(&raw)
                .ok()
                .and_then(|v| v.get("id").and_then(Value::as_str).and_then(sanitize_slug));
            let cands = if is_paired {
                [stem, sid, loc]
            } else {
                [loc, stem, sid]
            };
            let Some((cid, slug)) = claim_plugin_slug(&bundle.name, &cands, claimed_ids) else {
                continue;
            };
            match build_verified_declarative_class(&DeclBuildInput {
                class_id: &cid,
                slug: &slug,
                plugin: Some(&bundle.name),
                owner: &owner,
                origin: blk_meta.origin,
                ring: blk_meta.ring,
                trust: blk_meta.trust,
                first_party: blk_meta.first_party,
                tainted_override: blk_meta.tainted_bundle,
                paradigm: &rep.paradigm,
                raw_text: Some(&raw),
                raw_val: None,
                rel_path: sref,
                title_override: (!blk.title.trim().is_empty()).then_some(blk.title.trim()),
                description: blk.description.as_deref(),
                icon: blk.icon.as_deref(),
                block_caps: Some(&blk.capabilities),
                disk_mirror_path: None,
                surfaces: surfaces_for_rep(&rep.display_modes, true, true),
                size_slot: slot_for_rep(&rep.size_slots),
            }) {
                Ok(cls) => {
                    sig_items.push(json!([
                        &bundle.name,
                        &bundle.tree_sha16,
                        &cid,
                        cls.pointer("/class/spec_sha256"),
                    ]));
                    if cid == blk.kind {
                        surfaced_block_id = true;
                    }
                    claimed_ids.insert(cid);
                    classes.push(cls);
                }
                Err(e) => eprintln!(
                    "[impromptu-ui] warning: skipping invalid spec_ref '{sref}' in plugin '{}': {e}",
                    bundle.name
                ),
            }
        }
        if is_paired || surfaced_block_id || blk.representations.is_empty() {
            continue;
        }
        if let Some(cls) = project_standalone_bundle_block(bundle, &blk_meta, blk, local, &owner, claimed_ids) {
            let cid = cls.pointer("/class/id").and_then(Value::as_str).unwrap_or("").to_string();
            sig_items.push(json!([&bundle.name, &bundle.tree_sha16, &cid, cls.pointer("/class/spec_sha256")]));
            claimed_ids.insert(cid);
            classes.push(cls);
        }
    }

    // Inline `mode = "spec"` `[[widgets]]` (no file entry; file-backed ones were adapted above).
    for w in &src.inline_spec_widgets {
        let raw_kind = w.kind.trim();
        let local = raw_kind
            .strip_prefix(&prefix)
            .or_else(|| raw_kind.strip_prefix(&norm_prefix))
            .unwrap_or(raw_kind);
        if local.is_empty() || local.contains('.') {
            continue;
        }
        let full_kind = if raw_kind.contains('.') {
            raw_kind.to_string()
        } else {
            format!("{norm_prefix}{}", raw_kind.to_ascii_lowercase())
        };
        if bundle.blocks.iter().any(|b| {
            b.kind == full_kind
                && b.representations
                    .iter()
                    .any(|r| r.entry.is_some() || r.spec_ref.is_some())
        }) {
            continue;
        }
        let Some((cid, slug)) = claim_plugin_slug(&bundle.name, &[sanitize_slug(local)], claimed_ids) else {
            continue;
        };
        let mut wcaps = vec!["ui.read".to_string()];
        let mut wreads = Vec::new();
        for tbl in &w.tables {
            let t = tbl.trim();
            if is_valid_icon_ident(t) && !wreads.iter().any(|x| x == t) {
                wcaps.push(format!("state.read:{t}"));
                wreads.push(t.to_string());
            }
        }
        let w_manifest = CapabilityManifest {
            capabilities: wcaps,
            reads: (!wreads.is_empty()).then_some(wreads),
            writes: None,
            tainted: None,
        };
        let eff_ring = if meta.first_party { "ring2" } else { meta.ring };
        if let Ok(cls) = build_verified_declarative_class(&DeclBuildInput {
            class_id: &cid,
            slug: &slug,
            plugin: Some(&bundle.name),
            owner: &owner,
            origin: "plugin",
            ring: eff_ring,
            trust: "sandboxed",
            first_party: false,
            tainted_override: meta.tainted_bundle,
            paradigm: "imp.view@1",
            raw_text: None,
            raw_val: w.spec.clone(),
            rel_path: "plugin.toml",
            title_override: (!w.title.trim().is_empty()).then_some(w.title.trim()),
            description: None,
            icon: None,
            block_caps: Some(&w_manifest),
            disk_mirror_path: None,
            surfaces: json!(["inline", "split", "pane", "grid", "page"]),
            size_slot: "md",
        }) {
            sig_items.push(json!([&bundle.name, &bundle.tree_sha16, &cid, cls.pointer("/class/spec_sha256")]));
            claimed_ids.insert(cid);
            classes.push(cls);
        }
    }

    // Confined `ui/views/*.view.json` (in cached plugin tree) & `widgets/*.view.json`.
    let mut file_entries: Vec<(String, String)> = Vec::new();
    for rel in bundle.view_json_tree_keys().into_iter().take(64) {
        if !consumed.contains(&rel) {
            match bundle.read_tree_asset_utf8(&rel, MAX_VIEW_SPEC_BYTES) {
                Some(raw) => file_entries.push((rel, raw)),
                None => eprintln!(
                    "[impromptu-ui] warning: skipping unreadable/oversized prebuilt view '{rel}' in plugin '{}'",
                    bundle.name
                ),
            }
        }
    }
    for (rel, raw) in &src.extra_view_files {
        if !consumed.contains(rel) {
            file_entries.push((rel.clone(), raw.clone()));
        }
    }
    for (rel, raw) in file_entries {
        let fname = rel.rsplit('/').next().unwrap_or("");
        let raw_stem = fname.strip_suffix(".view.json").unwrap_or("");
        if !is_valid_view_slug(raw_stem) {
            eprintln!(
                "[impromptu-ui] warning: skipping prebuilt view '{rel}' in plugin '{}': invalid slug '{raw_stem}'",
                bundle.name
            );
            continue;
        }
        let Some((cid, slug)) =
            claim_plugin_slug(&bundle.name, &[Some(raw_stem.to_string())], claimed_ids)
        else {
            continue;
        };
        match build_verified_declarative_class(&DeclBuildInput {
            class_id: &cid,
            slug: &slug,
            plugin: Some(&bundle.name),
            owner: &owner,
            origin: meta.origin,
            ring: meta.ring,
            trust: meta.trust,
            first_party: meta.first_party,
            tainted_override: meta.tainted_bundle,
            paradigm: "imp.view@1",
            raw_text: Some(&raw),
            raw_val: None,
            rel_path: &rel,
            title_override: None,
            description: None,
            icon: None,
            block_caps: None,
            disk_mirror_path: None,
            surfaces: json!(["inline", "split", "pane", "grid", "page"]),
            size_slot: "md",
        }) {
            Ok(cls) => {
                sig_items.push(json!([&bundle.name, &bundle.tree_sha16, &cid, cls.pointer("/class/spec_sha256")]));
                claimed_ids.insert(cid);
                classes.push(cls);
            }
            Err(e) => eprintln!(
                "[impromptu-ui] warning: skipping invalid prebuilt view '{rel}' in plugin '{}': {e}",
                bundle.name
            ),
        }
    }
}

fn project_standalone_bundle_block(
    bundle: &crate::asset_pack::MvpPluginBundle,
    meta: &PrebuiltPluginMeta<'_>,
    blk: &BlockKindDecl,
    local: &str,
    owner: &str,
    claimed_ids: &BTreeSet<String>,
) -> Option<Value> {
    let mut chosen: Option<(&'static str, &RepresentationOffer, String)> = None;
    for rep in &blk.representations {
        if is_chrome_only(&rep.display_modes) {
            continue;
        }
        match rep.paradigm.as_str() {
            "imp.module@1" if meta.first_party => {
                let entry = rep
                    .entry
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("ui/dist/index.js");
                if entry.starts_with("ui/dist/")
                    && (entry.ends_with(".js") || entry.ends_with(".mjs"))
                    && bundle.has_tree_key(entry)
                {
                    chosen = Some(("imp.module@1", rep, entry.to_string()));
                    break;
                }
            }
            "imp.frame@1" if !meta.tainted_bundle && (meta.first_party || meta.widgets_granted) => {
                let Some(entry) = rep.entry.as_deref().map(str::trim).filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if !(entry.ends_with(".js") || entry.ends_with(".mjs")) {
                    continue;
                }
                let in_tree = bundle.has_tree_key(entry)
                    || entry
                        .strip_prefix("assets/")
                        .is_some_and(|stripped| bundle.has_tree_key(stripped));
                if in_tree {
                    let norm = if entry.starts_with("ui/") || entry.starts_with("assets/") {
                        entry.to_string()
                    } else {
                        format!("assets/{entry}")
                    };
                    chosen = Some(("imp.frame@1", rep, norm));
                    break;
                }
            }
            _ => {}
        }
    }
    let (paradigm, rep, entry) = chosen?;
    let (cid, slug) = claim_plugin_slug(&bundle.name, &[sanitize_slug(local)], claimed_ids)?;
    let title = if blk.title.trim().is_empty() {
        slug.as_str()
    } else {
        blk.title.trim()
    };
    let description = blk
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(title);
    let icon = blk
        .icon
        .as_deref()
        .map(str::trim)
        .filter(|s| is_valid_icon_ident(s))
        .unwrap_or("eye");
    let (caps_val, reads) = merge_block_capabilities(meta.first_party, Some(blk), None);
    let ownership = build_data_ownership(&reads, None, &[], None);
    let spec = if paradigm == "imp.frame@1" {
        let mut o = Map::new();
        o.insert("entry".into(), json!(entry));
        o.insert("title".into(), json!(title));
        o.insert("protocol".into(), json!("imp"));
        Value::Object(o)
    } else {
        json!({
            "v": 1,
            "paradigm": "imp.module@1",
            "plugin": bundle.name,
            "block_kind": blk.kind,
            "entry": entry,
        })
    };
    let spec_sha256 = sha256_hex_json(&spec);
    let surfaces = surfaces_for_rep(&rep.display_modes, false, paradigm != "imp.module@1");
    Some(json!({
        "node_version": 1,
        "owner": owner,
        "updated_at_ms": 0,
        "class": {
            "id": cid,
            "slug": slug,
            "title": title,
            "description": description,
            "icon": icon,
            "origin": meta.origin,
            "plugin": bundle.name,
            "paradigm": paradigm,
            "class_version": 1,
            "lkg_version": 1,
            "spec": spec,
            "spec_sha256": spec_sha256,
            "params_schema": {},
            "capabilities": caps_val,
            "granted_manifest": caps_val,
            "data_ownership": ownership,
            "supported_surfaces": surfaces,
            "default_size_slot": slot_for_rep(&rep.size_slots),
            "ring": meta.ring,
            "trust": meta.trust,
            "tainted": false,
            "lifecycle": "active",
        }
    }))
}

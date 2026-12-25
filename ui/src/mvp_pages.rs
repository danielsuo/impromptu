//! UI-side `[[ui.pages]]` provenance filtering, asset-tree binding, and deterministic
//! cross-plugin collision resolution over the shared `impromptu_services` manifest parser
//! (`specs/workbench.md` §7).

use impromptu_services::blocks::BlockKindDecl;
use impromptu_services::contracts::arch_pages::{
    MvpPageAuxParadigm, MAX_PAGES_PER_PLUGIN, SHELL_RESERVED_PAGE_IDS,
    SHELL_RESERVED_SLASH_TRIGGERS, WORKBENCH_PLUGIN,
};
pub use impromptu_services::contracts::arch_pages::is_valid_page_id;
pub(crate) use impromptu_services::contracts::arch_pages::{
    parse_plugin_pages_checked, parse_plugin_pages_isolated, MvpPageMode, MvpPluginPageDecl,
};
#[cfg(test)]
pub(crate) use impromptu_services::contracts::arch_pages::{MvpPageLayout, MvpPageNav};
use std::collections::{BTreeSet, HashMap};

/// Returns `true` when `cap` is a strictly read-only capability permitted on auxiliary views
/// (and non-wildcard when `tainted`).
pub(crate) fn is_read_only_aux_capability(cap: &str, tainted: bool) -> bool {
    if tainted && cap.ends_with(":*") {
        return false;
    }
    crate::surface_verify::is_taint_safe_capability(cap)
}

/// Resolves a validated `aux_views[].spec_ref` (`ui/<rel>.json` or `assets/<rel>.json`) to its
/// canonical key inside a plugin's verified asset tree (`assets/` is indexed unprefixed on disk).
pub(crate) fn resolve_aux_spec_tree_key(
    spec_ref: &str,
    has_key: impl Fn(&str) -> bool,
) -> Option<&str> {
    if has_key(spec_ref) {
        return Some(spec_ref);
    }
    spec_ref.strip_prefix("assets/").filter(|k| has_key(k))
}

/// Stamps server-derived read-only `capabilities` and `tainted` onto every page's `aux_views`
/// from its paired `[[ui.blocks]]` declaration (enforcing `0` `imp.module@1` outside Ring 1 and
/// strict read-only clamping on Ring 2/3/tainted surfaces).
pub(crate) fn stamp_page_aux_provenance(
    pages: &mut [MvpPluginPageDecl],
    blocks: &[BlockKindDecl],
    first_party: bool,
    tainted: bool,
) {
    for page in pages.iter_mut() {
        let fallback_block = page.widget.as_deref();
        page.aux_views.retain_mut(|aux| {
            let eff_tainted = tainted || aux.tainted;
            if (!first_party || eff_tainted) && aux.paradigm == MvpPageAuxParadigm::ImpModuleV1 {
                return false;
            }
            aux.tainted = eff_tainted;
            let deny_wildcard = eff_tainted || !first_party;
            let mut caps = BTreeSet::new();
            caps.insert("ui.read".to_string());
            let blk = aux
                .block
                .as_deref()
                .or(fallback_block)
                .and_then(|kind| blocks.iter().find(|b| b.kind == kind));
            if let Some(b) = blk {
                for c in &b.capabilities.capabilities {
                    if is_read_only_aux_capability(c, deny_wildcard) {
                        caps.insert(c.clone());
                    }
                }
            } else {
                for c in &aux.capabilities {
                    if is_read_only_aux_capability(c, deny_wildcard) {
                        caps.insert(c.clone());
                    }
                }
            }
            aux.capabilities = caps.into_iter().collect();
            true
        });
    }
}

/// Enforces server-derived G1 trust-ring and `Capability::Widgets` gates on parsed `[[ui.pages]]`
/// (`specs/blocks.md` §2.6 `G1`, §6.1, `OD-5(A)`):
/// - First-party (`ring1a` / `ring1b`) plugins may publish both `mode = "module"` and `mode = "frame"`,
///   plus `imp.module@1`, `imp.view@1`, and `imp.doc@1` `aux_views`.
/// - Non-first-party plugins require effective `Capability::Widgets`, always strip `mode = "module"`
///   pages and `imp.module@1` `aux_views` (no main-frame ESM execution outside Ring 1), clamp
///   `aux_views` to read-only capabilities, and strip `mode = "frame"` when declarative-only
///   (`ring3b` / tainted).
pub(crate) fn filter_pages_for_provenance(
    plugin: &str,
    source: &str,
    mut pages: Vec<MvpPluginPageDecl>,
    first_party: bool,
    widgets_granted: bool,
    declarative_only: bool,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    if pages.is_empty() {
        return pages;
    }
    if first_party {
        if declarative_only {
            for page in &mut pages {
                page.aux_views.retain_mut(|aux| {
                    if aux.paradigm == MvpPageAuxParadigm::ImpModuleV1 {
                        false
                    } else {
                        aux.tainted = true;
                        aux.capabilities
                            .retain(|c| is_read_only_aux_capability(c, true));
                        true
                    }
                });
            }
        }
        return pages;
    }
    if !widgets_granted {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(pages.len());
    for mut page in pages {
        let page_id = page.id.clone();
        page.aux_views.retain_mut(|aux| {
            if aux.paradigm == MvpPageAuxParadigm::ImpModuleV1 {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{page_id}' aux_views '{}' in {source} ignored: paradigm 'imp.module@1' requires first-party trust",
                    aux.id
                ));
                return false;
            }
            if declarative_only {
                aux.tainted = true;
            }
            aux.capabilities
                .retain(|c| is_read_only_aux_capability(c, true));
            true
        });
        match page.mode {
            MvpPageMode::Module => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' in {source} ignored: mode = \"module\" requires first-party trust",
                page.id
            )),
            MvpPageMode::Frame if declarative_only => warnings.push(format!(
                "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' in {source} ignored: mode = \"frame\" is disallowed for tainted ring3b plugins",
                page.id
            )),
            MvpPageMode::Frame => out.push(page),
        }
    }
    out
}

/// Binds parsed `[[ui.pages]]` (and `aux_views`) against the plugin's verified asset tree:
/// - `mode = "module"` requires `has_entry` (`ui/dist/index.js` present).
/// - `mode = "frame"` requires `frame_entry` (and `detail_frame_entry` when split) to exist in
///   sorted `tree_keys` and synthesizes `/plugin-assets/<plugin>/<sha16>/<entry>` URLs.
/// - `aux_views`: `imp.module@1` requires `has_entry`; `imp.view@1` / `imp.doc@1` requires
///   `spec_ref` in `tree_keys` and stamps `/plugin-assets/<plugin>/<sha16>/<spec_ref>` into
///   `spec_url` (isolating invalid aux entries without dropping valid pages).
pub(crate) fn bind_pages_to_tree(
    plugin: &str,
    tree_sha16: &str,
    has_entry: bool,
    tree_keys: &[String],
    pages: Vec<MvpPluginPageDecl>,
    warnings: &mut Vec<String>,
) -> Vec<MvpPluginPageDecl> {
    let base = format!("/plugin-assets/{plugin}/{tree_sha16}");
    let has_key = |k: &str| tree_keys.binary_search_by(|p| p.as_str().cmp(k)).is_ok();
    let mut out = Vec::with_capacity(pages.len());
    for mut page in pages {
        match page.mode {
            MvpPageMode::Module => {
                if !has_entry {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: mode = \"module\" requires ui/dist/index.js",
                        page.id
                    ));
                    continue;
                }
            }
            MvpPageMode::Frame => {
                let Some(fe) = page.frame_entry.take() else {
                    continue;
                };
                if !has_key(&fe) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: frame_entry '{fe}' missing from verified asset tree",
                        page.id
                    ));
                    continue;
                }
                page.frame_url = Some(format!("{base}/{fe}"));
                if let Some(dfe) = page.detail_frame_entry.take() {
                    if !has_key(&dfe) {
                        warnings.push(format!(
                            "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{}' ignored: detail_frame_entry '{dfe}' missing from verified asset tree",
                            page.id
                        ));
                        continue;
                    }
                    page.detail_frame_url = Some(format!("{base}/{dfe}"));
                }
            }
        }
        let page_id = page.id.clone();
        page.aux_views.retain_mut(|aux| match aux.paradigm {
            MvpPageAuxParadigm::ImpModuleV1 => {
                if !has_entry {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{page_id}' aux_views '{}' ignored: imp.module@1 requires ui/dist/index.js",
                        aux.id
                    ));
                    return false;
                }
                true
            }
            MvpPageAuxParadigm::ImpViewV1 | MvpPageAuxParadigm::ImpDocV1 => {
                let Some(sr) = aux.spec_ref.as_deref() else {
                    return false;
                };
                let Some(key) = resolve_aux_spec_tree_key(sr, has_key) else {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' [[ui.pages]] id '{page_id}' aux_views '{}' ignored: spec_ref '{sr}' missing from verified asset tree",
                        aux.id
                    ));
                    return false;
                };
                aux.spec_url = Some(format!("{base}/{key}"));
                true
            }
        });
        out.push(page);
    }
    out
}

/// Validates a dynamic promoted Views page identifier (`^v_[a-z0-9][a-z0-9_-]{0,29}$`, non-reserved).
pub(crate) fn is_valid_promoted_view_page_id(raw: &str) -> bool {
    let Some(suffix) = raw.strip_prefix("v_") else {
        return false;
    };
    is_valid_page_id(raw)
        && matches!(suffix.as_bytes().first(), Some(b'a'..=b'z' | b'0'..=b'9'))
        && !SHELL_RESERVED_PAGE_IDS.contains(&raw)
        && !SHELL_RESERVED_PAGE_IDS.contains(&suffix)
        && !matches!(suffix, "__proto__" | "prototype" | "constructor")
}

pub(crate) struct PromotedViewPageInput {
    pub page_slug: String,
    pub instance_id: String,
    pub title: String,
    pub description: String,
    pub icon: String,
    pub primary_nav: bool,
    pub order: u32,
}

fn clamp_single_line(raw: &str, max_chars: usize, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let base = if trimmed.is_empty() { fallback } else { trimmed.as_str() };
    let cut: String = base.chars().take(max_chars).collect();
    let out = cut.trim_end();
    if out.is_empty() { fallback.to_string() } else { out.to_string() }
}

/// Builds a validated `[[ui.pages]]` wire descriptor for a live promoted `surface = "page"`
/// `ViewInstance` owned by the first-party `views` plugin (`/?view=v_<slug>` -> `views.page`),
/// verified directly through the shared `parse_plugin_pages_checked` manifest validator.
pub(crate) fn build_promoted_view_page(inp: PromotedViewPageInput) -> Option<MvpPluginPageDecl> {
    if !is_valid_promoted_view_page_id(&inp.page_slug) {
        return None;
    }
    let inst_id = inp.instance_id.trim();
    if inst_id.is_empty() || inst_id.chars().count() > 64 || inst_id.chars().any(char::is_control) {
        return None;
    }
    let title = clamp_single_line(&inp.title, 48, &inp.page_slug);
    let fallback_desc = format!("Open {title}.");
    let description = clamp_single_line(&inp.description, 160, &fallback_desc);
    let aria_label = clamp_single_line(&title, 64, &inp.page_slug);
    let icon_cand = inp.icon.trim().replace('_', "-");
    let icon_ok = {
        let b = icon_cand.as_bytes();
        matches!(b.first(), Some(b'a'..=b'z'))
            && b.len() <= 32
            && b[1..].iter().all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
    };
    let icon = if icon_ok { icon_cand.as_str() } else { "eye" };
    let nav = if inp.primary_nav { "primary" } else { "none" };
    let nav_order = (80_i64 + i64::from(inp.order)).clamp(0, 999);
    let default_priority = if inp.primary_nav { 920 } else { 930 };
    let search_placeholder = clamp_single_line(&format!("Search {title}..."), 160, "Search view...");
    let mut raw = serde_json::json!({
        "id": inp.page_slug,
        "title": title,
        "description": description,
        "icon": icon,
        "aria_label": aria_label,
        "nav": nav,
        "nav_order": nav_order,
        "default_priority": default_priority,
        "mode": "module",
        "layout": "pane",
        "widget": "views.page",
        "params": ["view_id", "section", "q"],
        "param_defaults": { "view_id": inst_id },
        "filter_params": ["q"],
        "keep_inactive_filters": false,
        "unwind_params": ["section"],
        "omnibox": true,
        "focus": true,
        "search": {
            "enabled": true,
            "label": title,
            "placeholder": search_placeholder,
            "icon": icon,
        },
        "offline": {
            "node_tag_tiers": [
                ["view_class", "view_instance"],
                ["view_revision", "view_record"],
            ],
            "row_table_tiers": [],
            "row_budget_pct": 20,
            "edge_budget_pct": 15,
        },
    });
    if !SHELL_RESERVED_SLASH_TRIGGERS.contains(&inp.page_slug.as_str()) {
        raw["slash"] = serde_json::Value::String(inp.page_slug);
    }
    parse_plugin_pages_checked("views", vec![raw]).ok()?.into_iter().next()
}

/// Appends dynamic promoted `v_<slug>` pages to the enabled first-party `views` bundle without
/// shadowing any static manifest `[[ui.pages]]` ID, alias, or slash trigger across enabled plugins.
pub(crate) fn append_promoted_view_pages(
    bundles: &mut [super::asset_pack::MvpPluginBundle],
    promoted: Vec<MvpPluginPageDecl>,
) {
    if promoted.is_empty() {
        return;
    }
    let Some(views_idx) = bundles
        .iter()
        .position(|b| b.name == "views" && b.is_first_party() && b.entry_url.is_some())
    else {
        return;
    };
    let mut claimed_ids = BTreeSet::new();
    let mut claimed_slashes = BTreeSet::new();
    for bundle in bundles.iter() {
        for page in &bundle.pages {
            claimed_ids.insert(page.id.clone());
            if let Some(ref sl) = page.slash {
                claimed_slashes.insert(sl.clone());
            }
            for alias in &page.aliases {
                claimed_ids.insert(alias.id.clone());
                if let Some(ref sl) = alias.slash {
                    claimed_slashes.insert(sl.clone());
                }
            }
        }
    }
    for mut page in promoted {
        if bundles[views_idx].pages.len() >= MAX_PAGES_PER_PLUGIN {
            break;
        }
        if !is_valid_promoted_view_page_id(&page.id) || !claimed_ids.insert(page.id.clone()) {
            continue;
        }
        if page
            .slash
            .as_ref()
            .is_some_and(|sl| !claimed_slashes.insert(sl.clone()))
        {
            page.slash = None;
            page.slash_arg_param = None;
        }
        bundles[views_idx].pages.push(page);
    }
}

/// Deterministic 3-pass cross-plugin collision resolution (`specs/workbench.md` §7.5.3):
/// 1. `plugin == "workbench"` (`settings` is unconditionally unoverridable),
/// 2. `is_builtin == true` before external `plugin_roots` (`is_builtin == false`),
/// 3. ascending lexical plugin `name`, then manifest declaration order.
///
/// Pass 1 claims primary `page.id`s; Pass 2 claims `aliases[*].id` (never shadowing any primary
/// `page.id`); Pass 3 claims `slash` triggers (primary before alias, same precedence order).
/// Returns exact `[impromptu-ui] warning:` messages for every dropped duplicate.
pub(crate) fn resolve_mvp_plugin_pages(bundles: &mut [super::asset_pack::MvpPluginBundle]) -> Vec<String> {
    let mut order: Vec<usize> = (0..bundles.len()).collect();
    order.sort_by(|&a, &b| {
        let ba = &bundles[a];
        let bb = &bundles[b];
        (
            !(ba.is_first_party() && ba.name == WORKBENCH_PLUGIN),
            !ba.is_first_party(),
            ba.name.as_str(),
        )
            .cmp(&(
                !(bb.is_first_party() && bb.name == WORKBENCH_PLUGIN),
                !bb.is_first_party(),
                bb.name.as_str(),
            ))
    });

    let mut warnings = Vec::new();
    let mut claimed_ids: HashMap<String, String> = HashMap::new();

    // Pass 1: primary page IDs.
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        bundles[idx].pages.retain(|page| {
            if let Some(winner) = claimed_ids.get(&page.id) {
                warnings.push(format!(
                    "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] id '{}' ignored (owned by '{winner}')",
                    page.id
                ));
                false
            } else {
                claimed_ids.insert(page.id.clone(), plugin.clone());
                true
            }
        });
    }

    // Pass 2: alias IDs (never shadow any primary page ID from Pass 1).
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        for page in &mut bundles[idx].pages {
            let page_id = page.id.clone();
            page.aliases.retain(|alias| {
                if let Some(winner) = claimed_ids.get(&alias.id) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] alias '{}' on page '{page_id}' ignored (owned by '{winner}')",
                        alias.id
                    ));
                    false
                } else {
                    claimed_ids.insert(alias.id.clone(), plugin.clone());
                    true
                }
            });
        }
    }

    // Pass 3: slash triggers (primary pages first, then aliases, same bundle precedence).
    let mut claimed_slashes: HashMap<String, String> = HashMap::new();
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        for page in &mut bundles[idx].pages {
            if let Some(ref sl) = page.slash {
                if let Some(winner) = claimed_slashes.get(sl) {
                    warnings.push(format!(
                        "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] slash '{sl}' on page '{}' ignored (owned by '{winner}')",
                        page.id
                    ));
                    page.slash = None;
                    page.slash_arg_param = None;
                } else {
                    claimed_slashes.insert(sl.clone(), plugin.clone());
                }
            }
        }
    }
    for &idx in &order {
        let plugin = bundles[idx].name.clone();
        for page in &mut bundles[idx].pages {
            let page_id = page.id.clone();
            for alias in &mut page.aliases {
                if let Some(ref sl) = alias.slash {
                    if let Some(winner) = claimed_slashes.get(sl) {
                        warnings.push(format!(
                            "[impromptu-ui] warning: plugin '{plugin}' duplicate [[ui.pages]] slash '{sl}' on page '{page_id}' alias '{}' ignored (owned by '{winner}')",
                            alias.id
                        ));
                        alias.slash = None;
                        alias.slash_arg_param = None;
                    } else {
                        claimed_slashes.insert(sl.clone(), plugin.clone());
                    }
                }
            }
        }
    }

    warnings
}

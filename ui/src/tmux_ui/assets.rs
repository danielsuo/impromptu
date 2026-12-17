//! Embedded and hot-reloaded frontend assets, ESM importmap bundles, and HTML shells.

use crate::command_palette_widget::read_command_palette_js;
use crate::models_widget::{MODELS_BRIDGE_JS, MODELS_BRIDGE_PARTS};
use impromptu_feedback::{
    FEEDBACK_FAB_JS, FEEDBACK_HOST_JS, FEEDBACK_INDEX_JS, FEEDBACK_STYLES_JS,
    FEEDBACK_TRIAGE_JS, FEEDBACK_TYPES_JS,
};
use impromptu_host::config::canonical_root_check;
use impromptu_skills::widget::SKILLS_WIDGET_JS;
use impromptu_tmux::web::INDEX_HTML;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const STORE_WIDGETS_JS: &str = include_str!("../../assets/dist/store_widgets.js");
const TAGS_WIDGET_JS: &str = include_str!("../../assets/dist/tags_widget.js");
pub(crate) const TAPE_WIDGET_JS: &str = include_str!("../../../plugins/tape/assets/dist/widget.js");

pub(crate) const RUNTIME_UPDATES_JS: &str = include_str!("../../assets/dist/runtime_updates.js");
pub(crate) const RUNTIME_SANDBOX_JS: &str = include_str!("../../assets/dist/runtime_sandbox.js");
pub(crate) const RUNTIME_JS: &str = include_str!("../../assets/dist/runtime.js");
pub(crate) const TOKENS_RUNTIME_JS: &str = include_str!("../../assets/dist/tokens_runtime.js");
pub(crate) const MODEL_PICKER_JS: &str = include_str!("../../assets/dist/model_picker.js");
pub(crate) const AGENT_MANAGER_JS: &str = include_str!("../../assets/dist/agent_manager.js");
pub(crate) const IMPROMPTU_VIEWS_JS: &str = include_str!("../../assets/dist/impromptu_views.js");
pub(crate) const PROJECT_VIEWS_JS: &str = include_str!("../../assets/dist/project_views.js");
pub(crate) const CHANNEL_VIEWS_JS: &str = include_str!("../../assets/dist/channel_views.js");
pub(crate) const BAR_WIDGETS_JS: &str = include_str!("../../assets/dist/bar_widgets.js");
pub(crate) const PLUGIN_GRAPH_JS: &str = include_str!("../../assets/dist/plugin_graph.js");
pub(crate) const SETTINGS_WIDGET_JS: &str = include_str!("../../assets/dist/settings_widget.js");
pub(crate) const FEEDBACK_WIDGET_JS: &str = include_str!("../../assets/dist/feedback_widget.js");
pub(crate) const PET_WIDGET_JS: &str = include_str!("../../assets/dist/pet_widget.js");
pub(crate) const GALLERY_WIDGET_JS: &str = include_str!("../../assets/dist/gallery_widget.js");
pub(crate) const PANE_DRAG_JS: &str = include_str!("../../assets/dist/pane_drag.js");
pub(crate) const PANE_UX_JS: &str = include_str!("../../assets/dist/pane_ux.js");

const COMPONENT_MODULES: &[(&str, &str)] = &[
    ("motion.js", include_str!("../../components/dist/motion.js")),
    ("format.js", include_str!("../../components/dist/format.js")),
    ("icon.js", include_str!("../../components/dist/icon.js")),
    ("button.js", include_str!("../../components/dist/button.js")),
    ("card.js", include_str!("../../components/dist/card.js")),
    ("banner.js", include_str!("../../components/dist/banner.js")),
    ("popup.js", include_str!("../../components/dist/popup.js")),
    ("drawer.js", include_str!("../../components/dist/drawer.js")),
    ("menu.js", include_str!("../../components/dist/menu.js")),
    ("emoji_data.js", include_str!("../../components/dist/emoji_data.js")),
    ("composer_helpers.js", include_str!("../../components/dist/composer_helpers.js")),
    ("emoji_picker.js", include_str!("../../components/dist/emoji_picker.js")),
    ("composer_rich_md.js", include_str!("../../components/dist/composer_rich_md.js")),
    ("composer_rich.js", include_str!("../../components/dist/composer_rich.js")),
    ("composer.js", include_str!("../../components/dist/composer.js")),
    ("badge.js", include_str!("../../components/dist/badge.js")),
    ("item_row.js", include_str!("../../components/dist/item_row.js")),
    ("toolbar.js", include_str!("../../components/dist/toolbar.js")),
    ("field.js", include_str!("../../components/dist/field.js")),
    ("tabs.js", include_str!("../../components/dist/tabs.js")),
    ("state.js", include_str!("../../components/dist/state.js")),
    ("stream_log.js", include_str!("../../components/dist/stream_log.js")),
    ("detail_kv.js", include_str!("../../components/dist/detail_kv.js")),
    ("pull_to_refresh.js", include_str!("../../components/dist/pull_to_refresh.js")),
    ("construction.js", include_str!("../../components/dist/construction.js")),
    ("toast.js", include_str!("../../components/dist/toast.js")),
    ("fab.js", include_str!("../../components/dist/fab.js")),
    ("list.js", include_str!("../../components/dist/list.js")),
    ("feed.js", include_str!("../../components/dist/feed.js")),
    (
        "feed_composer.js",
        include_str!("../../components/dist/feed_composer.js"),
    ),
    (
        "highlight_worker.js",
        include_str!("../../components/dist/highlight_worker.js"),
    ),
    (
        "post_markdown.js",
        include_str!("../../components/dist/post_markdown.js"),
    ),
    (
        "message_feed.js",
        include_str!("../../components/dist/message_feed.js"),
    ),
    ("table.js", include_str!("../../components/dist/table.js")),
    ("board.js", include_str!("../../components/dist/board.js")),
    ("sparkline.js", include_str!("../../components/dist/sparkline.js")),
    ("timeseries_chart.js", include_str!("../../components/dist/timeseries_chart.js")),
    ("filter_bar.js", include_str!("../../components/dist/filter_bar.js")),
    ("proposal_bar.js", include_str!("../../components/dist/proposal_bar.js")),
    ("confirm_gate.js", include_str!("../../components/dist/confirm_gate.js")),
    ("quota_norm.js", include_str!("../../components/dist/quota_norm.js")),
    ("registry.js", include_str!("../../components/dist/registry.js")),
    ("feedback_fab.js", include_str!("../../components/dist/feedback_fab.js")),
    ("feedback_canvas.js", include_str!("../../components/dist/feedback_canvas.js")),
    ("feedback_modal.js", include_str!("../../components/dist/feedback_modal.js")),
    ("index.js", include_str!("../../components/dist/index.js")),
];

const SDK_MODULES: &[(&str, &str)] = &[
    ("components.js", include_str!("../../sdk/dist/components.js")),
    ("motion.js", include_str!("../../sdk/dist/motion.js")),
    ("store.js", include_str!("../../sdk/dist/store.js")),
    ("doors.js", include_str!("../../sdk/dist/doors.js")),
];


pub(crate) const CORE_MODULES: &[(&str, &str)] = &[
    ("doors.js", include_str!("../../core/dist/doors.js")),
    ("store_client.js", include_str!("../../core/dist/store_client.js")),
    ("view_spec.js", include_str!("../../core/dist/view_spec.js")),
];

pub(crate) const CORE_SUBMODULES: &[(&str, &str, &str)] = &[
    (
        "sse_mux",
        "index.js",
        include_str!("../../core/sse_mux/dist/index.js"),
    ),
    (
        "sse_mux",
        "worker.js",
        include_str!("../../core/sse_mux/dist/worker.js"),
    ),
    (
        "selection_bus",
        "index.js",
        include_str!("../../core/selection_bus/dist/index.js"),
    ),
    (
        "workspace",
        "index.js",
        include_str!("../../core/workspace/dist/index.js"),
    ),
    (
        "workspace",
        "types.js",
        include_str!("../../core/workspace/dist/types.js"),
    ),
    (
        "workspace",
        "actions.js",
        include_str!("../../core/workspace/dist/actions.js"),
    ),
    (
        "workspace",
        "styles.js",
        include_str!("../../core/workspace/dist/styles.js"),
    ),
    (
        "workspace",
        "layout.js",
        include_str!("../../core/workspace/dist/layout.js"),
    ),
    (
        "workspace",
        "chrome.js",
        include_str!("../../core/workspace/dist/chrome.js"),
    ),
    (
        "workspace",
        "stage.js",
        include_str!("../../core/workspace/dist/stage.js"),
    ),
    (
        "workspace",
        "navigation.js",
        include_str!("../../core/workspace/dist/navigation.js"),
    ),
    (
        "workspace",
        "drag.js",
        include_str!("../../core/workspace/dist/drag.js"),
    ),
    (
        "workspace",
        "overlay.js",
        include_str!("../../core/workspace/dist/overlay.js"),
    ),
];

pub(crate) const WIDGET_MODULES: &[(&str, &str, &str)] = &[
    (
        "construction",
        "index.js",
        include_str!("../../widgets/construction/dist/index.js"),
    ),
    (
        "construction",
        "live_builder.js",
        include_str!("../../widgets/construction/dist/live_builder.js"),
    ),
    (
        "feedback",
        "index.js",
        FEEDBACK_INDEX_JS,
    ),
    (
        "feedback",
        "types.js",
        FEEDBACK_TYPES_JS,
    ),
    (
        "feedback",
        "styles.js",
        FEEDBACK_STYLES_JS,
    ),
    (
        "feedback",
        "feedback_host.js",
        FEEDBACK_HOST_JS,
    ),
    (
        "feedback",
        "feedback_fab.js",
        FEEDBACK_FAB_JS,
    ),
    (
        "feedback",
        "feedback_triage.js",
        FEEDBACK_TRIAGE_JS,
    ),
    (
        "aux",
        "index.js",
        include_str!("../../widgets/aux/dist/index.js"),
    ),
    (
        "aux",
        "types.js",
        include_str!("../../widgets/aux/dist/types.js"),
    ),
    (
        "aux",
        "styles.js",
        include_str!("../../widgets/aux/dist/styles.js"),
    ),
    (
        "aux",
        "renderers.js",
        include_str!("../../widgets/aux/dist/renderers.js"),
    ),
    (
        "aux",
        "aux_pane.js",
        include_str!("../../widgets/aux/dist/aux_pane.js"),
    ),
    (
        "inbox",
        "index.js",
        include_str!("../../widgets/inbox/dist/index.js"),
    ),
    (
        "inbox",
        "types.js",
        include_str!("../../widgets/inbox/dist/types.js"),
    ),
    (
        "inbox",
        "styles.js",
        include_str!("../../widgets/inbox/dist/styles.js"),
    ),
    (
        "inbox",
        "schema_form.js",
        include_str!("../../widgets/inbox/dist/schema_form.js"),
    ),
    (
        "inbox",
        "inbox_pane.js",
        include_str!("../../widgets/inbox/dist/inbox_pane.js"),
    ),
    (
        "branches",
        "index.js",
        include_str!("../../widgets/branches/dist/index.js"),
    ),
    (
        "branches",
        "types.js",
        include_str!("../../widgets/branches/dist/types.js"),
    ),
    (
        "branches",
        "styles.js",
        include_str!("../../widgets/branches/dist/styles.js"),
    ),
    (
        "branches",
        "branch_drawer.js",
        include_str!("../../widgets/branches/dist/branch_drawer.js"),
    ),
    (
        "friction",
        "index.js",
        include_str!("../../widgets/friction/dist/index.js"),
    ),
    (
        "friction",
        "types.js",
        include_str!("../../widgets/friction/dist/types.js"),
    ),
    (
        "friction",
        "styles.js",
        include_str!("../../widgets/friction/dist/styles.js"),
    ),
    (
        "friction",
        "friction_pane.js",
        include_str!("../../widgets/friction/dist/friction_pane.js"),
    ),
    (
        "onboarding",
        "index.js",
        include_str!("../../widgets/onboarding/dist/index.js"),
    ),
    (
        "onboarding",
        "types.js",
        include_str!("../../widgets/onboarding/dist/types.js"),
    ),
    (
        "onboarding",
        "styles.js",
        include_str!("../../widgets/onboarding/dist/styles.js"),
    ),
    (
        "onboarding",
        "onboarding_pane.js",
        include_str!("../../widgets/onboarding/dist/onboarding_pane.js"),
    ),
    (
        "bar",
        "index.js",
        include_str!("../../widgets/bar/dist/index.js"),
    ),
    (
        "bar",
        "types.js",
        include_str!("../../widgets/bar/dist/types.js"),
    ),
    (
        "bar",
        "styles.js",
        include_str!("../../widgets/bar/dist/styles.js"),
    ),
    (
        "bar",
        "shared.js",
        include_str!("../../widgets/bar/dist/shared.js"),
    ),
    (
        "bar",
        "update_dialog.js",
        include_str!("../../widgets/bar/dist/update_dialog.js"),
    ),
    (
        "bar",
        "window_bar.js",
        include_str!("../../widgets/bar/dist/window_bar.js"),
    ),
    (
        "bar",
        "header_actions.js",
        include_str!("../../widgets/bar/dist/header_actions.js"),
    ),
    (
        "bar",
        "floating.js",
        include_str!("../../widgets/bar/dist/floating.js"),
    ),
    (
        "bar",
        "decorators.js",
        include_str!("../../widgets/bar/dist/decorators.js"),
    ),
    (
        "palette",
        "index.js",
        include_str!("../../widgets/palette/dist/index.js"),
    ),
    (
        "palette",
        "types.js",
        include_str!("../../widgets/palette/dist/types.js"),
    ),
    (
        "palette",
        "styles.js",
        include_str!("../../widgets/palette/dist/styles.js"),
    ),
    (
        "palette",
        "registry.js",
        include_str!("../../widgets/palette/dist/registry.js"),
    ),
    (
        "palette",
        "sources.js",
        include_str!("../../widgets/palette/dist/sources.js"),
    ),
    (
        "palette",
        "builtin_commands.js",
        include_str!("../../widgets/palette/dist/builtin_commands.js"),
    ),
    (
        "palette",
        "llm_fallback.js",
        include_str!("../../widgets/palette/dist/llm_fallback.js"),
    ),
    (
        "palette",
        "palette.js",
        include_str!("../../widgets/palette/dist/palette.js"),
    ),
    (
        "palette",
        "shortcuts.js",
        include_str!("../../widgets/palette/dist/shortcuts.js"),
    ),
    (
        "palette",
        "dev_rebuild.js",
        include_str!("../../widgets/palette/dist/dev_rebuild.js"),
    ),
    (
        "usage",
        "quota_panel.js",
        include_str!("../../widgets/usage/dist/quota_panel.js"),
    ),
    (
        "usage",
        "index.js",
        include_str!("../../widgets/usage/dist/index.js"),
    ),
    (
        "usage",
        "types.js",
        include_str!("../../widgets/usage/dist/types.js"),
    ),
    (
        "usage",
        "styles.js",
        include_str!("../../widgets/usage/dist/styles.js"),
    ),
    (
        "usage",
        "regime.js",
        include_str!("../../widgets/usage/dist/regime.js"),
    ),
    (
        "usage",
        "guardrail_view.js",
        include_str!("../../widgets/usage/dist/guardrail_view.js"),
    ),
    (
        "usage",
        "slot_pool_view.js",
        include_str!("../../widgets/usage/dist/slot_pool_view.js"),
    ),
    (
        "usage",
        "slot_telemetry_section.js",
        include_str!("../../widgets/usage/dist/slot_telemetry_section.js"),
    ),
    (
        "usage",
        "pool_views.js",
        include_str!("../../widgets/usage/dist/pool_views.js"),
    ),
    (
        "usage",
        "usage_explorer.js",
        include_str!("../../widgets/usage/dist/usage_explorer.js"),
    ),
    (
        "models",
        "obs_types.js",
        include_str!("../../widgets/models/dist/obs_types.js"),
    ),
    (
        "models",
        "obs_styles.js",
        include_str!("../../widgets/models/dist/obs_styles.js"),
    ),
    (
        "models",
        "obs_data.js",
        include_str!("../../widgets/models/dist/obs_data.js"),
    ),
    (
        "models",
        "obs_query.js",
        include_str!("../../widgets/models/dist/obs_query.js"),
    ),
    (
        "models",
        "obs_sparkline.js",
        include_str!("../../widgets/models/dist/obs_sparkline.js"),
    ),
    (
        "models",
        "obs_advisor.js",
        include_str!("../../widgets/models/dist/obs_advisor.js"),
    ),
    (
        "models",
        "obs_explorer.js",
        include_str!("../../widgets/models/dist/obs_explorer.js"),
    ),
    (
        "models",
        "obs_detail.js",
        include_str!("../../widgets/models/dist/obs_detail.js"),
    ),
    (
        "models",
        "obs_widget.js",
        include_str!("../../widgets/models/dist/obs_widget.js"),
    ),
    (
        "models",
        "model_picker.js",
        include_str!("../../widgets/models/dist/model_picker.js"),
    ),
    (
        "channels",
        "index.js",
        include_str!("../../widgets/channels/dist/index.js"),
    ),
    (
        "channels",
        "types.js",
        include_str!("../../widgets/channels/dist/types.js"),
    ),
    (
        "channels",
        "channel_markdown.js",
        include_str!("../../widgets/channels/dist/channel_markdown.js"),
    ),
    (
        "channels",
        "channels_index.js",
        include_str!("../../widgets/channels/dist/channels_index.js"),
    ),
    (
        "channels",
        "channel_live.js",
        include_str!("../../widgets/channels/dist/channel_live.js"),
    ),
    (
        "channels",
        "channel_store.js",
        include_str!("../../widgets/channels/dist/channel_store.js"),
    ),
    (
        "channels",
        "channel_views.js",
        include_str!("../../widgets/channels/dist/channel_views.js"),
    ),
    (
        "projects",
        "index.js",
        include_str!("../../widgets/projects/dist/index.js"),
    ),
    (
        "projects",
        "types.js",
        include_str!("../../widgets/projects/dist/types.js"),
    ),
    (
        "projects",
        "styles.js",
        include_str!("../../widgets/projects/dist/styles.js"),
    ),
    (
        "projects",
        "data.js",
        include_str!("../../widgets/projects/dist/data.js"),
    ),
    (
        "projects",
        "navigation.js",
        include_str!("../../widgets/projects/dist/navigation.js"),
    ),
    (
        "plugin_graph",
        "index.js",
        include_str!("../../widgets/plugin_graph/dist/index.js"),
    ),
    (
        "plugin_graph",
        "types.js",
        include_str!("../../widgets/plugin_graph/dist/types.js"),
    ),
    (
        "plugin_graph",
        "styles.js",
        include_str!("../../widgets/plugin_graph/dist/styles.js"),
    ),
    (
        "plugin_graph",
        "layout.js",
        include_str!("../../widgets/plugin_graph/dist/layout.js"),
    ),
    (
        "plugin_graph",
        "inspector.js",
        include_str!("../../widgets/plugin_graph/dist/inspector.js"),
    ),
    (
        "impromptu",
        "index.js",
        include_str!("../../widgets/impromptu/dist/index.js"),
    ),
    (
        "store",
        "index.js",
        include_str!("../../widgets/store/dist/index.js"),
    ),
    (
        "store",
        "types.js",
        include_str!("../../widgets/store/dist/types.js"),
    ),
    (
        "store",
        "store_widgets.js",
        include_str!("../../widgets/store/dist/store_widgets.js"),
    ),
    (
        "store",
        "tags_widget.js",
        include_str!("../../widgets/store/dist/tags_widget.js"),
    ),
    (
        "impromptu",
        "types.js",
        include_str!("../../widgets/impromptu/dist/types.js"),
    ),
    (
        "impromptu",
        "styles.js",
        include_str!("../../widgets/impromptu/dist/styles.js"),
    ),
    (
        "impromptu",
        "nodes_views.js",
        include_str!("../../widgets/impromptu/dist/nodes_views.js"),
    ),
    (
        "impromptu",
        "catalog_views.js",
        include_str!("../../widgets/impromptu/dist/catalog_views.js"),
    ),
    (
        "pet",
        "index.js",
        include_str!("../../widgets/pet/dist/index.js"),
    ),
    (
        "pet",
        "types.js",
        include_str!("../../widgets/pet/dist/types.js"),
    ),
    (
        "pet",
        "styles.js",
        include_str!("../../widgets/pet/dist/styles.js"),
    ),
    (
        "agents",
        "index.js",
        include_str!("../../widgets/agents/dist/index.js"),
    ),
    (
        "agents",
        "types.js",
        include_str!("../../widgets/agents/dist/types.js"),
    ),
    (
        "agents",
        "styles.js",
        include_str!("../../widgets/agents/dist/styles.js"),
    ),
    (
        "agents",
        "actions.js",
        include_str!("../../widgets/agents/dist/actions.js"),
    ),
    (
        "agents",
        "groups.js",
        include_str!("../../widgets/agents/dist/groups.js"),
    ),
    (
        "settings",
        "index.js",
        include_str!("../../widgets/settings/dist/index.js"),
    ),
    (
        "settings",
        "types.js",
        include_str!("../../widgets/settings/dist/types.js"),
    ),
    (
        "settings",
        "styles.js",
        include_str!("../../widgets/settings/dist/styles.js"),
    ),
    (
        "settings",
        "toml.js",
        include_str!("../../widgets/settings/dist/toml.js"),
    ),
    (
        "settings",
        "tree.js",
        include_str!("../../widgets/settings/dist/tree.js"),
    ),
    (
        "settings",
        "plugins_tab.js",
        include_str!("../../widgets/settings/dist/plugins_tab.js"),
    ),
    (
        "settings",
        "graph_tab.js",
        include_str!("../../widgets/settings/dist/graph_tab.js"),
    ),
    (
        "settings",
        "inspector_types.js",
        include_str!("../../widgets/settings/dist/inspector_types.js"),
    ),
    (
        "settings",
        "inspector_scratch.js",
        include_str!("../../widgets/settings/dist/inspector_scratch.js"),
    ),
    (
        "settings",
        "inspector_tab.js",
        include_str!("../../widgets/settings/dist/inspector_tab.js"),
    ),
    (
        "gallery",
        "styles.js",
        include_str!("../../widgets/gallery/dist/styles.js"),
    ),
    (
        "gallery",
        "sections_core.js",
        include_str!("../../widgets/gallery/dist/sections_core.js"),
    ),
    (
        "gallery",
        "sections_data.js",
        include_str!("../../widgets/gallery/dist/sections_data.js"),
    ),
    (
        "gallery",
        "index.js",
        include_str!("../../widgets/gallery/dist/index.js"),
    ),
];

fn read_fe_text(fe: Option<&Path>, candidates: &[&str], fb: &str) -> String {
    if let Some(dir) = fe {
        for rel in candidates {
            if let Ok(s) = std::fs::read_to_string(dir.join(rel)) {
                if !s.is_empty() {
                    return s;
                }
            }
        }
    }
    fb.to_string()
}

fn is_safe_module_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && !seg.contains("..")
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_safe_js_module_name(name: &str) -> bool {
    is_safe_module_segment(name) && name.strip_suffix(".js").is_some_and(|stem| !stem.is_empty())
}

fn read_safe_dist_js(canon_root: &Path, rel_dist: &Path, name: &str) -> Option<String> {
    let dist_dir = canon_root.join(rel_dist);
    let canon_dist = canonical_root_check(&dist_dir, canon_root).ok()?;
    if canon_dist != dist_dir || !canon_dist.is_dir() {
        return None;
    }
    let canon_file = canonical_root_check(&canon_dist.join(name), &canon_dist).ok()?;
    let file_name = canon_file.file_name().and_then(OsStr::to_str)?;
    if !is_safe_js_module_name(file_name) || !std::fs::metadata(&canon_file).ok()?.is_file() {
        return None;
    }
    std::fs::read_to_string(&canon_file).ok().filter(|s| !s.is_empty())
}

/// Resolve a compiled `dist/*.js` module added after compile time when `frontend_dir` is set.
///
/// Returns `None` with zero filesystem access when `fe` is `None`. When `fe` canonicalizes to
/// `.../ui/assets` (as returned by `discover_frontend_dir`), also checks its parent `ui/` root
/// (and sibling `plugins/feedback/assets/dist` for `feedback`) so hot-reloaded entrypoints do not
/// 404 on newly added sibling imports.
fn read_fe_module_fallback_js(
    fe: Option<&Path>,
    section: &str,
    subdir: Option<&str>,
    name: &str,
) -> Option<String> {
    let dir = fe?;
    if !is_safe_js_module_name(name)
        || subdir.is_some_and(|sub| !is_safe_module_segment(sub) || sub == "dist")
    {
        return None;
    }
    let canon_fe = std::fs::canonicalize(dir).ok()?;
    let sibling_ui = (canon_fe.file_name() == Some(OsStr::new("assets")))
        .then(|| canon_fe.parent())
        .flatten()
        .filter(|p| p.file_name() == Some(OsStr::new("ui")));
    let ui_roots = [Some(canon_fe.as_path()), sibling_ui];

    if section == "widgets" && subdir == Some("feedback") {
        let fb_rel = Path::new("plugins/feedback/assets/dist");
        if let Some(s) = read_safe_dist_js(&canon_fe, fb_rel, name).or_else(|| {
            ui_roots
                .into_iter()
                .flatten()
                .filter(|r| r.file_name() == Some(OsStr::new("ui")))
                .filter_map(Path::parent)
                .find_map(|repo_dir| read_safe_dist_js(repo_dir, fb_rel, name))
        }) {
            return Some(s);
        }
    }

    let rel_dist = match subdir {
        Some(sub) => PathBuf::from(section).join(sub).join("dist"),
        None => PathBuf::from(section).join("dist"),
    };
    for root in ui_roots.into_iter().flatten() {
        if let Some(s) = read_safe_dist_js(root, &rel_dist, name) {
            return Some(s);
        }
    }
    None
}

pub(crate) fn component_module_js(fe: Option<&Path>, name: &str) -> Option<String> {
    COMPONENT_MODULES
        .iter()
        .find(|&&(n, _)| n == name)
        .map(|&(n, fb)| {
            let raw = read_fe_text(
                fe,
                &[
                    &format!("components/{n}"),
                    &format!("components/dist/{n}"),
                    &format!("../components/{n}"),
                    &format!("../components/dist/{n}"),
                ],
                fb,
            );
            if n == "feedback_fab.js" {
                raw.replace(
                    "../../plugins/feedback/assets/feedback_fab.js",
                    "../widgets/feedback/feedback_fab.js",
                )
            } else {
                raw
            }
        })
        .or_else(|| read_fe_module_fallback_js(fe, "components", None, name))
}

pub(crate) fn sdk_module_js(fe: Option<&Path>, name: &str) -> Option<String> {
    SDK_MODULES
        .iter()
        .find(|&&(n, _)| n == name)
        .map(|&(n, fb)| {
            read_fe_text(
                fe,
                &[
                    &format!("sdk/{n}"),
                    &format!("sdk/dist/{n}"),
                    &format!("../sdk/{n}"),
                    &format!("../sdk/dist/{n}"),
                ],
                fb,
            )
        })
        .or_else(|| read_fe_module_fallback_js(fe, "sdk", None, name))
}

pub(crate) fn core_module_js(fe: Option<&Path>, name: &str) -> Option<String> {
    CORE_MODULES
        .iter()
        .find(|&&(n, _)| n == name)
        .map(|&(n, fb)| {
            read_fe_text(
                fe,
                &[
                    &format!("core/{n}"),
                    &format!("core/dist/{n}"),
                    &format!("../core/{n}"),
                    &format!("../core/dist/{n}"),
                ],
                fb,
            )
        })
        .or_else(|| read_fe_module_fallback_js(fe, "core", None, name))
}

pub(crate) fn core_submodule_js(fe: Option<&Path>, module: &str, name: &str) -> Option<String> {
    CORE_SUBMODULES
        .iter()
        .find(|&&(m, n, _)| m == module && n == name)
        .map(|&(m, n, fb)| {
            read_fe_text(
                fe,
                &[
                    &format!("core/{m}/{n}"),
                    &format!("core/{m}/dist/{n}"),
                    &format!("../core/{m}/{n}"),
                    &format!("../core/{m}/dist/{n}"),
                ],
                fb,
            )
        })
        .or_else(|| read_fe_module_fallback_js(fe, "core", Some(module), name))
}

pub(crate) fn widget_module_js(fe: Option<&Path>, widget: &str, name: &str) -> Option<String> {
    WIDGET_MODULES
        .iter()
        .find(|&&(w, n, _)| w == widget && n == name)
        .map(|&(w, n, fb)| {
            if w == "feedback" {
                read_fe_text(
                    fe,
                    &[
                        &format!("plugins/feedback/assets/{n}"),
                        &format!("plugins/feedback/assets/dist/{n}"),
                        &format!("../plugins/feedback/assets/{n}"),
                        &format!("../plugins/feedback/assets/dist/{n}"),
                        &format!("../../plugins/feedback/assets/{n}"),
                        &format!("../../plugins/feedback/assets/dist/{n}"),
                        &format!("widgets/{w}/{n}"),
                        &format!("widgets/{w}/dist/{n}"),
                        &format!("../widgets/{w}/{n}"),
                        &format!("../widgets/{w}/dist/{n}"),
                    ],
                    fb,
                )
            } else {
                read_fe_text(
                    fe,
                    &[
                        &format!("widgets/{w}/{n}"),
                        &format!("widgets/{w}/dist/{n}"),
                        &format!("../widgets/{w}/{n}"),
                        &format!("../widgets/{w}/dist/{n}"),
                    ],
                    fb,
                )
            }
        })
        .or_else(|| read_fe_module_fallback_js(fe, "widgets", Some(widget), name))
}

fn push_stripped_module(src: &str, strip_exports: bool, out: &mut String) {
    let mut in_import = false;
    let mut in_reexport = false;
    for line in src.lines() {
        let t = line.trim_start();
        if in_import {
            if t.ends_with(';') {
                in_import = false;
            }
            continue;
        }
        if t.starts_with("import ") || t.starts_with("import{") {
            if !t.ends_with(';') {
                in_import = true;
            }
            continue;
        }
        if strip_exports {
            if in_reexport {
                if t.contains('}') {
                    in_reexport = false;
                }
                continue;
            }
            if t.starts_with("export {") {
                in_reexport = !t.contains('}');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
}

fn push_esm_without_imports(out: &mut String, src: &str) {
    let mut in_import = false;
    for line in src.lines() {
        let t = line.trim();
        if in_import {
            if t.ends_with(';') {
                in_import = false;
            }
            continue;
        }
        if t.starts_with("import ") || t.starts_with("import{") {
            if !t.ends_with(';') {
                in_import = true;
            }
            continue;
        }
        if t.starts_with("export {}") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
}

/// Build the 5 self-contained ES2022 `@imp/*` SDK modules injected as `blob:` URLs
/// into `/widget_frame`'s opaque-origin `<script type="importmap">`.
pub(crate) fn widget_frame_sdk_bundle(
    fe: Option<&Path>,
    tokens_css: &str,
) -> std::collections::BTreeMap<&'static str, String> {
    let mut bundle = std::collections::BTreeMap::new();

    // 1. @imp/tokens.css (CSS is also pre-injected into <style id="imp-tokens-css">).
    let tokens_json = serde_json::to_string(tokens_css).unwrap_or_else(|_| "\"\"".to_string());
    bundle.insert(
        "@imp/tokens.css",
        format!(
            "export const css = {tokens_json};\nexport const ready = true;\nexport default css;\n//# sourceURL=@imp/tokens.css.js\n"
        ),
    );

    // 2. @imp/motion (motion.js + pull_to_refresh.js + construction.js; zero external imports).
    let mut motion_js = String::new();
    for &(name, fb) in COMPONENT_MODULES {
        if name == "motion.js" || name == "pull_to_refresh.js" || name == "construction.js" {
            let src = component_module_js(fe, name).unwrap_or_else(|| fb.to_string());
            push_esm_without_imports(&mut motion_js, &src);
        }
    }
    motion_js.push_str("//# sourceURL=@imp/motion.js\n");
    bundle.insert("@imp/motion", motion_js);

    // 3. @imp/components (all pure UI primitives, importing motion symbols from @imp/motion).
    let mut comp_js = String::from(
        "import { animateDismiss, animateEnter, animateHeight, animateScroll, attachSheetDrag, attachSlidingIndicator, cancelMotion, createPullToRefresh, ImpPullToRefresh, ensurePullToRefreshStyles, ensureConstructionStyles, reconcileConstructionTree, animateConstructionStage, shouldAnimateConstruction } from '@imp/motion';\n",
    );
    for &(name, fb) in COMPONENT_MODULES {
        if matches!(
            name,
            "motion.js"
                | "pull_to_refresh.js"
                | "construction.js"
                | "index.js"
                | "feedback_fab.js"
                | "feedback_panel.js"
                | "feedback_drawer.js"
        ) {
            continue;
        }
        let src = component_module_js(fe, name).unwrap_or_else(|| fb.to_string());
        push_esm_without_imports(&mut comp_js, &src);
    }
    comp_js.push_str("registerPureComponents();\n//# sourceURL=@imp/components.js\n");
    bundle.insert("@imp/components", comp_js);

    // 4. @imp/doors (core/dist/doors.js rewritten to import openConfirmGate from @imp/components).
    let doors_raw = core_module_js(fe, "doors.js").unwrap_or_default();
    let mut doors_js = doors_raw.replace("'../components/confirm_gate.js'", "'@imp/components'");
    doors_js.push_str("\n//# sourceURL=@imp/doors.js\n");
    bundle.insert("@imp/doors", doors_js);

    // 5. @imp/store (core/dist/store_client.js rewritten to import confirmOneWay from @imp/doors).
    let store_raw = core_module_js(fe, "store_client.js").unwrap_or_default();
    let mut store_js = store_raw.replace("'./doors.js'", "'@imp/doors'");
    store_js.push_str("\n//# sourceURL=@imp/store.js\n");
    bundle.insert("@imp/store", store_js);

    bundle
}

pub(crate) fn combined_components_js(fe: Option<&Path>) -> String {
    let mut out = String::new();
    for &(name, fb) in COMPONENT_MODULES {
        if name == "index.js" {
            if let Some(qp) = widget_module_js(fe, "usage", "quota_panel.js") {
                push_stripped_module(&qp, false, &mut out);
            }
        }
        let src = match name {
            "feedback_fab.js" => widget_module_js(fe, "feedback", "feedback_fab.js")
                .unwrap_or_else(|| fb.to_string()),
            _ => read_fe_text(
                fe,
                &[
                    &format!("components/{name}"),
                    &format!("components/dist/{name}"),
                    &format!("../components/{name}"),
                    &format!("../components/dist/{name}"),
                ],
                fb,
            ),
        };
        push_stripped_module(&src, name == "index.js", &mut out);
    }
    out
}

fn read_models_widget_js(fe: Option<&Path>) -> String {
    if let Some(dir) = fe {
        if let Ok(s) = std::fs::read_to_string(dir.join("widgets/models.js")) {
            if !s.is_empty() {
                return s;
            }
        }
        for base in ["dist", ".", "assets/dist", "assets"] {
            let base_dir = dir.join(base);
            let mut combined = String::new();
            let mut complete = true;
            for part in MODELS_BRIDGE_PARTS {
                match std::fs::read_to_string(base_dir.join(part)) {
                    Ok(s) if !s.is_empty() => {
                        combined.push_str(&s);
                        combined.push('\n');
                    }
                    _ => {
                        complete = false;
                        break;
                    }
                }
            }
            if complete {
                return combined;
            }
        }
    }
    MODELS_BRIDGE_JS.to_string()
}

const BUILTIN_WIDGET_MODULES: &[(&[&str], &str)] = &[
    (
        &[
            "widgets/store.js",
            "dist/store_widgets.js",
            "ui/assets/dist/store_widgets.js",
            "../ui/assets/dist/store_widgets.js",
            "../../ui/assets/dist/store_widgets.js",
        ],
        STORE_WIDGETS_JS,
    ),
    (
        &[
            "widgets/tags.js",
            "dist/tags_widget.js",
            "ui/assets/dist/tags_widget.js",
            "../ui/assets/dist/tags_widget.js",
            "../../ui/assets/dist/tags_widget.js",
        ],
        TAGS_WIDGET_JS,
    ),
    (
        &[
            "widgets/skills.js",
            "plugins/skills/assets/dist/widget.js",
            "../plugins/skills/assets/dist/widget.js",
            "../../plugins/skills/assets/dist/widget.js",
            "plugins/skills/assets/widget.js",
            "../plugins/skills/assets/widget.js",
            "../../plugins/skills/assets/widget.js",
        ],
        SKILLS_WIDGET_JS,
    ),
    (
        &[
            "widgets/tape.js",
            "plugins/tape/assets/dist/widget.js",
            "../plugins/tape/assets/dist/widget.js",
            "../../plugins/tape/assets/dist/widget.js",
            "plugins/tape/assets/widget.js",
            "../plugins/tape/assets/widget.js",
            "../../plugins/tape/assets/widget.js",
        ],
        TAPE_WIDGET_JS,
    ),
];

const VIEW_AND_CHROME_WIDGET_MODULES: &[(&[&str], &str)] = &[
    (
        &[
            "widgets/tokens_runtime.js",
            "tokens_runtime.js",
            "dist/tokens_runtime.js",
            "assets/dist/tokens_runtime.js",
            "assets/tokens_runtime.js",
        ],
        TOKENS_RUNTIME_JS,
    ),
    (
        &[
            "widgets/model_picker.js",
            "model_picker.js",
            "dist/model_picker.js",
            "assets/dist/model_picker.js",
            "assets/model_picker.js",
        ],
        MODEL_PICKER_JS,
    ),
    (
        &[
            "widgets/impromptu_views.js",
            "impromptu_views.js",
            "dist/impromptu_views.js",
            "assets/dist/impromptu_views.js",
            "assets/impromptu_views.js",
        ],
        IMPROMPTU_VIEWS_JS,
    ),
    (
        &[
            "widgets/agent_manager.js",
            "agent_manager.js",
            "dist/agent_manager.js",
            "assets/dist/agent_manager.js",
            "assets/agent_manager.js",
        ],
        AGENT_MANAGER_JS,
    ),
    (
        &[
            "widgets/project_views.js",
            "project_views.js",
            "dist/project_views.js",
            "assets/dist/project_views.js",
            "assets/project_views.js",
        ],
        PROJECT_VIEWS_JS,
    ),
    (
        &[
            "widgets/channel_views.js",
            "channel_views.js",
            "dist/channel_views.js",
            "assets/dist/channel_views.js",
            "assets/channel_views.js",
        ],
        CHANNEL_VIEWS_JS,
    ),
];

const TRAILING_WIDGET_MODULES: &[(&[&str], &str)] = &[
    (
        &["bar_widgets.js", "dist/bar_widgets.js", "assets/dist/bar_widgets.js", "assets/bar_widgets.js"],
        BAR_WIDGETS_JS,
    ),
    (
        &["plugin_graph.js", "dist/plugin_graph.js", "assets/dist/plugin_graph.js", "assets/plugin_graph.js"],
        PLUGIN_GRAPH_JS,
    ),
    (
        &["settings_widget.js", "dist/settings_widget.js", "assets/dist/settings_widget.js", "assets/settings_widget.js"],
        SETTINGS_WIDGET_JS,
    ),
    (
        &["feedback_widget.js", "dist/feedback_widget.js", "assets/dist/feedback_widget.js", "assets/feedback_widget.js"],
        FEEDBACK_WIDGET_JS,
    ),
    (
        &["pane_drag.js", "dist/pane_drag.js", "assets/dist/pane_drag.js", "assets/pane_drag.js"],
        PANE_DRAG_JS,
    ),
    (
        &["pane_ux.js", "dist/pane_ux.js", "assets/dist/pane_ux.js", "assets/pane_ux.js"],
        PANE_UX_JS,
    ),
    (
        &[
            "pet_widget.js",
            "dist/pet_widget.js",
            "assets/dist/pet_widget.js",
            "assets/pet_widget.js",
        ],
        PET_WIDGET_JS,
    ),
    (
        &[
            "gallery_widget.js",
            "dist/gallery_widget.js",
            "assets/dist/gallery_widget.js",
            "assets/gallery_widget.js",
        ],
        GALLERY_WIDGET_JS,
    ),
];

fn widget_owner_plugin(cands: &[&str]) -> Option<&'static str> {
    if cands.iter().any(|p| p.contains("tags_widget.js") || p.contains("store_widgets.js")) {
        Some("store")
    } else if cands.iter().any(|p| p.contains("plugins/skills/")) {
        Some("skills")
    } else if cands.iter().any(|p| p.contains("plugins/tape/")) {
        Some("tape")
    } else if cands.iter().any(|p| p.contains("feedback_widget.js")) {
        Some("feedback")
    } else {
        None
    }
}

pub(crate) fn combined_widgets_js(fe: Option<&Path>, extra: &[&'static str]) -> String {
    combined_widgets_js_filtered(fe, extra, &std::collections::BTreeSet::new())
}

pub(crate) fn combined_widgets_js_filtered(
    fe: Option<&Path>,
    extra: &[&'static str],
    disabled_plugins: &std::collections::BTreeSet<String>,
) -> String {
    let mut out = String::new();
    for &(cands, fb) in &[
        (
            &[
                "runtime_updates.js",
                "dist/runtime_updates.js",
                "assets/dist/runtime_updates.js",
                "assets/runtime_updates.js",
            ][..],
            RUNTIME_UPDATES_JS,
        ),
        (
            &[
                "runtime_sandbox.js",
                "dist/runtime_sandbox.js",
                "assets/dist/runtime_sandbox.js",
                "assets/runtime_sandbox.js",
            ][..],
            RUNTIME_SANDBOX_JS,
        ),
        (
            &["runtime.js", "dist/runtime.js", "assets/dist/runtime.js", "assets/runtime.js"][..],
            RUNTIME_JS,
        ),
    ] {
        out.push_str(&read_fe_text(fe, cands, fb));
        out.push('\n');
    }
    out.push_str(&read_command_palette_js(fe));
    out.push('\n');
    for &(cands, fb) in BUILTIN_WIDGET_MODULES {
        let owner = widget_owner_plugin(cands);
        if !owner.is_some_and(|plugin| disabled_plugins.contains(plugin)) {
            out.push_str(&read_fe_text(fe, cands, fb));
            out.push('\n');
        }
        if cands.iter().any(|p| p.contains("tags_widget.js"))
            && !disabled_plugins.contains("models")
        {
            out.push_str(&read_models_widget_js(fe));
            out.push('\n');
        }
    }
    for &(cands, fb) in VIEW_AND_CHROME_WIDGET_MODULES {
        out.push_str(&read_fe_text(fe, cands, fb));
        out.push('\n');
    }
    for chunk in extra {
        if chunk.is_empty() {
            continue;
        }
        out.push_str(chunk);
        out.push('\n');
    }
    for &(cands, fb) in TRAILING_WIDGET_MODULES {
        if widget_owner_plugin(cands).is_some_and(|plugin| disabled_plugins.contains(plugin)) {
            continue;
        }
        out.push_str(&read_fe_text(fe, cands, fb));
        out.push('\n');
    }
    out
}


const PWA_HEAD_TAGS: &str = r##"<meta id="theme-color-meta" name="theme-color" content="#f3f5f8" media="(prefers-color-scheme: light)">
<meta id="theme-color-meta-dark" name="theme-color" content="#0c1219" media="(prefers-color-scheme: dark)">
<meta name="application-name" content="Impromptu">
<meta name="mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-capable" content="yes">
<meta name="apple-mobile-web-app-status-bar-style" content="black-translucent">
<meta name="apple-mobile-web-app-title" content="Impromptu">
<link rel="icon" type="image/svg+xml" href="/icon.svg">
<link rel="icon" type="image/png" sizes="192x192" href="/icon-192.png">
<link rel="icon" type="image/png" sizes="512x512" href="/icon-512.png">
<link rel="shortcut icon" href="/favicon.ico">
<link rel="apple-touch-icon" sizes="180x180" href="/apple-touch-icon.png">
<link rel="manifest" href="/manifest.webmanifest" crossorigin="use-credentials">
<title>Impromptu</title>"##;

const IMPORTMAP_TAG: &str = r#"<script type="importmap">{"imports":{"@imp/components":"/sdk/components.js","@imp/motion":"/sdk/motion.js","@imp/store":"/sdk/store.js","@imp/doors":"/sdk/doors.js","@imp/tokens.css":"/sdk/tokens.css"}}</script>"#;

const THEME_BOOTSTRAP_SCRIPT: &str = r##"<script>(function(){try{var d=document.documentElement,t=localStorage.getItem('imp_theme'),dn=localStorage.getItem('imp_density');if(t==='light'||t==='dark'){d.setAttribute('data-theme',t);var h=t==='dark'?'#0c1219':'#f3f5f8',l=document.getElementById('theme-color-meta'),k=document.getElementById('theme-color-meta-dark');if(l){l.content=h;l.removeAttribute('media');}if(k){k.content=h;k.setAttribute('media',t==='dark'?'all':'not all');}}if(dn==='compact'||dn==='comfortable'){d.setAttribute('data-density',dn);}}catch(e){}})();</script>"##;

const TOKENS_CSS_LINK: &str = "<link id=\"imp-tokens-css\" rel=\"stylesheet\" href=\"/tokens.css\">\n</head>";

/// Critical frame-0 shell CSS, parallel modulepreloads, one-shot state prefetch,
/// and atomic single-frame reveal gate (placed before `/tokens.css` so inline
/// prefetch fires immediately without blocking on stylesheet or `/widgets.js`).
const APP_BOOT_HEAD: &str = r##"<style id="imp-boot-css">
@layer tokens {
  :root {
    color-scheme: light dark;
    --imp-boot-canvas: var(--imp-surface-canvas, light-dark(oklch(0.935 0.010 250), oklch(0.145 0.016 250)));
    --imp-boot-low: var(--imp-surface-low, light-dark(oklch(0.966 0.006 250), oklch(0.188 0.019 250)));
    --imp-boot-base: var(--imp-surface-base, light-dark(oklch(1 0 0), oklch(0.228 0.021 250)));
    --imp-boot-high: var(--imp-surface-high, light-dark(oklch(0.932 0.011 250), oklch(0.275 0.024 250)));
    --imp-boot-hairline: var(--imp-hairline, light-dark(color-mix(in oklab, oklch(0.23 0.025 250) 6%, transparent), color-mix(in oklab, oklch(0.93 0.012 250) 7%, transparent)));
    --imp-boot-hairline-strong: var(--imp-hairline-strong, light-dark(color-mix(in oklab, oklch(0.23 0.025 250) 11%, transparent), color-mix(in oklab, oklch(0.93 0.012 250) 14%, transparent)));
    --vv-float-bottom: max(12px, calc(8px + env(safe-area-inset-bottom, 0px)));
  }
  html[data-theme="light"] { color-scheme: light; }
  html[data-theme="dark"] { color-scheme: dark; }
}
@layer base {
  html, body { background: var(--imp-boot-canvas); margin: 0; }
}
@layer overrides {
  .app > header {
    height: 41px; min-height: 41px; max-height: 41px; flex: 0 0 41px;
    flex-wrap: nowrap; overflow: hidden; padding: 5px 10px; gap: 6px;
    background: var(--imp-boot-low); border-bottom: 1px solid var(--imp-boot-hairline);
  }
  .app > footer:is(:not([data-imp-conn]), [data-imp-conn="connecting"], [data-imp-conn="live"]):not([data-imp-has-error="1"]) {
    display: none;
  }
  @media (max-width: 768px) {
    .app > header { height: 48px; min-height: 48px; max-height: 48px; flex: 0 0 48px; padding: 0 6px; gap: 2px; }
    html[data-imp-boot="loading"] .app > main {
      padding-bottom: calc(var(--imp-mobile-omni-h, 52px) + var(--vv-float-bottom, 12px) + 4px);
    }
  }
}
:not(:defined) { visibility: hidden; }
html[data-imp-boot="loading"] *,
html[data-imp-boot="loading"] *::before,
html[data-imp-boot="loading"] *::after { transition-duration: 0s; }
html[data-imp-boot="loading"] .app { opacity: 0; }
html[data-imp-boot="loading"] .app > header > :is(.brand, #sessionSelect, #newSessionBtn, #windowTabs, #newWindowBtn, #cloneWindowBtn, #layoutSelect, .spacer),
html[data-imp-boot="loading"] .app > header #hdrRight > :is(#cmdForm, #hardRefreshBtn) { display: none; }
#impBootShell { display: none; }
html[data-imp-boot="loading"] #impBootShell {
  position: fixed; inset: 0; z-index: 200; pointer-events: none;
  display: flex; flex-direction: column; box-sizing: border-box;
  background: var(--imp-boot-canvas);
}
#impBootShell *, #impBootShell *::before, #impBootShell *::after { box-sizing: border-box; }
.imp-boot-hdr {
  height: 41px; flex: 0 0 41px; display: flex; align-items: center; gap: 8px;
  padding: 5px 10px; background: var(--imp-boot-low);
  border-bottom: 1px solid var(--imp-boot-hairline);
}
.imp-boot-spacer { flex: 1 1 auto; min-width: 0; }
.imp-boot-body {
  flex: 1 1 auto; min-height: 0; display: flex; gap: 2px;
  background: var(--imp-boot-canvas);
}
.imp-boot-rail {
  width: clamp(220px, 20%, 288px); flex: 0 0 clamp(220px, 20%, 288px);
  display: flex; flex-direction: column; gap: 12px;
  padding: 14px 12px; background: var(--imp-boot-low);
  border-right: 1px solid var(--imp-boot-hairline);
}
.imp-boot-pane {
  flex: 1 1 auto; min-width: 0; display: flex; flex-direction: column; gap: 16px;
  padding: 14px 18px; background: var(--imp-boot-base);
}
.imp-boot-pane-hdr {
  display: flex; align-items: center; justify-content: space-between;
  padding-bottom: 10px; border-bottom: 1px solid var(--imp-boot-hairline);
}
.imp-boot-group { display: flex; flex-direction: column; gap: 8px; max-width: 560px; }
.imp-boot-omni { display: none; }
@keyframes imp-boot-skel-in { from { opacity: 0; } to { opacity: 0.6; } }
@keyframes imp-boot-skel-pulse { 0%, 100% { opacity: 0.6; } 50% { opacity: 0.92; } }
.imp-boot-skel {
  border-radius: 6px; background: var(--imp-boot-high); opacity: 0;
  animation: imp-boot-skel-in 120ms ease-out 120ms forwards, imp-boot-skel-pulse 1.4s ease-in-out 240ms infinite;
}
.imp-boot-pill { border-radius: 999px; }
.imp-boot-ico { width: 24px; height: 24px; flex: 0 0 24px; }
.imp-boot-tab { height: 20px; flex: 0 0 auto; }
.imp-boot-line { height: 11px; }
.imp-boot-line-lg { height: 14px; }
@media (max-width: 960px) {
  .imp-boot-rail { width: 200px; flex-basis: 200px; }
}
@media (max-width: 768px) {
  .imp-boot-hdr { height: 48px; flex-basis: 48px; padding: 0 10px; gap: 8px; }
  .imp-boot-desk-only { display: none; }
  .imp-boot-rail { display: none; }
  .imp-boot-body { padding-bottom: calc(52px + max(12px, calc(8px + env(safe-area-inset-bottom, 0px))) + 4px); }
  .imp-boot-pane { padding: 14px; }
  .imp-boot-omni {
    display: flex; align-items: center; gap: 10px; padding: 0 14px;
    position: fixed; left: 10px; right: 10px; max-width: 560px; margin: 0 auto;
    bottom: max(12px, calc(8px + env(safe-area-inset-bottom, 0px)));
    height: 52px; border-radius: 16px;
    background: var(--imp-boot-base); border: 1px solid var(--imp-boot-hairline-strong);
  }
}
@media (prefers-reduced-motion: reduce) {
  .imp-boot-skel { animation: imp-boot-skel-in 1ms linear 120ms forwards; }
}
</style>
<link rel="modulepreload" href="/sdk/components.js">
<link rel="modulepreload" href="/sdk/motion.js">
<link rel="modulepreload" href="/sdk/doors.js">
<link rel="modulepreload" href="/core/workspace/index.js">
<link rel="modulepreload" href="/widgets/bar/index.js">
<link rel="modulepreload" href="/widgets/palette/index.js">
<link rel="modulepreload" href="/widgets/pet/index.js">
<script id="imp-boot-js">(function(){
  var d=document.documentElement;
  d.setAttribute('data-imp-boot','loading');
  var t0=typeof performance!=='undefined'&&performance.now?performance.now():Date.now();
  var now=function(){return typeof performance!=='undefined'&&performance.now?performance.now():Date.now();};
  var done=false,rafId=0,coreAt=0,tmuxSeen=false,hasWin=false,hasWinBar=false;
  var storeFailed=false,tmuxFailed=false,inflight=0,obs=null,timers=[];
  var prefetch=Object.create(null);
  var origFetch=typeof window.fetch==='function'?window.fetch:null;
  var normPath=function(input){
    var u=typeof input==='string'?input:(input&&typeof input.url==='string'?input.url:'');
    if(u.indexOf(location.origin)===0)u=u.slice(location.origin.length);
    return u;
  };
  var isTrackedExtra=function(p){
    return p==='/api/onboarding'||p.indexOf('/api/onboarding?')===0
      ||p==='/api/friction'||p.indexOf('/api/friction?')===0
      ||p==='/api/inbox'||p.indexOf('/api/inbox?')===0
      ||p==='/api/feed'||p.indexOf('/api/feed?')===0;
  };
  var addTimer=function(fn,ms){var id=setTimeout(fn,ms);timers.push(id);return id;};
  var clearPrefetch=function(){prefetch=Object.create(null);};
  var wrappedFetch=null;
  var onInteract=null;
  var reveal=function(){
    if(done)return;
    done=true;
    if(rafId){cancelAnimationFrame(rafId);rafId=0;}
    if(obs){obs.disconnect();obs=null;}
    if(onInteract){
      document.removeEventListener('pointerdown',onInteract,true);
      document.removeEventListener('click',onInteract,true);
      document.removeEventListener('keydown',onInteract,true);
      onInteract=null;
    }
    for(var i=0;i<timers.length;i++)clearTimeout(timers[i]);
    timers.length=0;
    clearPrefetch();
    if(origFetch&&wrappedFetch&&window.fetch===wrappedFetch)window.fetch=origFetch;
    void d.offsetHeight;
    var sh=document.getElementById('impBootShell');
    if(sh)sh.remove();
    d.setAttribute('data-imp-boot','ready');
  };
  onInteract=function(e){
    if(done)return;
    var inApp=Boolean(e&&e.target&&e.target.closest&&e.target.closest('.app'));
    if(!tmuxSeen&&!inApp)return;
    if(document.getElementById('imp-bar-widgets-css')
      &&document.querySelector('#hdrRight .w-header-actions')
      &&(!hasWinBar||document.querySelector('#impHeaderWinBar .w-window-bar'))){
      reveal();
    }
  };
  document.addEventListener('pointerdown',onInteract,true);
  document.addEventListener('click',onInteract,true);
  document.addEventListener('keydown',onInteract,true);
  var isReady=function(){
    var elapsed=now()-t0;
    if(tmuxFailed&&elapsed>=1500)return true;
    var tc=document.getElementById('imp-tokens-css');
    var tokensOk=!tc||Boolean(tc.sheet)||elapsed>=1500;
    var stage=document.getElementById('stage');
    var stageOk=!hasWin||(Boolean(document.getElementById('imp-pane-ux-css'))
      &&Boolean(stage&&stage.dataset&&stage.dataset.buildTopoSig)
      &&Boolean(stage.querySelector('.pane')));
    var barOk=Boolean(document.getElementById('imp-bar-widgets-css'))
      &&Boolean(document.querySelector('#hdrRight .w-header-actions'))
      &&(!hasWinBar||Boolean(document.querySelector('#impHeaderWinBar .w-window-bar')));
    var isMob=typeof window.matchMedia==='function'&&window.matchMedia('(max-width: 768px)').matches;
    var omniOk=!isMob||elapsed>=2000
      ||(Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni'))
        &&Boolean(d.style.getPropertyValue('--imp-mobile-omni-h')));
    var st=window.IMP&&typeof window.IMP.state==='function'?window.IMP.state():null;
    var storeOk=Boolean(st&&st.is_warm_snapshot===false)||storeFailed||elapsed>=2500;
    if(!(tokensOk&&tmuxSeen&&stageOk&&barOk&&omniOk&&storeOk))return false;
    if(!coreAt){
      coreAt=now();
      addTimer(schedule,260);
      addTimer(schedule,420);
      addTimer(schedule,620);
    }
    var age=now()-coreAt;
    var panesOk=true;
    if(hasWin&&age<600){
      var bodies=stage?stage.querySelectorAll('.pane .pane-body'):[];
      panesOk=bodies.length>0;
      for(var i=0;panesOk&&i<bodies.length;i++){
        var b=bodies[i];
        if(b.childElementCount===0&&!(b.textContent||'').trim())panesOk=false;
      }
    }
    var pet=document.querySelector('#hdrRight [data-widget-kind="pet-pill"]');
    var petOk=!pet||pet.childElementCount>0;
    var extrasOk=(inflight===0&&petOk)||age>=250;
    var undef=age<400?document.querySelector('.app :not(:defined)'):null;
    if(undef&&window.customElements&&typeof customElements.whenDefined==='function'){
      customElements.whenDefined(undef.localName).then(schedule,schedule);
    }
    return panesOk&&extrasOk&&!undef;
  };
  var schedule=function(){
    if(done||rafId)return;
    rafId=requestAnimationFrame(function(){
      rafId=0;
      if(!done&&isReady())reveal();
    });
  };
  if(origFetch){
    var urls=['/tmux/api/state','/api/state','/api/windows','/api/themes'];
    for(var i=0;i<urls.length;i++){
      (function(u){
        try{
          var p=origFetch.call(window,u,{credentials:'same-origin',cache:'no-store'});
          prefetch[u]=p;
          p.then(function(r){
            if(u==='/api/state'){
              if(!r||!r.ok)storeFailed=true;
              addTimer(schedule,0);
              addTimer(schedule,32);
            }else if(u==='/tmux/api/state'&&(!r||!r.ok)){
              tmuxFailed=true;
            }
            schedule();
          },function(){
            if(u==='/api/state')storeFailed=true;
            if(u==='/tmux/api/state')tmuxFailed=true;
            schedule();
          });
        }catch(e){}
      })(urls[i]);
    }
    wrappedFetch=function(input,init){
      var method=(init&&init.method)||(input&&typeof input==='object'&&input.method)||'GET';
      method=String(method).toUpperCase();
      if(method!=='GET'){
        clearPrefetch();
        return origFetch.apply(this,arguments);
      }
      var key=normPath(input);
      if(key&&Object.prototype.hasOwnProperty.call(prefetch,key)
        &&!(init&&init.body)&&!(init&&init.signal&&init.signal.aborted)){
        var hit=prefetch[key];
        delete prefetch[key];
        if(init&&init.signal){
          var sig=init.signal;
          return new Promise(function(res,rej){
            var onAbort=function(){rej(sig.reason||new DOMException('Aborted','AbortError'));};
            sig.addEventListener('abort',onAbort,{once:true});
            hit.then(function(r){sig.removeEventListener('abort',onAbort);res(r);},
                     function(e){sig.removeEventListener('abort',onAbort);rej(e);});
          });
        }
        return hit;
      }
      var out=origFetch.apply(this,arguments);
      if(!done&&isTrackedExtra(key)){
        inflight++;
        var fin=function(){
          addTimer(function(){inflight=Math.max(0,inflight-1);schedule();},0);
        };
        out.then(fin,fin);
      }
      return out;
    };
    window.fetch=wrappedFetch;
  }
  (window.TMUX_FLOATING=window.TMUX_FLOATING||[]).push(function(layer,ctx){
    if(layer){
      var wb=layer.querySelector('[data-widget-kind="window-bar"][data-dock="top"]');
      if(wb&&!wb.childElementCount)wb.removeAttribute('data-dock');
    }
    if(done)return;
    if(ctx&&ctx.state){
      tmuxSeen=true;
      hasWin=Boolean(ctx.win);
      var fl=Array.isArray(ctx.state.floating)?ctx.state.floating:[];
      hasWinBar=fl.some(function(f){return f&&f.kind==='window-bar';})
        ||Boolean(layer&&layer.querySelector('[data-widget-kind="window-bar"]'))
        ||Boolean(document.getElementById('impHeaderWinBar'));
      schedule();
    }
  });
  if(typeof MutationObserver==='function'){
    obs=new MutationObserver(schedule);
    obs.observe(d,{childList:true,subtree:true,attributes:true,attributeFilter:['data-build-topo-sig','data-mobile-omni','style','hidden']});
  }
  addTimer(schedule,1550);
  addTimer(schedule,2050);
  addTimer(schedule,2550);
  addTimer(reveal,4000);
})();</script>"##;

const BOOT_SHELL_BODY: &str = r##"<body>
<div id="impBootShell" aria-hidden="true">
  <div class="imp-boot-hdr">
    <span class="imp-boot-skel imp-boot-tab" style="width:78px"></span>
    <span class="imp-boot-skel imp-boot-tab imp-boot-desk-only" style="width:56px"></span>
    <span class="imp-boot-skel imp-boot-tab imp-boot-desk-only" style="width:64px"></span>
    <span class="imp-boot-skel imp-boot-tab imp-boot-desk-only" style="width:52px"></span>
    <span class="imp-boot-spacer"></span>
    <span class="imp-boot-skel imp-boot-pill" style="width:58px;height:24px"></span>
    <span class="imp-boot-skel imp-boot-ico"></span>
    <span class="imp-boot-skel imp-boot-ico"></span>
    <span class="imp-boot-skel imp-boot-ico"></span>
    <span class="imp-boot-skel imp-boot-ico imp-boot-desk-only"></span>
  </div>
  <div class="imp-boot-body">
    <div class="imp-boot-rail">
      <span class="imp-boot-skel imp-boot-line-lg" style="width:54%"></span>
      <span class="imp-boot-skel imp-boot-line" style="width:74%"></span>
      <span class="imp-boot-skel imp-boot-line" style="width:60%"></span>
      <span class="imp-boot-skel imp-boot-line" style="width:82%"></span>
      <span class="imp-boot-skel imp-boot-line" style="width:66%"></span>
      <span class="imp-boot-skel imp-boot-line" style="width:48%"></span>
    </div>
    <div class="imp-boot-pane">
      <div class="imp-boot-pane-hdr">
        <span class="imp-boot-skel imp-boot-line-lg" style="width:128px"></span>
        <span class="imp-boot-skel imp-boot-line" style="width:68px"></span>
      </div>
      <div class="imp-boot-group">
        <span class="imp-boot-skel imp-boot-line" style="width:28%"></span>
        <span class="imp-boot-skel imp-boot-line" style="width:86%"></span>
        <span class="imp-boot-skel imp-boot-line" style="width:62%"></span>
      </div>
      <div class="imp-boot-group">
        <span class="imp-boot-skel imp-boot-line" style="width:22%"></span>
        <span class="imp-boot-skel imp-boot-line" style="width:74%"></span>
        <span class="imp-boot-skel imp-boot-line" style="width:50%"></span>
      </div>
      <div class="imp-boot-group">
        <span class="imp-boot-skel imp-boot-line" style="width:32%"></span>
        <span class="imp-boot-skel imp-boot-line" style="width:68%"></span>
      </div>
    </div>
  </div>
  <div class="imp-boot-omni">
    <span class="imp-boot-skel imp-boot-line" style="width:46%"></span>
    <span class="imp-boot-spacer"></span>
    <span class="imp-boot-skel imp-boot-pill" style="width:28px;height:28px"></span>
  </div>
</div>"##;

const PWA_SW_SCRIPT: &str = r#"<script>if("serviceWorker"in navigator&&window.isSecureContext){navigator.serviceWorker.register("/sw.js",{scope:"/",updateViaCache:"none"}).catch(()=>{});}</script>
</body>"#;

fn wrap_impromptu_index_html(raw: &str) -> String {
    let head_tail =
        format!("{THEME_BOOTSTRAP_SCRIPT}\n{IMPORTMAP_TAG}\n{APP_BOOT_HEAD}\n{TOKENS_CSS_LINK}");
    raw.replacen("<title>ui/tmux</title>", PWA_HEAD_TAGS, 1)
        .replacen(
            "<style>",
            "<style>\n@layer kernel, tokens, base, components, widgets, overrides;\n@layer kernel {",
            1,
        )
        .replacen("</style>", "\n}\n</style>", 1)
        .replacen("</head>", &head_tail, 1)
        .replacen("<body>", BOOT_SHELL_BODY, 1)
        .replacen(
            "} else { stage.innerHTML = \"\"; stage.textContent = \"No active window. Use + Window or + Session.\"; }",
            "} else if (uiState) { stage.innerHTML = \"\"; stage.textContent = \"No active window. Use + Window or + Session.\"; }",
            1,
        )
        .replacen(
            "<script src=\"/widgets.js\"></script>",
            "<script type=\"module\" src=\"/components.js\"></script>\n<script src=\"/widgets.js\"></script>",
            1,
        )
        .replacen("</body>", PWA_SW_SCRIPT, 1)
}

pub(crate) fn impromptu_index_html() -> &'static str {
    static HTML: OnceLock<String> = OnceLock::new();
    HTML.get_or_init(|| wrap_impromptu_index_html(INDEX_HTML))
}

pub(crate) fn components_gallery_html() -> &'static str {
    static GALLERY_HTML: OnceLock<String> = OnceLock::new();
    GALLERY_HTML.get_or_init(|| {
        format!(
            r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta id="theme-color-meta" name="theme-color" content="#f3f5f8" media="(prefers-color-scheme: light)">
<meta id="theme-color-meta-dark" name="theme-color" content="#0c1219" media="(prefers-color-scheme: dark)">
<link rel="icon" type="image/svg+xml" href="/icon.svg">
<title>@imp/components Gallery — Impromptu</title>
<style>
@layer kernel, tokens, base, components, widgets, overrides;
@layer kernel {{
  html, body, #imp-components-gallery {{ margin: 0; padding: 0; height: 100%; }}
}}
</style>
{IMPORTMAP_TAG}
{THEME_BOOTSTRAP_SCRIPT}
{TOKENS_CSS_LINK}
<body>
<main id="imp-components-gallery" data-imp-gallery-root="1"></main>
<script type="module">
import {{ mountComponentGallery }} from '/widgets/gallery/index.js';
const root = document.getElementById('imp-components-gallery');
if (root) mountComponentGallery(root);
</script>
</body>
</html>
"##
        )
    })
}

pub(crate) fn read_index_html_bytes(fe: Option<&Path>) -> std::borrow::Cow<'static, [u8]> {
    if let Some(dir) = fe {
        if let Ok(bytes) = std::fs::read(dir.join("index.html")) {
            if !bytes.is_empty() {
                return std::borrow::Cow::Owned(bytes);
            }
        }
        for rel in ["../tmux/assets/index.html", "tmux/assets/index.html"] {
            if let Ok(raw) = std::fs::read_to_string(dir.join(rel)) {
                if !raw.is_empty() {
                    return std::borrow::Cow::Owned(wrap_impromptu_index_html(&raw).into_bytes());
                }
            }
        }
    }
    std::borrow::Cow::Borrowed(impromptu_index_html().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn disk_fallback_serves_new_dist_js_modules_in_direct_and_ui_assets_layouts() {
        // 1. Direct frontend_dir layout (e.g. frontend_dir = <tmp>/fe).
        let tmp = tempfile::tempdir().unwrap();
        let fe = tmp.path().join("fe");
        write_file(&fe.join("widgets/palette/dist/new_mod.js"), "export const w = 1;\n");
        write_file(&fe.join("widgets/brand_new/dist/index.js"), "export const bn = 2;\n");
        write_file(&fe.join("core/dist/new_core.js"), "export const c = 3;\n");
        write_file(&fe.join("core/workspace/dist/new_sub.js"), "export const cs = 4;\n");
        write_file(&fe.join("sdk/dist/new_sdk.js"), "export const s = 5;\n");
        write_file(&fe.join("components/dist/new_comp.js"), "export const cmp = 6;\n");
        write_file(&fe.join("plugins/feedback/assets/dist/new_fb.js"), "export const fb = 7;\n");
        // Decoy outside direct frontend_dir must never be read.
        write_file(&tmp.path().join("widgets/palette/dist/decoy.js"), "export const bad = 1;\n");
        write_file(
            &tmp.path().join("plugins/feedback/assets/dist/decoy_fb.js"),
            "export const bad = 2;\n",
        );

        assert_eq!(
            widget_module_js(Some(&fe), "palette", "new_mod.js").as_deref(),
            Some("export const w = 1;\n")
        );
        assert_eq!(
            widget_module_js(Some(&fe), "brand_new", "index.js").as_deref(),
            Some("export const bn = 2;\n")
        );
        assert_eq!(
            core_module_js(Some(&fe), "new_core.js").as_deref(),
            Some("export const c = 3;\n")
        );
        assert_eq!(
            core_submodule_js(Some(&fe), "workspace", "new_sub.js").as_deref(),
            Some("export const cs = 4;\n")
        );
        assert_eq!(
            sdk_module_js(Some(&fe), "new_sdk.js").as_deref(),
            Some("export const s = 5;\n")
        );
        assert_eq!(
            component_module_js(Some(&fe), "new_comp.js").as_deref(),
            Some("export const cmp = 6;\n")
        );
        assert_eq!(
            widget_module_js(Some(&fe), "feedback", "new_fb.js").as_deref(),
            Some("export const fb = 7;\n")
        );
        assert_eq!(widget_module_js(Some(&fe), "palette", "decoy.js"), None);
        assert_eq!(widget_module_js(Some(&fe), "feedback", "decoy_fb.js"), None);

        // Standalone <tmp>/assets (parent not named "ui") must not step up to <tmp>/widgets.
        let bare_assets = tmp.path().join("assets");
        std::fs::create_dir_all(&bare_assets).unwrap();
        assert_eq!(widget_module_js(Some(&bare_assets), "palette", "decoy.js"), None);

        // 2. Auto-discovered <repo>/ui/assets layout (returned by discover_frontend_dir).
        let repo = tmp.path().join("repo");
        let ui_assets = repo.join("ui/assets");
        std::fs::create_dir_all(&ui_assets).unwrap();
        write_file(&repo.join("ui/widgets/palette/dist/sibling.js"), "export const sib = 1;\n");
        write_file(&repo.join("ui/core/dist/core_sib.js"), "export const csib = 2;\n");
        write_file(&repo.join("ui/core/sse_mux/dist/sub_sib.js"), "export const ssib = 3;\n");
        write_file(&repo.join("ui/sdk/dist/sdk_sib.js"), "export const dsib = 4;\n");
        write_file(&repo.join("ui/components/dist/comp_sib.js"), "export const psib = 5;\n");
        write_file(
            &repo.join("plugins/feedback/assets/dist/fb_sib.js"),
            "export const fsib = 6;\n",
        );

        assert_eq!(
            widget_module_js(Some(&ui_assets), "palette", "sibling.js").as_deref(),
            Some("export const sib = 1;\n")
        );
        assert_eq!(
            core_module_js(Some(&ui_assets), "core_sib.js").as_deref(),
            Some("export const csib = 2;\n")
        );
        assert_eq!(
            core_submodule_js(Some(&ui_assets), "sse_mux", "sub_sib.js").as_deref(),
            Some("export const ssib = 3;\n")
        );
        assert_eq!(
            sdk_module_js(Some(&ui_assets), "sdk_sib.js").as_deref(),
            Some("export const dsib = 4;\n")
        );
        assert_eq!(
            component_module_js(Some(&ui_assets), "comp_sib.js").as_deref(),
            Some("export const psib = 5;\n")
        );
        assert_eq!(
            widget_module_js(Some(&ui_assets), "feedback", "fb_sib.js").as_deref(),
            Some("export const fsib = 6;\n")
        );
    }

    #[test]
    fn disk_fallback_rejects_traversal_non_js_dotfiles_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let fe = tmp.path().join("fe");
        let dist = fe.join("widgets/palette/dist");
        write_file(&dist.join("ok.js"), "export const ok = true;\n");
        write_file(&dist.join("empty.js"), "");
        write_file(&dist.join("mod.ts"), "export const t: number = 1;\n");
        write_file(&dist.join("mod.rs"), "fn main() {}\n");
        write_file(&dist.join("cfg.toml"), "k = 'v'\n");
        write_file(&dist.join("mod.js.map"), "{}\n");
        write_file(&dist.join("mod.mjs"), "export {};\n");
        write_file(&dist.join("UPPER.JS"), "export {};\n");
        write_file(&dist.join(".env"), "SECRET=1\n");
        write_file(&dist.join(".hidden.js"), "export const h = 1;\n");
        write_file(&dist.join(".js"), "export const d = 1;\n");
        write_file(&dist.join("a..b.js"), "export const dd = 1;\n");
        std::fs::create_dir_all(dist.join("dir.js")).unwrap();
        // Stray .js outside dist/ (in widget root and fe root) must not be served by fallback.
        write_file(&fe.join("widgets/palette/root_only.js"), "export const r = 1;\n");
        write_file(&fe.join("secret.js"), "export const secret = 1;\n");
        write_file(&fe.join("core/dist/dist/nested.js"), "export const n = 1;\n");
        write_file(&outside.path().join("escape.js"), "export const esc = 1;\n");
        write_file(&outside.path().join("ext_dist/ext.js"), "export const ext = 1;\n");

        for bad_name in [
            "",
            ".",
            "..",
            ".js",
            "..js",
            ".env",
            ".hidden.js",
            "a..b.js",
            "empty.js",
            "dir.js",
            "root_only.js",
            "mod.ts",
            "mod.rs",
            "cfg.toml",
            "mod.js.map",
            "mod.mjs",
            "UPPER.JS",
            "../root_only.js",
            "../../../secret.js",
            "/ok.js",
            "sub/ok.js",
            "..\\root_only.js",
            "sub\\ok.js",
            "ok.js\0",
            "mod.ts\0.js",
            "..%2froot_only.js",
            "ok%2ejs",
        ] {
            assert_eq!(
                widget_module_js(Some(&fe), "palette", bad_name),
                None,
                "expected widget_module_js to reject name {bad_name:?}"
            );
            assert_eq!(core_module_js(Some(&fe), bad_name), None);
            assert_eq!(sdk_module_js(Some(&fe), bad_name), None);
            assert_eq!(component_module_js(Some(&fe), bad_name), None);
        }

        // Positive control confirming the test dist/ directory is otherwise served.
        assert_eq!(
            widget_module_js(Some(&fe), "palette", "ok.js").as_deref(),
            Some("export const ok = true;\n")
        );

        for bad_dir in [
            "",
            ".",
            "..",
            ".git",
            "dist",
            "../palette",
            "palette/sub",
            "palette\\sub",
            "palette\0",
            "a..b",
            "..%2fpalette",
        ] {
            assert_eq!(
                widget_module_js(Some(&fe), bad_dir, "ok.js"),
                None,
                "expected widget_module_js to reject dir {bad_dir:?}"
            );
            assert_eq!(core_submodule_js(Some(&fe), bad_dir, "nested.js"), None);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // File symlink escaping frontend_dir.
            symlink(outside.path().join("escape.js"), dist.join("sym_out.js")).unwrap();
            // File symlink escaping dist/ into frontend_dir root.
            symlink(fe.join("secret.js"), dist.join("sym_fe_root.js")).unwrap();
            // File symlink inside dist/ pointing to a non-.js / dotfile target.
            symlink(dist.join(".env"), dist.join("sym_env.js")).unwrap();
            symlink(dist.join("mod.ts"), dist.join("sym_ts.js")).unwrap();
            // Directory symlink for dist/ escaping frontend_dir.
            std::fs::create_dir_all(fe.join("widgets/linked")).unwrap();
            symlink(outside.path().join("ext_dist"), fe.join("widgets/linked/dist")).unwrap();
            // Symlinked widgets/ directory escaping ui/ in ui/assets layout.
            let repo = tmp.path().join("sym_repo");
            let ui_assets = repo.join("ui/assets");
            std::fs::create_dir_all(&ui_assets).unwrap();
            write_file(&outside.path().join("ext_widgets/palette/dist/x.js"), "export {};\n");
            symlink(outside.path().join("ext_widgets"), repo.join("ui/widgets")).unwrap();

            assert_eq!(widget_module_js(Some(&fe), "palette", "sym_out.js"), None);
            assert_eq!(widget_module_js(Some(&fe), "palette", "sym_fe_root.js"), None);
            assert_eq!(widget_module_js(Some(&fe), "palette", "sym_env.js"), None);
            assert_eq!(widget_module_js(Some(&fe), "palette", "sym_ts.js"), None);
            assert_eq!(widget_module_js(Some(&fe), "linked", "ext.js"), None);
            assert_eq!(widget_module_js(Some(&ui_assets), "palette", "x.js"), None);
        }
    }

    #[test]
    fn embedded_mode_without_frontend_dir_uses_compile_time_tables_only() {
        assert!(widget_module_js(None, "palette", "index.js").is_some());
        assert!(core_module_js(None, "doors.js").is_some());
        assert!(core_submodule_js(None, "workspace", "index.js").is_some());
        assert!(sdk_module_js(None, "components.js").is_some());
        assert!(component_module_js(None, "button.js").is_some());

        assert_eq!(widget_module_js(None, "palette", "new_mod.js"), None);
        assert_eq!(core_module_js(None, "new_core.js"), None);
        assert_eq!(core_submodule_js(None, "workspace", "new_sub.js"), None);
        assert_eq!(sdk_module_js(None, "new_sdk.js"), None);
        assert_eq!(component_module_js(None, "new_comp.js"), None);
    }

    fn strip_css_comments(css: &str) -> String {
        let mut out = String::with_capacity(css.len());
        let mut rest = css;
        while let Some(start) = rest.find("/*") {
            out.push_str(&rest[..start]);
            match rest[start + 2..].find("*/") {
                Some(end) => rest = &rest[start + 4 + end..],
                None => return out,
            }
        }
        out.push_str(rest);
        out
    }

    fn find_has_universal_subject_selectors(css: &str) -> Vec<String> {
        let stripped = strip_css_comments(css);
        let mut bad = Vec::new();
        for chunk in stripped.split('{') {
            let selector_list = chunk.rsplit(['}', ';']).next().unwrap_or("").trim();
            if !selector_list.contains(":has(") {
                continue;
            }
            // Split top-level comma-separated selectors (ignoring commas inside parens).
            let mut depth = 0usize;
            let mut start = 0usize;
            let bytes = selector_list.as_bytes();
            for i in 0..=bytes.len() {
                let at_end = i == bytes.len();
                let ch = if at_end { b',' } else { bytes[i] };
                if ch == b'(' {
                    depth += 1;
                } else if ch == b')' {
                    depth = depth.saturating_sub(1);
                } else if ch == b',' && depth == 0 {
                    let sel = selector_list[start..i].trim();
                    if sel.contains(":has(") && sel.ends_with('*') {
                        bad.push(sel.to_string());
                    }
                    start = i + 1;
                }
            }
        }
        bad
    }

    #[test]
    fn tokens_and_impromptu_css_avoid_has_universal_subject_selectors() {
        // Blink treats `:has(...) > *` universal-subject selectors as whole-document
        // style invalidations on arbitrary text/child mutations (e.g. window switch).
        let tokens_css = include_str!("../../assets/tokens.css");
        let bad_tokens = find_has_universal_subject_selectors(tokens_css);
        assert!(
            bad_tokens.is_empty(),
            "tokens.css contains :has() selector(s) with universal `*` subject: {bad_tokens:?}"
        );
        assert!(
            tokens_css.contains("--imp-floating-child-pe"),
            "floating widget pointer-events override should propagate via custom property"
        );

        let imp_styles = widget_module_js(None, "impromptu", "styles.js")
            .expect("embedded impromptu/styles.js");
        let bad_imp = find_has_universal_subject_selectors(&imp_styles);
        assert!(
            bad_imp.is_empty(),
            "impromptu/styles.js contains :has() selector(s) with universal `*` subject: {bad_imp:?}"
        );
        // Sanity-check the detector itself catches the regressed pattern.
        assert_eq!(
            find_has_universal_subject_selectors(
                ".tmux-floating-widget:has(imp-popup.is-open) > * { pointer-events: auto; }"
            )
            .len(),
            1
        );
    }
}


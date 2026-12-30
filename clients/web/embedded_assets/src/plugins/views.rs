//! Embedded UI fallback pack for `packages/views` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/views/plugin.toml"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/views/ui/dist/index.js"),
    ),
    (
        "ui/dist/views_api.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_api.js"),
    ),
    (
        "ui/dist/views_catalog.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_catalog.js"),
    ),
    (
        "ui/dist/views_dashboard.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_dashboard.js"),
    ),
    (
        "ui/dist/views_dialogs.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_dialogs.js"),
    ),
    (
        "ui/dist/views_dom.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_dom.js"),
    ),
    (
        "ui/dist/views_host.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_host.js"),
    ),
    (
        "ui/dist/views_inspector.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_inspector.js"),
    ),
    (
        "ui/dist/views_model.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_model.js"),
    ),
    (
        "ui/dist/views_types.js",
        include_bytes!("../../../../../packages/views/ui/dist/views_types.js"),
    ),
    (
        "ui/summary.view.json",
        include_bytes!("../../../../../packages/views/ui/summary.view.json"),
    ),
    (
        "ui/views.css",
        include_bytes!("../../../../../packages/views/ui/views.css"),
    ),
];

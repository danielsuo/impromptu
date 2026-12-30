//! Embedded UI fallback pack for `packages/diff` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/diff/plugin.toml"),
    ),
    (
        "ui/diff.css",
        include_bytes!("../../../../../packages/diff/ui/diff.css"),
    ),
    (
        "ui/dist/diff_api.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_api.js"),
    ),
    (
        "ui/dist/diff_app.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_app.js"),
    ),
    (
        "ui/dist/diff_direct_store.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_direct_store.js"),
    ),
    (
        "ui/dist/diff_dom.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_dom.js"),
    ),
    (
        "ui/dist/diff_media_render.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_media_render.js"),
    ),
    (
        "ui/dist/diff_model.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_model.js"),
    ),
    (
        "ui/dist/diff_panes_render.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_panes_render.js"),
    ),
    (
        "ui/dist/diff_render.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_render.js"),
    ),
    (
        "ui/dist/diff_review_render.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_review_render.js"),
    ),
    (
        "ui/dist/diff_types.js",
        include_bytes!("../../../../../packages/diff/ui/dist/diff_types.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/diff/ui/dist/index.js"),
    ),
];

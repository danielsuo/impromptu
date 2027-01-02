//! Embedded UI fallback pack for `packages/flywheel` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/flywheel/plugin.toml"),
    ),
    (
        "ui/dist/flywheel_glance_render.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/flywheel_glance_render.js"),
    ),
    (
        "ui/dist/flywheel_health_render.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/flywheel_health_render.js"),
    ),
    (
        "ui/dist/flywheel_multi_space.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/flywheel_multi_space.js"),
    ),
    (
        "ui/dist/flywheel_offline.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/flywheel_offline.js"),
    ),
    (
        "ui/dist/flywheel_render.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/flywheel_render.js"),
    ),
    (
        "ui/dist/flywheel_writes.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/flywheel_writes.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/flywheel/ui/dist/index.js"),
    ),
    (
        "ui/flywheel.css",
        include_bytes!("../../../../../packages/flywheel/ui/flywheel.css"),
    ),
    (
        "ui/glance.view.json",
        include_bytes!("../../../../../packages/flywheel/ui/glance.view.json"),
    ),
    (
        "ui/views/flywheel.view.json",
        include_bytes!("../../../../../packages/flywheel/ui/views/flywheel.view.json"),
    ),
];

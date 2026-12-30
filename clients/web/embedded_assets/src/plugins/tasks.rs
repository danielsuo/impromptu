//! Embedded UI fallback pack for `packages/tasks` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/tasks/plugin.toml"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/index.js"),
    ),
    (
        "ui/dist/tasks_board.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_board.js"),
    ),
    (
        "ui/dist/tasks_detail.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_detail.js"),
    ),
    (
        "ui/dist/tasks_explore.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_explore.js"),
    ),
    (
        "ui/dist/tasks_model.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_model.js"),
    ),
    (
        "ui/dist/tasks_multi_space.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_multi_space.js"),
    ),
    (
        "ui/dist/tasks_offline.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_offline.js"),
    ),
    (
        "ui/dist/tasks_pipeline.js",
        include_bytes!("../../../../../packages/tasks/ui/dist/tasks_pipeline.js"),
    ),
    (
        "ui/tasks.css",
        include_bytes!("../../../../../packages/tasks/ui/tasks.css"),
    ),
];

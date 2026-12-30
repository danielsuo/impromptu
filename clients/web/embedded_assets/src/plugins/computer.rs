//! Embedded UI fallback pack for `packages/computer` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/computer/plugin.toml"),
    ),
    (
        "ui/dist/watch.js",
        include_bytes!("../../../../../packages/computer/ui/dist/watch.js"),
    ),
    (
        "ui/dist/watch_app.js",
        include_bytes!("../../../../../packages/computer/ui/dist/watch_app.js"),
    ),
    (
        "ui/watch.css",
        include_bytes!("../../../../../packages/computer/ui/watch.css"),
    ),
];

//! Embedded UI fallback pack for `packages/cron` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/cron/plugin.toml"),
    ),
    (
        "ui/automations.css",
        include_bytes!("../../../../../packages/cron/ui/automations.css"),
    ),
    (
        "ui/dist/automations_api.js",
        include_bytes!("../../../../../packages/cron/ui/dist/automations_api.js"),
    ),
    (
        "ui/dist/automations_app.js",
        include_bytes!("../../../../../packages/cron/ui/dist/automations_app.js"),
    ),
    (
        "ui/dist/automations_drawer.js",
        include_bytes!("../../../../../packages/cron/ui/dist/automations_drawer.js"),
    ),
    (
        "ui/dist/automations_model.js",
        include_bytes!("../../../../../packages/cron/ui/dist/automations_model.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/cron/ui/dist/index.js"),
    ),
];

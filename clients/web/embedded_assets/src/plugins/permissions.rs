//! Embedded UI fallback pack for `packages/permissions` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/permissions/plugin.toml"),
    ),
    (
        "ui/dist/decision_card.js",
        include_bytes!("../../../../../packages/permissions/ui/dist/decision_card.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/permissions/ui/dist/index.js"),
    ),
    (
        "ui/dist/policy.js",
        include_bytes!("../../../../../packages/permissions/ui/dist/policy.js"),
    ),
    (
        "ui/dist/settings_panel.js",
        include_bytes!("../../../../../packages/permissions/ui/dist/settings_panel.js"),
    ),
    (
        "ui/permissions.css",
        include_bytes!("../../../../../packages/permissions/ui/permissions.css"),
    ),
];

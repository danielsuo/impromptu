//! Embedded UI fallback pack for `packages/cos` (`[slots.ui]`, sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/cos/ui/plugin.toml"),
    ),
    (
        "ui/cos.css",
        include_bytes!("../../../../../packages/cos/ui/cos.css"),
    ),
    (
        "ui/cos.view.json",
        include_bytes!("../../../../../packages/cos/ui/cos.view.json"),
    ),
    (
        "ui/dist/cos_api.js",
        include_bytes!("../../../../../packages/cos/ui/dist/cos_api.js"),
    ),
    (
        "ui/dist/cos_cockpit.js",
        include_bytes!("../../../../../packages/cos/ui/dist/cos_cockpit.js"),
    ),
    (
        "ui/dist/cos_model.js",
        include_bytes!("../../../../../packages/cos/ui/dist/cos_model.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/cos/ui/dist/index.js"),
    ),
];

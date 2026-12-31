//! Embedded UI fallback pack for `agent` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../agent/plugin.toml"),
    ),
    (
        "ui/agents.css",
        include_bytes!("../../../../../agent/ui/agents.css"),
    ),
    (
        "ui/dist/agents_model.js",
        include_bytes!("../../../../../agent/ui/dist/agents_model.js"),
    ),
    (
        "ui/dist/agents_panel.js",
        include_bytes!("../../../../../agent/ui/dist/agents_panel.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../agent/ui/dist/index.js"),
    ),
];

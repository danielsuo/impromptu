//! Embedded UI fallback pack for `packages/agents` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/agents/plugin.toml"),
    ),
    (
        "ui/agents.css",
        include_bytes!("../../../../../packages/agents/ui/agents.css"),
    ),
    (
        "ui/dist/agents_model.js",
        include_bytes!("../../../../../packages/agents/ui/dist/agents_model.js"),
    ),
    (
        "ui/dist/agents_panel.js",
        include_bytes!("../../../../../packages/agents/ui/dist/agents_panel.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/agents/ui/dist/index.js"),
    ),
];

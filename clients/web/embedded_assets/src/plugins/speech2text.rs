//! Embedded UI fallback pack for `packages/speech2text` (sorted by relative path).

use crate::EmbeddedPluginAssetSlice;

pub const ASSETS: EmbeddedPluginAssetSlice = &[
    (
        "plugin.toml",
        include_bytes!("../../../../../packages/speech2text/plugin.toml"),
    ),
    (
        "ui/dist/dictation.js",
        include_bytes!("../../../../../packages/speech2text/ui/dist/dictation.js"),
    ),
    (
        "ui/dist/index.js",
        include_bytes!("../../../../../packages/speech2text/ui/dist/index.js"),
    ),
    (
        "ui/dist/service.js",
        include_bytes!("../../../../../packages/speech2text/ui/dist/service.js"),
    ),
    (
        "ui/speech2text.css",
        include_bytes!("../../../../../packages/speech2text/ui/speech2text.css"),
    ),
];

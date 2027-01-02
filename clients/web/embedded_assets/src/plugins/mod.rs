//! Per-plugin embedded UI asset packs (one file per plugin, sorted by `plugin` name).

mod agents;
mod automations;
mod computer;
mod cos;
mod diff;
mod flywheel;
mod models;
mod permissions;
mod speech2text;
mod swarm;
mod tasks;
mod views;
mod workbench;

use crate::EmbeddedPluginUiPack;

pub const PLUGIN_UI_PACKS: &[EmbeddedPluginUiPack] = &[
    EmbeddedPluginUiPack {
        plugin: "agents",
        assets: agents::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "automations",
        assets: automations::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "computer",
        assets: computer::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "cos",
        assets: cos::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "diff",
        assets: diff::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "flywheel",
        assets: flywheel::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "models",
        assets: models::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "permissions",
        assets: permissions::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "speech2text",
        assets: speech2text::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "swarm",
        assets: swarm::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "tasks",
        assets: tasks::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "views",
        assets: views::ASSETS,
    },
    EmbeddedPluginUiPack {
        plugin: "workbench",
        assets: workbench::ASSETS,
    },
];

const fn is_strictly_less(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let mut i = 0;
    let min_len = if ab.len() < bb.len() { ab.len() } else { bb.len() };
    while i < min_len {
        if ab[i] != bb[i] {
            return ab[i] < bb[i];
        }
        i += 1;
    }
    ab.len() < bb.len()
}

// Compile-time check: pack names and per-pack relative paths must be non-empty,
// strictly sorted, unique, and mapped to non-empty asset bytes.
const _: () = {
    let mut p = 0;
    while p < PLUGIN_UI_PACKS.len() {
        let pack = PLUGIN_UI_PACKS[p];
        assert!(!pack.plugin.is_empty(), "plugin pack name must not be empty");
        assert!(!pack.assets.is_empty(), "plugin pack assets must not be empty");
        if p > 0 {
            assert!(
                is_strictly_less(PLUGIN_UI_PACKS[p - 1].plugin, pack.plugin),
                "PLUGIN_UI_PACKS must be strictly sorted and unique by plugin name",
            );
        }
        let mut a = 0;
        while a < pack.assets.len() {
            let (rel, bytes) = pack.assets[a];
            assert!(!rel.is_empty(), "embedded plugin asset path must not be empty");
            assert!(!bytes.is_empty(), "embedded plugin asset bytes must not be empty");
            if a > 0 {
                assert!(
                    is_strictly_less(pack.assets[a - 1].0, rel),
                    "embedded plugin asset keys must be strictly sorted and unique",
                );
            }
            a += 1;
        }
        p += 1;
    }
};

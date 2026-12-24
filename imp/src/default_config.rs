//! Default OSS plugin bundle configuration for `imp` when no explicit config file exists.

use impromptu_services::plugin_config::{
    materialize_default_plugins_config, resolve_default_plugin_manifests, DefaultPluginEntry,
};
use std::path::{Path, PathBuf};

const OSS_PLUGINS: &[DefaultPluginEntry] = &[
    DefaultPluginEntry {
        name: "fs",
        embedded_manifest: include_str!("../../plugins/fs/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "shell",
        embedded_manifest: include_str!("../../plugins/shell/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "codemode",
        embedded_manifest: include_str!("../../plugins/codemode/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "workbench",
        embedded_manifest: include_str!("../../plugins/workbench/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "speech2text",
        embedded_manifest: include_str!("../../plugins/speech2text/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "workspace",
        embedded_manifest: include_str!("../../plugins/workspace/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "tape",
        embedded_manifest: include_str!("../../plugins/tape/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "skills",
        embedded_manifest: include_str!("../../plugins/skills/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "knowledge",
        embedded_manifest: include_str!("../../plugins/knowledge/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "feedback",
        embedded_manifest: include_str!("../../plugins/feedback/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "flywheel",
        embedded_manifest: include_str!("../../plugins/flywheel/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "gemini",
        embedded_manifest: include_str!("../../plugins/gemini/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "github",
        embedded_manifest: include_str!("../../plugins/github/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "tasks",
        embedded_manifest: include_str!("../../plugins/tasks/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "models",
        embedded_manifest: include_str!("../../plugins/models/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "telemetry",
        embedded_manifest: include_str!("../../plugins/telemetry/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "net",
        embedded_manifest: include_str!("../../plugins/net/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "postgres_store",
        embedded_manifest: include_str!("../../plugins/postgres_store/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "compaction",
        embedded_manifest: include_str!("../../plugins/compaction/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "cron",
        embedded_manifest: include_str!("../../plugins/cron/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "store",
        embedded_manifest: include_str!("../../plugins/store/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "rbac",
        embedded_manifest: include_str!("../../plugins/services/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "swarm",
        embedded_manifest: include_str!("../../plugins/swarm/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "turn",
        embedded_manifest: include_str!("../../plugins/turn/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "agents",
        embedded_manifest: include_str!("../../plugins/agents/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "claude",
        embedded_manifest: include_str!("../../plugins/claude/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "codex",
        embedded_manifest: include_str!("../../plugins/codex/plugin.toml"),
        oop_toml: "",
    },
    DefaultPluginEntry {
        name: "acp",
        embedded_manifest: include_str!("../../plugins/acp/plugin.toml"),
        oop_toml: "",
    },
];

pub fn resolve_default_oss_config() -> Result<Option<PathBuf>, String> {
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    materialize_default_plugins_config(
        "imp.default.toml",
        "# Auto-generated default OSS plugin configuration for `imp`.",
        OSS_PLUGINS,
        &[Path::new(&ws)],
    )
    .map(Some)
}

pub fn default_oss_plugin_roots() -> Vec<PathBuf> {
    let ws = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    resolve_default_plugin_manifests(OSS_PLUGINS, &[Path::new(&ws)]).unwrap_or_default()
}

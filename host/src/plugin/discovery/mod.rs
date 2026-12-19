//! Manifest discovery, asset resolution, policy validation, and builtin plugin lookup.

mod assets;
mod builtin;
mod config_discovery;
mod manifest_parse;

pub use assets::{resolve_layout_descriptor, resolve_theme_descriptor, resolve_widget_descriptor};
pub use builtin::{find_builtin_plugin_bin, find_builtin_plugin_dir, find_builtin_plugin_dir_in};
pub use config_discovery::{
    collect_disabled_group_names, discover_config_and_root_plugins,
    discover_config_and_root_plugins_tolerant, discover_config_root_and_builtin_plugins_tolerant,
    load_plugins_from_config, load_plugins_from_roots, load_store_plugins_from_config,
    load_store_plugins_with_disabled, plugin_roots_from_config,
};
pub use manifest_parse::{
    load_spec_from_path, load_spec_from_path_with_default_grant, load_specs_from_paths,
    load_specs_from_paths_tolerant, parse_plugin_manifest_str, plugin_spec_from_manifest,
    plugin_spec_from_manifest_toml, policy_for_plugin, validate_and_load_plugin_path,
    PluginDiscoveryIssue, PluginDiscoveryReport,
};

pub(crate) use config_discovery::{
    load_plugins_with_disabled, normalize_store_scope_spec, parse_plugins_from_roots_with_policies,
};
pub(crate) use manifest_parse::{load_policies_from_config, load_spec_from_path_with_overlay};
